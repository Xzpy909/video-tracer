//! QuickTime Graphics, also called SMC. Blocks of 4x4 pixels have 1, 2, 4, 8 or 16 colors from
//! the palette, and can use the colors of earlier ones again.

use super::{Blocks, Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::{Error, Result};

/// The last 256 groups of colors with the same size.
struct Groups<const N: usize> {
    colors: [[u8; N]; 256],
    /// Where the next one goes.
    next: u8,
}

impl<const N: usize> Default for Groups<N> {
    fn default() -> Self {
        Groups {
            colors: [[0; N]; 256],
            next: 0,
        }
    }
}

impl<const N: usize> Groups<N> {
    /// Reads a group, or the number of an earlier one.
    fn read(&mut self, data: &mut Bytes, is_new: bool) -> Result<[u8; N]> {
        if !is_new {
            return Ok(self.colors[usize::from(data.byte()?)]);
        }
        let colors = data.array()?;
        self.colors[usize::from(self.next)] = colors;
        self.next = self.next.wrapping_add(1);
        Ok(colors)
    }
}

#[derive(Default)]
pub(crate) struct Graphics {
    two: Groups<2>,
    four: Groups<4>,
    eight: Groups<8>,
}

impl Draw for Graphics {
    const BLOCK: usize = 4;
    const IS_QUICKTIME: bool = true;
    const USUAL_BITS: u16 = 8;

    fn pixels(_bits: u16) -> Option<Pixels> {
        Some(Pixels::Numbers)
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        _size: (usize, usize),
        _bits: u16,
    ) -> Result<IsWhole> {
        let mut data = Bytes(data);
        // A byte with flags, and the size.
        data.take(4)?;
        // The groups stay, but new ones start at the front.
        (self.two.next, self.four.next, self.eight.next) = (0, 0, 0);
        let mut blocks = Blocks::new(canvas);
        let mut is_whole = true;
        while !blocks.is_at_end() {
            let code = data.byte()?;
            let small_count = usize::from(code & 15) + 1;
            let mut count = small_count;
            if code < 0x80 && code & 0x10 != 0 {
                count = usize::from(data.byte()?) + 1;
            }
            let is_new = code & 0x10 == 0;
            match code >> 5 {
                0 => {
                    blocks.skip(count)?;
                    is_whole = false;
                }
                // The last block again, or the last two.
                kind @ (1 | 2) => {
                    let back = usize::from(kind);
                    if blocks.next < back {
                        return Err(Error::Invalid("there is no block to repeat"));
                    }
                    for _ in 0..count * back {
                        let (from_x, from_y) = blocks.place(blocks.next - back);
                        let mut block = [0; 16];
                        for (row, pixels) in block.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            pixels.copy_from_slice(&canvas.row(from_y + row)[from_x..from_x + 4]);
                        }
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| block[number]);
                    }
                }
                3 => {
                    let color = data.byte()?;
                    for _ in 0..count {
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |_| color.into());
                    }
                }
                4 => {
                    let colors = self.two.read(&mut data, is_new)?;
                    for _ in 0..count {
                        let bits = data.word()?;
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| {
                            colors[usize::from(bits >> (15 - number) & 1)].into()
                        });
                    }
                }
                5 => {
                    let colors = self.four.read(&mut data, is_new)?;
                    for _ in 0..count {
                        let bits = u32::from_be_bytes(data.array()?);
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| {
                            colors[(bits >> (30 - 2 * number) & 3) as usize].into()
                        });
                    }
                }
                6 => {
                    let colors = self.eight.read(&mut data, is_new)?;
                    for _ in 0..count {
                        // The first three rows have 12 bits in each word, and the last one has
                        // the other 4 bits of all of them.
                        let words = [data.word()?, data.word()?, data.word()?];
                        let last = words.iter().fold(0, |last, word| last << 4 | word & 15);
                        let rows = [words[0] >> 4, words[1] >> 4, words[2] >> 4, last];
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| {
                            let shift = 9 - 3 * (number % 4);
                            colors[usize::from(rows[number / 4] >> shift & 7)].into()
                        });
                    }
                }
                _ => {
                    for _ in 0..small_count {
                        let colors: [u8; 16] = data.array()?;
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| colors[number].into());
                    }
                }
            }
        }
        Ok(is_whole)
    }
}
