//! VBLE. All differences start with their length, and these lengths come first.

use super::{Lossless, Read, median, yuv};
use crate::error::{Error, Result};
use crate::frame::FrameInfo;
use crate::inflate::Bits;
use crate::picture::{ChromaFormat, Plane};

#[derive(Default)]
pub(crate) struct Vble;

/// Reads the samples of a plane. In the first row, each one is the difference to the one before,
/// and later to the median of those around it.
fn read_plane(bits: &mut Bits, plane: &mut Plane<u8>, lengths: &[u8]) -> Result<()> {
    let width = plane.width;
    for (y, lengths) in lengths.chunks_exact(width).enumerate() {
        let (above, rest) = plane.samples.split_at_mut(y * width);
        let above = above.len().checked_sub(width).map(|start| &above[start..]);
        let (mut last, mut corner) = (0u8, above.map_or(0, |above| above[0]));
        for (x, (sample, &length)) in rest.iter_mut().zip(lengths).enumerate() {
            let value = (1 << length) - 1 + bits.number(length.into())?;
            let size = (value >> 1) as u8;
            let difference = if value & 1 > 0 { !size } else { size };
            let expected = match above {
                Some(above) => {
                    let gradient = last.wrapping_add(above[x]).wrapping_sub(corner);
                    corner = above[x];
                    median(last, above[x], gradient)
                }
                None => last,
            };
            last = expected.wrapping_add(difference);
            *sample = last;
        }
    }
    Ok(())
}

impl Lossless for Vble {
    fn read(&self, data: &[u8], size: (usize, usize), _: &mut FrameInfo) -> Result<Read> {
        let (version, data) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        if u32::from_le_bytes(*version) != 1 {
            return Err(Error::Unsupported("this version of VBLE"));
        }
        let mut picture = yuv(size, ChromaFormat::Yuv420)?;
        let count = picture.planes.iter().map(|plane| plane.samples.len()).sum();
        if 8 * data.len() < count {
            return Err(Error::UnexpectedEnd);
        }
        let mut bits = Bits::new(data);
        let mut lengths = Vec::with_capacity(count);
        for _ in 0..count {
            // The number of zeros before a one.
            let length = bits.peek(9).trailing_zeros();
            if length > 8 {
                return Err(Error::Invalid("the length of a difference"));
            }
            bits.number(length + 1)?;
            lengths.push(length as u8);
        }
        let mut lengths = &lengths[..];
        let mut result = Ok(());
        for plane in &mut picture.planes {
            let (own, rest) = lengths.split_at(plane.samples.len());
            lengths = rest;
            result = read_plane(&mut bits, plane, own);
            if result.is_err() {
                break;
            }
        }
        Ok((picture, result))
    }
}
