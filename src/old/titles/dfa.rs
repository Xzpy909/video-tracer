//! DFA, in a few games. A packet has chunks that change the picture in seven ways.

use super::*;

pub(crate) struct Dfa {
    /// Pixels that are four apart are stored together.
    is_mixed: bool,
    pixels: Vec<u8>,
}

/// Bits in words of 16, in between the other data.
#[derive(Default)]
struct Bits {
    word: u16,
    left: u32,
}

impl Bits {
    /// Before each step, as a new word comes before all data of it.
    fn fill(&mut self, bytes: &mut Bytes) -> Result<()> {
        if self.left == 0 {
            self.word = bytes.small_word()?;
            self.left = 16;
        }
        Ok(())
    }

    fn next(&mut self) -> bool {
        let bit = self.word & 1 != 0;
        self.word >>= 1;
        self.left -= 1;
        bit
    }
}

impl Game for Dfa {
    fn new(screen: &mut Screen, config: &[u8]) -> Result<Dfa> {
        Ok(Dfa {
            is_mixed: config == [0, 1],
            pixels: screen.pixels.clone(),
        })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let mut is_whole = false;
        let mut result = Ok(());
        while result.is_ok() && !bytes.0.is_empty() {
            let head: [u8; 12] = bytes.array()?;
            let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
            let kind = word(8);
            if kind == 0 {
                break;
            }
            let data = bytes.take(word(4) as usize)?;
            match kind {
                1 => {
                    let size = data.len().min(768);
                    set_colors(&mut screen.palette, 0, &data[..size], vga)?;
                }
                2..=9 => {
                    is_whole |= matches!(kind, 2 | 8);
                    let change = [copy, tsw1, bdlt, wdlt, tdlt, dsw1, blck, dds1];
                    let change = change[kind as usize - 2];
                    result = change(Bytes(data), &mut self.pixels, screen.width);
                }
                _ => {}
            }
        }

        let (width, height) = (screen.width, screen.height);
        for (at, pixel) in screen.pixels.iter_mut().enumerate() {
            let (x, y) = (at % width, at / width);
            let place = match self.is_mixed {
                true => x % 4 * (height / 4) * width + y / 4 * width + y % 4 * (width / 4) + x / 4,
                false => at,
            };
            *pixel = self.pixels.get(place).copied().unwrap_or(0);
        }
        result.map(|()| Shown::whole_if(is_whole))
    }
}

fn copy(mut bytes: Bytes, pixels: &mut [u8], _: usize) -> Result<()> {
    pixels.copy_from_slice(bytes.take(pixels.len())?);
    Ok(())
}

fn blck(_: Bytes, pixels: &mut [u8], _: usize) -> Result<()> {
    pixels.fill(0);
    Ok(())
}

/// How far back a copy is, and how many pixels it has, both in pairs.
fn split(word: u16) -> (usize, usize) {
    (usize::from(word & 0x1fff), usize::from(word >> 13) + 2)
}

/// Pairs of pixels, and copies from the same picture.
fn tsw1(mut bytes: Bytes, pixels: &mut [u8], _: usize) -> Result<()> {
    let count = u32::from_le_bytes(bytes.array()?);
    let mut pen = Pen::new(pixels);
    pen.at = u32::from_le_bytes(bytes.array()?) as usize;
    let mut bits = Bits::default();
    for _ in 0..count {
        bits.fill(&mut bytes)?;
        if bits.next() {
            let (distance, count) = split(bytes.small_word()?);
            pen.repeat(2 * distance, 2 * count)?;
        } else {
            pen.put(bytes.take(2)?)?;
        }
    }
    Ok(())
}

/// The same, and pixels that stay.
fn dsw1(mut bytes: Bytes, pixels: &mut [u8], _: usize) -> Result<()> {
    let count = bytes.small_word()?;
    let mut pen = Pen::new(pixels);
    let mut bits = Bits::default();
    for _ in 0..count {
        bits.fill(&mut bytes)?;
        match (bits.next(), bits.next()) {
            (true, _) => {
                let (distance, count) = split(bytes.small_word()?);
                pen.repeat(2 * distance, 2 * count)?;
            }
            (_, true) => pen.at += usize::from(bytes.small_word()?),
            _ => pen.put(bytes.take(2)?)?,
        }
    }
    Ok(())
}

/// The same, where each pixel is two wide and two high.
fn dds1(mut bytes: Bytes, pixels: &mut [u8], width: usize) -> Result<()> {
    let count = bytes.small_word()?;
    let mut at = 0usize;
    let mut bits = Bits::default();
    // Sets a pixel, and gives the place of the next one.
    let put = |pixels: &mut [u8], at: usize, pixel: u8| -> Result<usize> {
        for at in [at, at + width] {
            pixels.get_mut(at..at + 2).ok_or(OUTSIDE)?.fill(pixel);
        }
        Ok(at + 2)
    };
    for _ in 0..count {
        bits.fill(&mut bytes)?;
        match (bits.next(), bits.next()) {
            (true, _) => {
                let (distance, count) = split(bytes.small_word()?);
                for _ in 0..2 * count {
                    let from = at.checked_sub(4 * distance).ok_or(BEFORE)?;
                    let pixel = *pixels.get(from).ok_or(OUTSIDE)?;
                    at = put(pixels, at, pixel)?;
                }
            }
            (_, true) => at += 2 * usize::from(bytes.small_word()?),
            _ => {
                for &pixel in bytes.take(2)? {
                    at = put(pixels, at, pixel)?;
                }
            }
        }
    }
    Ok(())
}

/// Runs in some of the rows.
fn bdlt(mut bytes: Bytes, pixels: &mut [u8], width: usize) -> Result<()> {
    let first = usize::from(bytes.small_word()?);
    let count = usize::from(bytes.small_word()?);
    let rows = pixels.chunks_exact_mut(width).skip(first).take(count);
    if rows.len() < count {
        return Err(OUTSIDE);
    }
    for row in rows {
        let mut pen = Pen::new(row);
        for _ in 0..bytes.byte()? {
            pen.at += usize::from(bytes.byte()?);
            let count = bytes.byte()? as i8;
            match count < 0 {
                true => pen.fill(count.unsigned_abs().into(), bytes.byte()?)?,
                false => pen.put(bytes.take(count as usize)?)?,
            }
        }
    }
    Ok(())
}

/// The same with pairs of pixels, and with rows that stay.
fn wdlt(mut bytes: Bytes, pixels: &mut [u8], width: usize) -> Result<()> {
    let mut rows = pixels.chunks_exact_mut(width);
    for _ in 0..bytes.small_word()? {
        let mut word = bytes.small_word()?;
        let mut skip = 0;
        while word >= 0xc000 {
            skip += usize::from(word.wrapping_neg());
            word = bytes.small_word()?;
        }
        let row = rows.nth(skip).ok_or(OUTSIDE)?;
        if word & 0x8000 != 0 {
            row[width - 1] = word as u8;
            word = bytes.small_word()?;
        }
        let mut pen = Pen::new(row);
        for _ in 0..word {
            pen.at += usize::from(bytes.byte()?);
            let count = bytes.byte()? as i8;
            let size = 2 * usize::from(count.unsigned_abs());
            match count < 0 {
                true => {
                    let pair: [u8; 2] = bytes.array()?;
                    pen.next(size)?.as_chunks_mut().0.fill(pair);
                }
                false => pen.put(bytes.take(size)?)?,
            }
        }
    }
    Ok(())
}

/// Some pixels stay, and some are new.
fn tdlt(mut bytes: Bytes, pixels: &mut [u8], _: usize) -> Result<()> {
    let mut pen = Pen::new(pixels);
    for _ in 0..u32::from_le_bytes(bytes.array()?) {
        let count = 2 * usize::from(bytes.byte()?);
        pen.at += 2 * usize::from(bytes.byte()?);
        pen.put(bytes.take(count)?)?;
    }
    Ok(())
}
