//! Rare formats without loss. Each picture stands on its own.

pub(crate) mod canopus;
pub(crate) mod changes;
pub(crate) mod lcl;
pub(crate) mod loco;
#[cfg(test)]
mod random;
pub(crate) mod vble;
pub(crate) mod ylc;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// What is different in each format.
pub(crate) trait Lossless: Default + Send {
    /// Takes what the container has about the video.
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    /// Makes a picture. If some of it is missing, the result has the reason next to it. `info`
    /// can be changed.
    fn read(&self, data: &[u8], size: (usize, usize), info: &mut FrameInfo) -> Result<Read>;
}

/// A picture, and whether all of it was there.
type Read = (Picture<u8>, Result<()>);

#[derive(Default)]
pub(crate) struct Decoder<F> {
    format: F,
    size: Option<(usize, usize)>,
}

impl<F: Lossless> Format for Decoder<F> {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.format.configure(config)
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        // Some programs write this if nothing changes.
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        let (picture, result) = self.format.read(data, size, &mut info)?;
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}

/// The color of pictures with red, green and blue.
fn rgb() -> Color {
    Color {
        matrix: 0,
        full_range: Some(true),
        ..Color::default()
    }
}

/// A picture with Y, Cb and Cr. Its size has to fit the chroma.
fn yuv((width, height): (usize, usize), chroma: ChromaFormat) -> Result<Picture<u8>> {
    let (x, y) = chroma.shifts(1);
    if width % (1 << x) > 0 || height % (1 << y) > 0 {
        return Err(Error::Unsupported("sizes that do not fit the chroma"));
    }
    Picture::tight(width, height, chroma, 3, 0x80)
}

/// The one in the middle.
#[inline(always)]
fn median(a: u8, b: u8, c: u8) -> u8 {
    a.min(b).max(a.max(b).min(c))
}

/// Puts the last row first.
fn turn_over(picture: &mut Picture<u8>) {
    for plane in &mut picture.planes {
        let mut rows = plane.samples.chunks_exact_mut(plane.width);
        while let (Some(first), Some(last)) = (rows.next(), rows.next_back()) {
            first.swap_with_slice(last);
        }
    }
}
