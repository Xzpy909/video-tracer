//! JV by Bitmap Brothers. Blocks of 8x8 pixels have one or two colors, or are divided.

use super::*;

pub(crate) struct Jv;

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: usize) -> Result<u8> {
        let mut value = 0;
        for at in self.at..self.at + count {
            let byte = self.data.get(at / 8).ok_or(Error::UnexpectedEnd)?;
            value = value << 1 | byte >> (7 - at % 8) & 1;
        }
        self.at += count;
        Ok(value)
    }
}

impl Game for Jv {
    const MULTIPLE: usize = 8;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Jv> {
        Ok(Jv)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let size = u32::from_le_bytes(bytes.array()?) as usize;
        let kind = bytes.byte()?;
        let picture = bytes.take(size)?;
        // The colors are also for this picture.
        if bytes.0.len() >= 768 {
            set_colors(&mut screen.palette, 0, bytes.take(768)?, vga)?;
        }
        match (size, kind) {
            (0, _) => Ok(Shown::Nothing),
            (_, 0 | 1) => {
                let mut bits = Bits {
                    data: picture,
                    at: 0,
                };
                let mut is_whole = true;
                for y in (0..screen.height).step_by(8) {
                    for x in (0..screen.width).step_by(8) {
                        is_whole &= read_block(screen, &mut bits, x, y, 8)?;
                    }
                }
                Ok(Shown::whole_if(is_whole))
            }
            (_, 2) => {
                screen.pixels.fill(picture[0]);
                Ok(Shown::Whole)
            }
            _ => Err(Error::Invalid("the kind of a picture")),
        }
    }
}

/// Reads a block. Tells whether all of it is new.
fn read_block(
    screen: &mut Screen,
    bits: &mut Bits,
    x: usize,
    y: usize,
    size: usize,
) -> Result<bool> {
    let width = screen.width;
    let row = |y: usize| y * width + x..y * width + x + size;
    match bits.read(2)? {
        0 => return Ok(false),
        1 => {
            let color = bits.read(8)?;
            (y..y + size).for_each(|y| screen.pixels[row(y)].fill(color));
        }
        2 => {
            let colors = [bits.read(8)?, bits.read(8)?];
            for number in 0..size {
                // Larger blocks start at the bottom, the middle ones with the lower half.
                let down = match size {
                    8 => 7 - number,
                    4 => number ^ 2,
                    _ => number,
                };
                for pixel in &mut screen.pixels[row(y + down)] {
                    *pixel = colors[usize::from(bits.read(1)?)];
                }
            }
        }
        _ if size == 2 => {
            for y in y..y + 2 {
                for pixel in &mut screen.pixels[row(y)] {
                    *pixel = bits.read(8)?;
                }
            }
        }
        _ => {
            let half = size / 2;
            let mut is_whole = true;
            for part in 0..4 {
                let (x, y) = (x + part % 2 * half, y + part / 2 * half);
                is_whole &= read_block(screen, bits, x, y, half)?;
            }
            return Ok(is_whole);
        }
    }
    Ok(true)
}
