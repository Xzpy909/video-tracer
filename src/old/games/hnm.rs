//! HNM 4. Runs of pixels come from this picture or the last one. In most files, two rows are
//! mixed: their pixels take turns.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::show;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// The version whose rows are not mixed.
const PLAIN: u8 = 0x4a;

const OUTSIDE: Error = Error::Invalid("pixels outside of the picture");

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    version: Option<u8>,
    palette: Box<Palette>,
    /// The last picture, and the one before, as the file has them.
    last: [Vec<u8>; 2],
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            version: None,
            palette: Box::new([[0; 3]; 256]),
            last: [Vec::new(), Vec::new()],
            is_damaged: false,
        }
    }
}

/// The bits of whole pictures. They are in between the other data, 32 at a time.
#[derive(Default)]
struct Bits {
    bits: u32,
    left: u32,
}

impl Bits {
    fn next(&mut self, bytes: &mut Bytes) -> Result<usize> {
        if self.left == 0 {
            self.bits = u32::from_le_bytes(bytes.array()?);
            self.left = 32;
        }
        self.left -= 1;
        Ok((self.bits >> self.left & 1) as usize)
    }
}

/// Reads a whole picture into an empty `pixels`. Some files do not have all of it.
fn read_whole(data: &[u8], pixels: &mut Vec<u8>, size: usize) -> Result<()> {
    let mut bytes = Bytes(data);
    let mut bits = Bits::default();
    while !bytes.0.is_empty() {
        if bits.next(&mut bytes)? == 1 {
            if pixels.len() == size {
                return Err(OUTSIDE);
            }
            pixels.push(bytes.byte()?);
            continue;
        }
        let (count, distance) = if bits.next(&mut bytes)? == 1 {
            let word = usize::from(bytes.small_word()?);
            let count = match word & 7 {
                0 => bytes.byte()?.into(),
                count => count,
            };
            if count == 0 {
                break;
            }
            (count, 0x2000 - (word >> 3))
        } else {
            let count = 2 * bits.next(&mut bytes)? + bits.next(&mut bytes)?;
            (count, 0x100 - usize::from(bytes.byte()?))
        };
        if count + 2 > size - pixels.len() {
            return Err(OUTSIDE);
        }
        super::repeat(pixels, distance, count + 2)?;
    }
    Ok(())
}

/// Changes a picture whose rows are mixed, two pixels at a time.
fn change_mixed(data: &[u8], now: &mut [u8], last: &[u8], width: usize) -> Result<()> {
    let mut bytes = Bytes(data);
    let mut at = 0;
    while !bytes.0.is_empty() {
        let tag = bytes.byte()?;
        let count = usize::from(tag & 31);
        if count == 0 {
            match tag >> 5 {
                0 => {
                    let pair = now.get_mut(at..at + 2).ok_or(OUTSIDE)?;
                    pair.copy_from_slice(bytes.take(2)?);
                    at += 2;
                }
                1 => at += 2 * usize::from(bytes.byte()?),
                2 => at += 2 * usize::from(bytes.small_word()?),
                3 => {
                    let count = 2 * usize::from(bytes.byte()?);
                    let pixels = now.get_mut(at..at + count).ok_or(OUTSIDE)?;
                    pixels.fill(bytes.byte()?);
                    at += count;
                }
                _ => break,
            }
            continue;
        }
        let is_last = tag & 0x20 != 0;
        let is_above = tag & 0x40 != 0;
        let is_backward = tag & 0x80 != 0;
        let word = usize::from(bytes.small_word()?);
        let is_swapped = word & 1 != 0;
        let mut from = at + (word & 0xfffe);
        for _ in 0..count {
            let first = match is_above {
                true => from.checked_sub(2 * width - 1),
                false => Some(from),
            };
            let second = match is_above {
                true => from,
                false => from.wrapping_add(1),
            };
            let places = first
                .and_then(|first| Some([first.checked_sub(0x8000)?, second.checked_sub(0x8000)?]));
            for place in places.ok_or(OUTSIDE)? {
                let pixel = if is_last {
                    last.get(place)
                } else {
                    now.get(place)
                };
                let pixel = *pixel.ok_or(OUTSIDE)?;
                *now.get_mut(at).ok_or(OUTSIDE)? = pixel;
                at += 1;
            }
            from = match is_backward {
                true => from.wrapping_sub(2),
                false => from.wrapping_add(2),
            };
        }
        if is_swapped {
            let pairs = now[at - 2 * count..at].as_chunks_mut::<2>().0;
            pairs.iter_mut().for_each(|pair| pair.swap(0, 1));
        }
    }
    Ok(())
}

/// Changes a picture of the other version, two rows at a time.
fn change_plain(data: &[u8], now: &mut [u8], last: &[u8], width: usize) -> Result<()> {
    let mut bytes = Bytes(data);
    let mut at = 0;
    while !bytes.0.is_empty() {
        let tag = bytes.byte()?;
        let count = usize::from(tag & 63);
        if count == 0 {
            match tag >> 6 {
                0 => at += usize::from(bytes.byte()?),
                1 => {
                    for place in [at, at + width] {
                        *now.get_mut(place).ok_or(OUTSIDE)? = bytes.byte()?;
                    }
                    at += 1;
                }
                2 => at += width,
                _ => break,
            }
            continue;
        }
        let from = at + usize::from(bytes.small_word()?);
        let back = if tag & 0x80 != 0 { 0x1_0000 } else { 0 };
        let from = from.checked_sub(back).ok_or(OUTSIDE)?;
        if from.max(at) + width + count > now.len() {
            return Err(OUTSIDE);
        }
        for step in 0..count {
            for place in [step, step + width] {
                let source = if tag & 0x40 != 0 { last } else { &*now };
                now[at + place] = source[from + place];
            }
        }
        at += count;
    }
    Ok(())
}

impl Decoder {
    /// A chunk with new colors.
    fn read_palette(&mut self, data: &[u8]) -> Result<()> {
        let has_bytes = data[7] & 0x80 != 0 && self.version == Some(PLAIN);
        let mut bytes = Bytes(&data[8..]);
        while !bytes.0.is_empty() {
            let first = bytes.byte()?;
            let count = bytes.byte()?;
            if (first, count) == (255, 255) {
                break;
            }
            for step in 0..=count.wrapping_sub(1) {
                let color: [u8; 3] = bytes.array()?;
                // FFmpeg shifts these like this too. The two bits below stay 0.
                let color = color.map(|value| if has_bytes { value } else { value << 2 });
                self.palette[usize::from(first.wrapping_add(step))] = color;
            }
        }
        Ok(())
    }

    fn canvas(&self, (width, height): (usize, usize)) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        let pixels = &self.last[0];
        for (at, pixel) in canvas.pixels.iter_mut().enumerate() {
            let (x, y) = (at % width, at / width);
            let place = match self.version {
                Some(PLAIN) => at,
                _ => (y & !1) * width + y % 2 + 2 * x,
            };
            *pixel = pixels[place].into();
        }
        canvas
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    /// Takes the version, which is one byte.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.version = Some(*config.first().ok_or(Error::UnexpectedEnd)?);
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        let version = self.version.ok_or(Error::Missing("the version"))?;
        check_size(size.0, size.1)?;
        if size.1 % 2 != 0 {
            return Err(Error::Invalid("the height"));
        }
        let name = data.get(..8).ok_or(Error::UnexpectedEnd)?;
        let has_picture = !self.last[0].is_empty();
        if !has_picture {
            self.last = [vec![0; size.0 * size.1], vec![0; size.0 * size.1]];
        }
        let result = match &name[4..6] {
            b"PL" => {
                let result = self.read_palette(data);
                if !has_picture {
                    self.last = Default::default();
                }
                return result;
            }
            b"IZ" => {
                let pixels = data.get(12..).ok_or(Error::UnexpectedEnd)?;
                let mut new = Vec::with_capacity(size.0 * size.1);
                let result = read_whole(pixels, &mut new, size.0 * size.1);
                // What is not there stays as it is.
                let [last, before] = &mut self.last;
                before[..new.len()].copy_from_slice(&new);
                last.copy_from_slice(before);
                result.map(|()| new.len() == last.len())
            }
            b"IU" => {
                let [last, now] = &mut self.last;
                let change = match version {
                    PLAIN => change_plain,
                    _ => change_mixed,
                };
                let result = change(&data[8..], now, last, size.0);
                self.last.swap(0, 1);
                match has_picture {
                    true => result.map(|()| false),
                    false => result.and(Err(Error::Missing("the picture before"))),
                }
            }
            _ => return Err(Error::Invalid("the name of a chunk")),
        };
        let canvas = self.canvas(size);
        let look = (Pixels::Numbers, &*self.palette);
        show(
            &canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.last = Default::default();
        self.is_damaged = false;
    }
}
