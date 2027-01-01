//! Microsoft RLE, the compression of BMP images, which can leave out pixels that stay the same.
//! It starts at the bottom left.

use super::{Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::{Error, Result};

#[derive(Default)]
pub(crate) struct MicrosoftRle;

/// Gives the pixels in some bytes.
fn pixels(data: &[u8], bits: u16) -> impl Iterator<Item = u32> + Clone {
    let size = usize::from(bits).div_ceil(8);
    data.chunks_exact(size).flat_map(move |bytes| {
        let (values, count) = match *bytes {
            [byte] if bits == 4 => ([u32::from(byte >> 4), u32::from(byte & 15)], 2),
            [byte] => ([byte.into(), 0], 1),
            [low, high] => ([u16::from_le_bytes([low, high]).into(), 0], 1),
            _ => (
                [u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]), 0],
                1,
            ),
        };
        values.into_iter().take(count)
    })
}

impl Draw for MicrosoftRle {
    const BLOCK: usize = 4;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 8;

    fn pixels(bits: u16) -> Option<Pixels> {
        match bits {
            4 | 8 => Some(Pixels::Numbers),
            24 => Some(Pixels::Rgb),
            _ => None,
        }
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (width, height): (usize, usize),
        bits: u16,
    ) -> Result<IsWhole> {
        let size = usize::from(bits);
        let stride = (width * size).next_multiple_of(32) / 8;
        if data.len() == stride * height {
            // This is not compressed.
            for (row, y) in data.chunks_exact(stride).zip((0..height).rev()) {
                let places = canvas.row(y)[..width].iter_mut();
                places.zip(pixels(row, bits)).for_each(|(a, b)| *a = b);
            }
            return Ok(true);
        }
        draw_runs(data, canvas, (width, height), bits)
    }
}

/// Draws what is compressed.
pub(super) fn draw_runs(
    data: &[u8],
    canvas: &mut Canvas,
    (width, height): (usize, usize),
    bits: u16,
) -> Result<IsWhole> {
    let size = usize::from(bits);
    let mut data = Bytes(data);
    // The number of rows that are left, with this one, and how many pixels were drawn.
    let (mut x, mut left, mut drawn) = (0, height, 0);
    while !data.0.is_empty() {
        let count = usize::from(data.byte()?);
        let (color, count) = if count > 0 {
            (data.take(size.div_ceil(8))?, count)
        } else {
            match data.byte()? {
                0 => {
                    x = 0;
                    left = left.saturating_sub(1);
                    continue;
                }
                1 => break,
                2 => {
                    let [right, up] = data.array()?;
                    x += usize::from(right);
                    left = left.saturating_sub(up.into());
                    continue;
                }
                count => {
                    let count = usize::from(count);
                    let size = (count * size).div_ceil(8);
                    let bytes = data.take(size)?;
                    if bits < 24 && size % 2 > 0 {
                        // The last one can lack this.
                        let _ = data.byte();
                    }
                    (bytes, count)
                }
            }
        };
        if left == 0 {
            return Err(Error::Invalid("there are too many rows"));
        }
        let places = canvas.row(left - 1)[..width].iter_mut().skip(x).take(count);
        drawn += places.len();
        places
            .zip(pixels(color, bits).cycle())
            .for_each(|(a, b)| *a = b);
        x += count;
    }
    Ok(drawn == width * height)
}
