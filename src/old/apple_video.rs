//! Apple Video, also called RPZA or Road Pizza. Blocks of 4x4 pixels have one color, or four on
//! a line between two of them, or 16.

use super::{Blocks, Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::{Error, Result};

#[derive(Default)]
pub(crate) struct AppleVideo;

/// The two colors, and two between them.
fn four_colors(a: u16, b: u16) -> [u32; 4] {
    let mix = |a_part: u32, b_part: u32| {
        [10, 5, 0].into_iter().fold(0, |color, shift| {
            let part = |color: u16| u32::from(color >> shift & 31);
            color | (a_part * part(a) + b_part * part(b)) >> 5 << shift
        })
    };
    [b.into(), mix(11, 21), mix(21, 11), a.into()]
}

impl Draw for AppleVideo {
    const BLOCK: usize = 4;
    const IS_QUICKTIME: bool = true;
    const USUAL_BITS: u16 = 16;

    fn pixels(_bits: u16) -> Option<Pixels> {
        Some(Pixels::Bits15)
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        _size: (usize, usize),
        _bits: u16,
    ) -> Result<IsWhole> {
        let mut data = Bytes(data);
        // 0xe1 and the size.
        data.take(4)?;
        let mut blocks = Blocks::new(canvas);
        let mut is_whole = true;
        while !data.0.is_empty() && !blocks.is_at_end() {
            let code = data.byte()?;
            let mut count = usize::from(code & 31) + 1;
            count = count.min(blocks.count - blocks.next);
            let (a, b) = match code >> 5 {
                // This is a color already, and another one comes if its highest bit is set.
                0..4 => {
                    let first = u16::from_be_bytes([code, data.byte()?]);
                    if data.0.first().is_none_or(|next| next & 0x80 == 0) {
                        let others = data.take(30)?.as_chunks().0;
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |number| match number {
                            0 => first.into(),
                            _ => u16::from_be_bytes(others[number - 1]).into(),
                        });
                        continue;
                    }
                    count = 1;
                    (first, data.word()?)
                }
                4 => {
                    blocks.skip(count)?;
                    is_whole = false;
                    continue;
                }
                5 => {
                    let color = data.word()?;
                    for _ in 0..count {
                        let (x, y) = blocks.next()?;
                        canvas.block(x, y, |_| color.into());
                    }
                    continue;
                }
                6 => (data.word()?, data.word()?),
                _ => return Err(Error::Invalid("the kind of a block")),
            };
            let colors = four_colors(a, b);
            for _ in 0..count {
                let numbers = u32::from_be_bytes(data.array()?);
                let (x, y) = blocks.next()?;
                canvas.block(x, y, |number| {
                    colors[(numbers >> (30 - 2 * number) & 3) as usize]
                });
            }
        }
        Ok(is_whole && blocks.is_at_end())
    }
}
