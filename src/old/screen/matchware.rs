//! MatchWare, which has runs of colors and of pixels that stay the same, packed with zlib.

use super::*;
use crate::inflate::inflate;

#[derive(Default)]
pub(crate) struct MatchWare;

impl Record for MatchWare {
    fn layout(&self, _: u16, _: &[u8]) -> Result<Layout> {
        Ok((Pixels::Rgb, 3))
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let size = screen.width * screen.height;
        let data = inflate(data, 32 * size)?;
        let (mut data, mut at, mut is_whole) = (Bytes(&data), 0, true);
        while !data.0.is_empty() {
            let color = data.array::<3>()?;
            let count = match data.byte()? {
                0 => u32::from_le_bytes(data.array()?) as usize,
                255 => {
                    // The number of pixels to keep takes the place of the color.
                    let [a, b, c] = color;
                    at += u32::from_le_bytes([a, b, c, 0]) as usize;
                    is_whole = false;
                    continue;
                }
                count => count.into(),
            };
            screen.fill(at, count, &color)?;
            at += count;
        }
        Ok(is_whole && at == size)
    }
}
