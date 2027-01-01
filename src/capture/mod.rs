//! Formats of old cards that record television, and of webcams. The chips on them could not do
//! much, and so most of these are simple.

mod asus;
mod cpia;
mod imm4;
mod mimic;
mod nuppel;
mod prosumer;
#[cfg(test)]
mod random;
mod simple;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::idct::{self, Block};
use crate::output::Output;
use crate::picture::{Picture, Plane, check_size};

pub(crate) use asus::Asus;
pub(crate) use cpia::Cpia;
pub(crate) use imm4::Imm4;
pub(crate) use mimic::Mimic;
pub(crate) use nuppel::NuppelVideo;

/// Reads bits, the least significant one of each byte first. Behind the end there are zeros.
pub(crate) struct LowBits<'a> {
    pub data: &'a [u8],
    pub position: usize,
}

impl<'a> LowBits<'a> {
    pub fn new(data: &'a [u8]) -> LowBits<'a> {
        LowBits { data, position: 0 }
    }

    /// Up to 24 bits.
    #[inline(always)]
    fn peek(&self, count: u32) -> u32 {
        let rest = self.data.get(self.position / 8..).unwrap_or_default();
        let word = match rest.first_chunk() {
            Some(bytes) => u32::from_le_bytes(*bytes),
            None => (rest.iter().rev()).fold(0, |word, &byte| word << 8 | u32::from(byte)),
        };
        word >> (self.position % 8) & ((1 << count) - 1)
    }

    #[inline(always)]
    pub fn take(&mut self, count: u32) -> u32 {
        let value = self.peek(count);
        self.position += count as usize;
        value
    }

    pub fn check(&self) -> Result<()> {
        match self.position <= 8 * self.data.len() {
            true => Ok(()),
            false => Err(Error::UnexpectedEnd),
        }
    }
}

/// Codes for [`LowBits`]. Each entry has a value and the length of its code.
struct LowCodes {
    entries: Vec<(u8, u8)>,
    bits: u32,
}

impl LowCodes {
    /// Takes the codes with their first bit as the least significant one, and their lengths.
    fn new(codes: impl IntoIterator<Item = (u32, u32)>, bits: u32) -> LowCodes {
        let mut entries = vec![(0, 0); 1 << bits];
        for (value, (code, length)) in codes.into_iter().enumerate() {
            let places = (code as usize..entries.len()).step_by(1 << length);
            places.for_each(|place| entries[place] = (value as u8, length as u8));
        }
        LowCodes { entries, bits }
    }

    #[inline(always)]
    fn read(&self, bits: &mut LowBits) -> Result<u8> {
        let (value, length) = self.entries[bits.peek(self.bits) as usize];
        if length == 0 {
            return Err(Error::Invalid("there is no such code"));
        }
        bits.position += usize::from(length);
        Ok(value)
    }
}

/// Transforms a block and puts it into a plane that is large enough.
fn put(plane: &mut Plane<u8>, (x, y): (usize, usize), mut block: Block) {
    idct::simple(&mut block);
    idct::put(
        &block,
        &mut plane.samples[y * plane.width + x..],
        plane.width,
    );
}

/// Each 32 bits have their last byte first here. A rest at the end is lost.
fn swap(data: &[u8]) -> Vec<u8> {
    let words = data.as_chunks().0.iter();
    words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect()
}

/// Gives out a picture.
pub(crate) fn show(
    picture: Arc<Picture<u8>>,
    (width, height): (usize, usize),
    timestamp: Option<i64>,
    (is_key, is_damaged): (bool, bool),
    output: &mut Output,
) {
    let mut info = FrameInfo::new(width, height, timestamp);
    info.is_key = is_key;
    info.is_damaged = is_damaged;
    show_info(picture, info, output);
}

/// The same for samples that use all values from 0 to 255.
fn show_full_range(
    picture: Arc<Picture<u8>>,
    (width, height): (usize, usize),
    timestamp: Option<i64>,
    (is_key, is_damaged): (bool, bool),
    output: &mut Output,
) {
    let mut info = FrameInfo::new(width, height, timestamp);
    info.is_key = is_key;
    info.is_damaged = is_damaged;
    info.color.full_range = Some(true);
    show_info(picture, info, output);
}

fn show_info(picture: Arc<Picture<u8>>, info: FrameInfo, output: &mut Output) {
    let samples = Samples::Bytes(picture);
    output.show(Frame { samples, info });
}

/// Decodes a picture that needs nothing else. The second result tells whether it is damaged.
pub(crate) type Decode = fn(&[u8], (usize, usize)) -> Result<(Picture<u8>, Result<()>)>;

/// The formats where each picture is on its own.
pub(crate) struct Decoder {
    decode: Decode,
    size: Option<(usize, usize)>,
}

impl Decoder {
    pub fn new(decode: Decode) -> Decoder {
        Decoder { decode, size: None }
    }

    pub fn vcr1() -> Decoder {
        Decoder::new(simple::vcr1)
    }

    pub fn aura1() -> Decoder {
        Decoder::new(simple::aura1)
    }

    pub fn aura2() -> Decoder {
        Decoder::new(simple::aura2)
    }

    pub fn creative_yuv() -> Decoder {
        Decoder::new(simple::creative_yuv)
    }

    pub fn accupak() -> Decoder {
        Decoder::new(simple::accupak)
    }

    pub fn video_xl() -> Decoder {
        Decoder::new(simple::video_xl)
    }

    pub fn winnov() -> Decoder {
        Decoder::new(simple::winnov)
    }

    pub fn prosumer() -> Decoder {
        Decoder::new(prosumer::decode)
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let (picture, result) = (self.decode)(data, size)?;
        let flags = (true, result.is_err());
        show(Arc::new(picture), size, timestamp, flags, output);
        result
    }

    fn reset(&mut self) {}
}
