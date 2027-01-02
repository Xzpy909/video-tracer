//! ZeroCodec and the videos of the Playdate. Both pack what changed in the last picture as zlib
//! does, and only the container knows which pictures do not need it.

use std::sync::Arc;

use super::yuv;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::inflate;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// `IS_BITS` tells which one of the two formats it is: that of the Playdate has a bit for each
/// pixel.
#[derive(Default)]
pub(crate) struct Changes<const IS_BITS: bool> {
    size: Option<(usize, usize)>,
    is_key: Option<bool>,
    /// The bytes of the last picture, and whether it was damaged.
    last: Option<(Vec<u8>, bool)>,
}

impl<const IS_BITS: bool> Changes<IS_BITS> {
    fn picture(data: &[u8], (width, height): (usize, usize)) -> Result<Picture<u8>> {
        if IS_BITS {
            let mut picture = Picture::tight(width, height, ChromaFormat::Gray, 1, 0)?;
            let rows = picture.planes[0].samples.chunks_exact_mut(width);
            for (row, bytes) in rows.zip(data.chunks_exact(width.div_ceil(8))) {
                for (samples, byte) in row.chunks_mut(8).zip(bytes) {
                    for (place, sample) in samples.iter_mut().enumerate() {
                        *sample = if byte << place & 0x80 != 0 { 255 } else { 0 };
                    }
                }
            }
            return Ok(picture);
        }
        let mut picture = yuv((width, height), ChromaFormat::Yuv422)?;
        // The last row comes first.
        for (number, bytes) in data.chunks_exact(2 * width).enumerate() {
            let y = height - 1 - number;
            for (x, &[u, a, v, b]) in bytes.as_chunks().0.iter().enumerate() {
                let (luma, chroma) = (y * width + 2 * x, y * (width / 2) + x);
                picture.planes[0].samples[luma..luma + 2].copy_from_slice(&[a, b]);
                picture.planes[1].samples[chroma] = u;
                picture.planes[2].samples[chroma] = v;
            }
        }
        Ok(picture)
    }
}

impl<const IS_BITS: bool> Format for Changes<IS_BITS> {
    fn set_size(&mut self, width: usize, height: usize) {
        if self.size.replace((width, height)) != Some((width, height)) {
            self.last = None;
        }
    }

    fn set_key_frame(&mut self, is_key: bool) {
        self.is_key = Some(is_key);
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let last = match (self.is_key, &self.last) {
            // The first one cannot need another.
            (Some(true), _) | (None, None) => None,
            (Some(false), Some(last)) => Some(last),
            (Some(false), None) => return Err(Error::Missing("the last frame")),
            (None, Some(_)) => return Err(Error::Missing("whether it is a key frame")),
        };
        let row = if IS_BITS {
            size.0.div_ceil(8)
        } else {
            2 * size.0
        };
        let count = row * size.1;
        let mut bytes = Vec::new();
        let result = inflate::unpack(inflate::skip_header(data)?, &mut bytes, count);
        // There can be more, which has no meaning.
        let result = match result {
            _ if bytes.len() >= count => Ok(()),
            Ok(_) => Err(Error::UnexpectedEnd),
            Err(error) => Err(error),
        };
        if let (Err(error), true) = (&result, bytes.is_empty()) {
            return Err(*error);
        }
        bytes.resize(count, 0);
        if let Some((last, _)) = last {
            for (byte, &last) in bytes.iter_mut().zip(last) {
                match IS_BITS {
                    true => *byte ^= last,
                    // 0 stands for the same as before.
                    false if *byte == 0 => *byte = last,
                    false => {}
                }
            }
        }
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = last.is_none();
        info.is_damaged = result.is_err() || last.is_some_and(|last| last.1);
        if IS_BITS {
            info.color = Color {
                full_range: Some(true),
                ..Color::default()
            };
        }
        let samples = Samples::Bytes(Arc::new(Self::picture(&bytes, size)?));
        self.last = Some((bytes, info.is_damaged));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
