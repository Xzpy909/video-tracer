//! Planar RGB, also called 8BPS, which is the compression of Photoshop files: each row of each
//! plane on its own.

use super::{Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::{Error, Result};

#[derive(Default)]
pub(crate) struct Planar;

/// Unpacks runs of values with `N` bytes, which Apple calls PackBits. Gives `put` each value
/// and the number of times that it is there. Values that are not in a run have 1.
pub(super) fn unpack<const N: usize>(
    data: &[u8],
    mut put: impl FnMut([u8; N], usize),
) -> Result<()> {
    let mut data = Bytes(data);
    while !data.0.is_empty() {
        let code = data.byte()?;
        match code {
            0..0x80 => {
                for &value in data.take((usize::from(code) + 1) * N)?.as_chunks().0 {
                    put(value, 1);
                }
            }
            _ => put(data.array()?, 257 - usize::from(code)),
        }
    }
    Ok(())
}

impl Draw for Planar {
    const BLOCK: usize = 1;
    const IS_QUICKTIME: bool = true;
    const USUAL_BITS: u16 = 24;

    fn pixels(bits: u16) -> Option<Pixels> {
        match bits {
            8 => Some(Pixels::Numbers),
            24 => Some(Pixels::Rgb),
            32 => Some(Pixels::Argb),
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
        // Red, green, blue, and how opaque it is.
        let shifts: &[u32] = match bits {
            8 => &[0],
            24 => &[16, 8, 0],
            _ => &[16, 8, 0, 24],
        };
        let mut data = Bytes(data);
        let sizes = data.take(2 * height * shifts.len())?.as_chunks().0;
        for (sizes, shift) in sizes.chunks_exact(height).zip(shifts) {
            for (y, &size) in sizes.iter().enumerate() {
                let row = canvas.row(y);
                let mut x = 0;
                unpack(
                    data.take(u16::from_be_bytes(size).into())?,
                    |[value], count| {
                        for pixel in row.iter_mut().skip(x).take(count) {
                            *pixel = *pixel & !(255 << shift) | u32::from(value) << shift;
                        }
                        x += count;
                    },
                )?;
                if x < width {
                    return Err(Error::Invalid("a row is too short"));
                }
            }
        }
        Ok(true)
    }
}
