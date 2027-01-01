//! DXA, which ScummVM has for the videos of some games. Pictures are packed with zlib. They are
//! whole, have the difference to the last one, or are made of blocks.

use super::*;
use crate::inflate::inflate;

/// Where the two halves of a byte go in the mask of a block, for the kinds from 10 on.
const ROWS: [[u32; 2]; 6] = [[4, 0], [12, 0], [12, 8], [12, 4], [8, 0], [8, 4]];

pub(crate) struct Dxa {
    has_picture: bool,
}

impl Game for Dxa {
    const MULTIPLE: usize = 4;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Dxa> {
        Ok(Dxa { has_picture: false })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        if let Some(rest) = data.strip_prefix(b"CMAP") {
            bytes = Bytes(rest);
            set_colors(&mut screen.palette, 0, bytes.take(768)?, |color| color)?;
        }
        if &bytes.array()? == b"NULL" {
            // The same picture again.
            return Ok(Shown::Change);
        }
        let kind = bytes.byte()?;
        if !matches!(kind, 2 | 3 | 5 | 12 | 13) {
            return Err(Error::Unsupported("this kind of picture"));
        }
        if kind != 2 && !self.has_picture {
            return Err(Error::Missing("the picture before"));
        }
        bytes.take(4)?;
        let size = screen.pixels.len();
        let unpacked = inflate(bytes.0, 2 * size)?;
        let pixels = unpacked.get(..size).ok_or(Error::UnexpectedEnd);
        match kind {
            2 => {
                screen.pixels.copy_from_slice(pixels?);
                self.has_picture = true;
                return Ok(Shown::Whole);
            }
            3 | 5 => {
                for (pixel, change) in screen.pixels.iter_mut().zip(pixels?) {
                    *pixel ^= change;
                }
            }
            _ => read_blocks(screen, &unpacked)?,
        }
        Ok(Shown::Change)
    }
}

/// How far a block moves: a sign and 3 bits for both directions.
fn read_vector(byte: u8) -> [isize; 2] {
    [byte >> 4, byte & 15].map(|value| match value & 8 {
        0 => value.into(),
        _ => -isize::from(value & 7),
    })
}

/// Copies a block from the last picture.
fn copy(
    screen: &mut Screen,
    last: &[u8],
    (x, y): (usize, usize),
    size: usize,
    [right, down]: [isize; 2],
) -> Result<()> {
    let place = |at: usize, by: isize, most: usize| {
        let at = at.checked_add_signed(by).filter(|at| at + size <= most);
        at.ok_or(OUTSIDE)
    };
    let from_x = place(x, right, screen.width)?;
    let from_y = place(y, down, screen.height)?;
    for row in 0..size {
        let from = (from_y + row) * screen.width + from_x;
        let to = (y + row) * screen.width + x;
        screen.pixels[to..to + size].copy_from_slice(&last[from..from + size]);
    }
    Ok(())
}

/// Reads blocks of 4x4 pixels. Their kinds, new pixels, vectors and masks are apart.
fn read_blocks(screen: &mut Screen, data: &[u8]) -> Result<()> {
    let last = screen.pixels.clone();
    let mut bytes = Bytes(data);
    let mut size = || Ok(u32::from_be_bytes(bytes.array()?) as usize);
    let sizes = [size()?, size()?, size()?];
    let kinds = bytes.take(last.len() / 16)?;
    let mut pixels = Bytes(bytes.take(sizes[0])?);
    let mut vectors = Bytes(bytes.take(sizes[1])?);
    let mut masks = bytes;
    for (number, &kind) in kinds.iter().enumerate() {
        let (width, columns) = (screen.width, screen.width / 4);
        let (x, y) = (number % columns * 4, number / columns * 4);
        // Sets a pixel of the block.
        let set = |screen: &mut Screen, number: usize, pixel: u8| {
            screen.pixels[(y + number / 4) * width + x + number % 4] = pixel;
        };
        match kind {
            0 | 5 => {}
            4 => {
                let vector = read_vector(vectors.byte()?);
                copy(screen, &last, (x, y), 4, vector)?;
            }
            1 | 10..=15 => {
                let mask = match kind {
                    1 => masks.word()?,
                    _ => {
                        // Two of the four rows.
                        let byte = u16::from(masks.byte()?);
                        let [first, second] = ROWS[usize::from(kind) - 10];
                        (byte >> 4) << first | (byte & 15) << second
                    }
                };
                for number in 0..16 {
                    if mask << number & 0x8000 != 0 {
                        set(screen, number, pixels.byte()?);
                    }
                }
            }
            2 => {
                let pixel = pixels.byte()?;
                (0..16).for_each(|number| set(screen, number, pixel));
            }
            3 => {
                for (number, &pixel) in pixels.take(16)?.iter().enumerate() {
                    set(screen, number, pixel);
                }
            }
            8 => {
                let mask = masks.byte()?;
                for part in 0..4 {
                    let first = part % 2 * 2 + part / 2 * 8;
                    let places = [0, 1, 4, 5].map(|place| first + place);
                    match mask << (2 * part) >> 6 {
                        0 => {}
                        1 => {
                            let pixel = pixels.byte()?;
                            for place in places {
                                set(screen, place, pixel);
                            }
                        }
                        2 => {
                            let vector = read_vector(vectors.byte()?);
                            let place = (x + part % 2 * 2, y + part / 2 * 2);
                            copy(screen, &last, place, 2, vector)?;
                        }
                        _ => {
                            for place in places {
                                set(screen, place, pixels.byte()?);
                            }
                        }
                    }
                }
            }
            32..=34 => {
                let (bits, colors) = match kind {
                    32 => (1, 2),
                    _ => (2, usize::from(kind) - 30),
                };
                let mask = match kind {
                    32 => masks.word()?.into(),
                    _ => u32::from_be_bytes(masks.array()?),
                };
                let colors = pixels.take(colors)?;
                for number in 0..16 {
                    let color = mask >> (bits * number) & ((1 << bits) - 1);
                    let color = colors.get(color as usize);
                    let color = *color.ok_or(Error::Invalid("the number of a color"))?;
                    set(screen, number, color);
                }
            }
            _ => return Err(Error::Invalid("the kind of a block")),
        }
    }
    Ok(())
}
