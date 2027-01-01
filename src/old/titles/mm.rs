//! MM by American Laser Games. Pixels with the color 0 in a whole picture stay as they are.

use super::*;

pub(crate) struct Mm;

impl Game for Mm {
    const MULTIPLE: usize = 2;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Mm> {
        Ok(Mm)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let kind = bytes.small_word()?;
        bytes.take(4)?;
        match kind {
            0x31 => {
                let first = usize::from(bytes.small_word()?);
                let count = usize::from(bytes.small_word()?);
                for number in first..first + count {
                    screen.palette[number & 255] = dark(bytes.array()?);
                }
                Ok(Shown::Nothing)
            }
            2 => {
                let pixels = bytes.take(screen.pixels.len())?;
                screen.pixels.copy_from_slice(pixels);
                Ok(Shown::Whole)
            }
            8 | 12 | 14 => read_runs(screen, bytes, kind >= 12, kind == 14),
            5 | 13 | 15 => read_changes(screen, bytes, kind >= 13, kind == 15),
            _ => Err(Error::Invalid("the kind of a packet")),
        }
    }
}

/// Runs of pixels. Each pixel can be two wide and two high.
fn read_runs(screen: &mut Screen, mut bytes: Bytes, is_wide: bool, is_high: bool) -> Result<Shown> {
    let (mut x, mut y) = (0, 0);
    let mut is_whole = true;
    while !bytes.0.is_empty() && y < screen.height {
        let first = bytes.byte()?;
        let (mut count, color) = match first & 0x80 {
            0 => (usize::from(first) + 2, bytes.byte()?),
            _ => (1, first),
        };
        if is_wide {
            count *= 2;
        }
        if count > screen.width - x {
            return Err(OUTSIDE);
        }
        for row in y..=y + usize::from(is_high) {
            if color != 0 {
                screen.pixels[row * screen.width + x..][..count].fill(color);
            }
        }
        is_whole &= color != 0;
        x += count;
        if x == screen.width {
            x = 0;
            y += 1 + usize::from(is_high);
        }
    }
    Ok(Shown::whole_if(is_whole && y >= screen.height))
}

/// Bits that tell which pixels are new. The new pixels follow after all of these.
fn read_changes(
    screen: &mut Screen,
    mut bytes: Bytes,
    is_wide: bool,
    is_high: bool,
) -> Result<Shown> {
    let size = usize::from(bytes.small_word()?);
    let mut bits = Bytes(bytes.take(size)?);
    let mut y = 0;
    while !bits.0.is_empty() {
        let first = bits.byte()?;
        let mut x = usize::from(bits.byte()?) | usize::from(first & 0x80) << 1;
        let count = first & 0x7f;
        if count == 0 {
            y += x;
            continue;
        }
        if y + usize::from(is_high) >= screen.height {
            break;
        }
        for _ in 0..count {
            let map = bits.byte()?;
            for bit in (0..8).rev() {
                if x + usize::from(is_wide) >= screen.width {
                    break;
                }
                if map >> bit & 1 != 0 {
                    let color = bytes.byte()?;
                    for row in y..=y + usize::from(is_high) {
                        let pixels = &mut screen.pixels[row * screen.width + x..];
                        pixels[..1 + usize::from(is_wide)].fill(color);
                    }
                }
                x += 1 + usize::from(is_wide);
            }
        }
        y += 1 + usize::from(is_high);
    }
    Ok(Shown::Change)
}
