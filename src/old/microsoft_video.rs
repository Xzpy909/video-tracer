//! Microsoft Video 1, which the first version of Video for Windows had. Blocks of 4x4 pixels
//! have one, two or eight colors. They start at the bottom left.

use super::{Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::Result;

#[derive(Default)]
pub(crate) struct MicrosoftVideo;

impl Draw for MicrosoftVideo {
    const BLOCK: usize = 4;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 16;

    fn pixels(bits: u16) -> Option<Pixels> {
        match bits {
            8 => Some(Pixels::Numbers),
            _ => Some(Pixels::Bits15),
        }
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        size: (usize, usize),
        bits: u16,
    ) -> Result<IsWhole> {
        let mut data = Bytes(data);
        let mut skipped = 0usize;
        let has_numbers = bits == 8;
        // What does not fill a block is not part of the video.
        let (across, down) = (size.0 / 4, size.1 / 4);
        let mut is_whole = 4 * across == size.0 && 4 * down == size.1;
        for y in (0..down).rev() {
            for x in 0..across {
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                let [low, high] = data.array()?;
                let word = u16::from_le_bytes([low, high]);
                if high & 0xfc == 0x84 {
                    // This block is one of them. A count of 0 stands for all that are left.
                    skipped = usize::from(word - 0x8400).wrapping_sub(1);
                    is_whole = false;
                    continue;
                }
                let mut colors = [0; 8];
                let mut read = |colors: &mut [u32]| -> Result<()> {
                    for color in colors {
                        *color = match has_numbers {
                            true => data.byte()?.into(),
                            false => u16::from_le_bytes(data.array()?).into(),
                        };
                    }
                    Ok(())
                };
                let count = match (high, has_numbers) {
                    (0..0x80, _) => {
                        read(&mut colors[..2])?;
                        // The bit above the first color tells whether there are more.
                        if !has_numbers && colors[0] & 0x8000 != 0 {
                            read(&mut colors[2..])?;
                            8
                        } else {
                            2
                        }
                    }
                    (0x90.., true) => {
                        read(&mut colors)?;
                        8
                    }
                    (_, true) => {
                        colors[0] = low.into();
                        1
                    }
                    (_, false) => {
                        colors[0] = word.into();
                        1
                    }
                };
                canvas.block(4 * x, 4 * y, |number| {
                    // The bits start at the bottom too.
                    let (row, column) = (3 - number / 4, number % 4);
                    let other = usize::from(word >> (4 * row + column) & 1 == 0);
                    colors[match count {
                        1 => 0,
                        2 => other,
                        _ => row / 2 * 4 + column / 2 * 2 + other,
                    }]
                });
            }
        }
        Ok(is_whole)
    }
}
