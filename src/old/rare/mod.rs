//! Formats that few AVI files and programs have ever used. Most of them are from the 1990s.

mod arbc;
mod autodesk;
mod clearvideo;
mod clearvideo_tables;
mod escape;
mod kmvc;
mod lead;
mod midivid;
mod midivid3;
mod midivid_archive;
mod motion_pixels;
mod paint;
mod qpeg;
#[cfg(test)]
pub(super) mod random;
mod rivatuner;
mod ultimotion;
mod vqc;

use std::sync::Arc;

use super::{Bytes, Canvas, Draw, IsWhole, Palette, Pixels, games::show, read_palette};
use crate::capture::{self, LowBits};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{Picture, check_size};

pub(crate) use arbc::Arbc;
pub(crate) use autodesk::AutodeskRle;
pub(crate) use clearvideo::ClearVideo;
pub(crate) use escape::{Escape124, Escape130};
pub(crate) use kmvc::Kmvc;
pub(crate) use midivid::MidiVid;
pub(crate) use midivid3::MidiVid3;
pub(crate) use motion_pixels::MotionPixels;
pub(crate) use paint::DeluxePaint;
pub(crate) use qpeg::Qpeg;
pub(crate) use rivatuner::RivaTuner;
pub(crate) use ultimotion::UltiMotion;

pub(crate) fn lead() -> capture::Decoder {
    capture::Decoder::new(lead::decode)
}

pub(crate) fn midivid_archive() -> capture::Decoder {
    capture::Decoder::new(midivid_archive::decode)
}

pub(crate) fn vqc() -> capture::Decoder {
    capture::Decoder::new(vqc::decode)
}

/// A format with luma and chroma where a packet changes some parts of the last picture.
pub(crate) trait Change: Send {
    const IS_FULL_RANGE: bool = false;

    fn set_fourcc(&mut self, _: [u8; 4]) {}

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    /// Whether the packet has a picture at all.
    fn has_picture(&self, _: &[u8]) -> bool {
        true
    }

    /// The picture before the first packet. It can be larger than `size`.
    fn start(&mut self, size: (usize, usize)) -> Result<Picture<u8>>;

    /// Changes the picture. Returns whether nothing of the last one is left.
    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        size: (usize, usize),
    ) -> Result<IsWhole>;

    /// What is shown, if it is different from what the next packet needs.
    fn finish(&self, picture: &Picture<u8>) -> Picture<u8> {
        picture.clone()
    }
}

#[derive(Default)]
pub(crate) struct Decoder<F> {
    format: F,
    size: Option<(usize, usize)>,
    picture: Option<Picture<u8>>,
    is_damaged: bool,
}

impl<F: Change> Format for Decoder<F> {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.format.set_fourcc(fourcc);
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.reset();
        self.format.configure(config)
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() || !self.format.has_picture(data) {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let mut picture = match self.picture.take() {
            Some(picture) => picture,
            None => self.format.start(size)?,
        };
        let result = self.format.change(data, &mut picture, size);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let samples = Samples::Bytes(Arc::new(self.format.finish(&picture)));
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        if F::IS_FULL_RANGE {
            info.color.full_range = Some(true);
        }
        output.show(Frame { samples, info });
        self.picture = Some(picture);
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.picture = None;
        self.is_damaged = false;
    }
}
