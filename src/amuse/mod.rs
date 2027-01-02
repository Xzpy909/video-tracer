//! Amuse Graphics Movie, which games from Japan have. Pictures start at the bottom.

mod blocks;
mod huffman;
mod plain;
#[cfg(test)]
mod random;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// Takes a number with the lowest byte first.
fn number(data: &mut &[u8]) -> Result<u32> {
    let (bytes, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
    *data = rest;
    Ok(u32::from_le_bytes(*bytes))
}

/// The last picture. It can have more columns on the left and rows at the top than are shown.
struct Last {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// The number in the name of the format, which tells the version.
    version: Option<u8>,
    is_key: Option<bool>,
    last: Option<Last>,
}

impl Decoder {
    /// Makes a picture, and returns whether all of it was there.
    fn read(
        &self,
        data: &[u8],
        version: u8,
        size: (usize, usize),
    ) -> Result<(Picture<u8>, Result<()>)> {
        let unpacked;
        let mut data = data;
        let is_packed = number(&mut data)? != 0;
        let length = number(&mut data)? & 0x1fff_ffff;
        if data.len() < length as usize {
            return Err(Error::UnexpectedEnd);
        }
        let last = match self.is_key {
            Some(true) => None,
            Some(false) => Some(self.last.as_ref().ok_or(Error::Missing("the last frame"))?),
            // The first one cannot need another.
            None if self.last.is_none() => None,
            None => return Err(Error::Missing("whether it is a key frame")),
        };
        let last = last.map(|last| &*last.picture);
        let is_plain = matches!(version, 4 | 5);
        if is_packed {
            if version < 2 {
                return Err(Error::Unsupported("packed data in this version"));
            }
            unpacked = huffman::unpack(data, size.0 * size.1 * 9 + 10000)?;
            data = &unpacked;
        } else if is_plain {
            data = data.get(4..).unwrap_or_default();
        }
        match is_plain {
            true => plain::read(data, size, version == 4, last),
            false => blocks::read(data, size, matches!(version, 3 | 7), last),
        }
    }
}

/// Leaves out the columns on the left and the rows at the top that are not shown.
fn crop(picture: &Arc<Picture<u8>>, (width, height): (usize, usize)) -> Result<Arc<Picture<u8>>> {
    let coded = &picture.planes[0];
    let whole = (coded.width, coded.samples.len() / coded.width);
    if whole == (width, height) {
        return Ok(Arc::clone(picture));
    }
    let gap = (whole.0 - width, whole.1 - height);
    let mut cropped = Picture::tight(width, height, ChromaFormat::Yuv420, 3, 0)?;
    for (number, (to, from)) in cropped.planes.iter_mut().zip(&picture.planes).enumerate() {
        let (x, y) = ChromaFormat::Yuv420.shifts(number);
        let rows = from.samples.chunks_exact(from.width).skip(gap.1 >> y);
        for (to, from) in to.samples.chunks_exact_mut(to.width).zip(rows) {
            to.copy_from_slice(&from[gap.0 >> x..][..to.len()]);
        }
    }
    Ok(Arc::new(cropped))
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.version = Some(fourcc[3].wrapping_sub(b'0'));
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
        let version = self.version.ok_or(Error::Missing("the version"))?;
        let (picture, result) = self.read(data, version, size)?;
        let picture = Arc::new(picture);
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = self.is_key.unwrap_or(true);
        let was_damaged = self.last.as_ref().is_some_and(|last| last.is_damaged);
        info.is_damaged = result.is_err() || !info.is_key && was_damaged;
        if version == 4 {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        let samples = match version {
            4 | 5 => Arc::clone(&picture),
            _ => crop(&picture, size)?,
        };
        self.last = Some(Last {
            picture,
            is_damaged: info.is_damaged,
        });
        output.show(Frame {
            samples: Samples::Bytes(samples),
            info,
        });
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
