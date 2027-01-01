//! HuffYUV, and FFVHUFF, which FFmpeg made out of it for more kinds of samples. Both keep
//! every sample as it was, and are for recording and editing.
//!
//! Every sample is expected to be like those next to it, and the difference has a code
//! that is shorter the more often it occurs.

pub(crate) mod codes;
#[cfg(test)]
mod random;
mod rows;
mod tables;

use std::ops::Range;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

use codes::{Codes, MOST_CODES};
use rows::Rows;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// What a sample is expected to be like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prediction {
    /// The sample to the left.
    Left,
    /// The sum of the one to the left and the one above, without the one between them.
    Plane,
    /// What is in the middle of the left one, the one above, and the sum of `Plane`.
    Median,
}

/// How the planes are put together in the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Two samples of luma with one of Cb and one of Cr.
    Yuv422,
    /// The same for every other row, and only luma between them.
    Yuv420,
    /// All colors of a pixel, with the last row first.
    Rgb { has_alpha: bool },
    /// One plane after the other.
    Planes {
        chroma: ChromaFormat,
        has_alpha: bool,
        is_rgb: bool,
    },
}

/// What the headers say.
#[derive(Debug, Clone)]
struct Setup {
    layout: Layout,
    prediction: Prediction,
    /// Blue and red are stored as the difference to green.
    is_relative: bool,
    /// Rows depend on the one two rows above.
    interlaced: bool,
    bit_depth: u8,
    /// The codes for each plane, or nothing if every frame has its own.
    codes: Option<Vec<Codes>>,
}

impl Setup {
    fn new(config: &[u8], bits_per_pixel: u16, height: usize) -> Result<Setup> {
        let kind = bits_per_pixel % 8;
        let interlaced = height > 288;
        let &[method, depth, flags, version, ref lengths @ ..] = config else {
            if !config.is_empty() {
                return Err(Error::Invalid("the header is too short"));
            }
            return Setup::classic(bits_per_pixel, interlaced);
        };
        if kind != 0 && bits_per_pixel != 12 {
            return Setup::classic(bits_per_pixel, interlaced);
        }
        let mut setup = Setup {
            layout: Layout::Yuv422,
            prediction: match method & 63 {
                0 => Prediction::Left,
                1 => Prediction::Plane,
                2 => Prediction::Median,
                _ => return Err(Error::Invalid("the kind of prediction")),
            },
            is_relative: method & 64 > 0,
            interlaced: match flags >> 4 & 3 {
                1 => true,
                2 => false,
                _ => interlaced,
            },
            bit_depth: 8,
            codes: None,
        };
        if version == 0 {
            let depth = match depth {
                0 => bits_per_pixel,
                _ => depth.into(),
            };
            setup.layout = layout(depth)?;
        } else {
            setup.bit_depth = (depth >> 4) + 1;
            if !matches!(setup.bit_depth, 8 | 9 | 10 | 12 | 14 | 16) {
                return Err(Error::Invalid("the number of bits"));
            }
            let chroma = match flags & 3 {
                0 => Some(ChromaFormat::Gray),
                _ => ChromaFormat::from_shifts((depth & 3).into(), (depth >> 2 & 3).into()),
            };
            setup.layout = Layout::Planes {
                chroma: chroma.ok_or(Error::Invalid("the size of the chroma planes"))?,
                has_alpha: flags & 4 > 0,
                is_rgb: flags & 3 == 2,
            };
        }
        // The codes in the header are used unless frames have their own.
        if flags & 0x40 == 0 {
            let mut bits = BitReader::new(lengths);
            setup.codes = Some(setup.read_codes(&mut bits)?);
        }
        setup.check()
    }

    /// For files without a header.
    fn classic(bits_per_pixel: u16, interlaced: bool) -> Result<Setup> {
        if bits_per_pixel == 0 {
            return Err(Error::Missing("the number of bits per pixel"));
        }
        let layout = layout(bits_per_pixel & !7)?;
        let is_rgb = matches!(layout, Layout::Rgb { .. });
        let (prediction, is_relative) = match bits_per_pixel % 8 {
            2 => (Prediction::Left, true),
            3 => (Prediction::Plane, is_rgb),
            4 => (Prediction::Median, false),
            _ => (Prediction::Left, false),
        };
        let setup = Setup {
            layout,
            prediction,
            is_relative,
            interlaced,
            bit_depth: 8,
            codes: Some(codes::classic(is_rgb)),
        };
        setup.check()
    }

    fn check(self) -> Result<Setup> {
        match (self.layout, self.prediction) {
            (Layout::Rgb { .. }, Prediction::Median) => {
                Err(Error::Invalid("RGB with this kind of prediction"))
            }
            _ => Ok(self),
        }
    }

    fn read_codes(&self, bits: &mut BitReader) -> Result<Vec<Codes>> {
        let planes = match self.layout {
            Layout::Planes { .. } => self.planes(),
            // Alpha has the same codes as red.
            _ => 3,
        };
        codes::read(bits, planes, MOST_CODES.min(1 << self.bit_depth))
    }

    fn chroma(&self) -> ChromaFormat {
        match self.layout {
            Layout::Yuv422 => ChromaFormat::Yuv422,
            Layout::Yuv420 => ChromaFormat::Yuv420,
            Layout::Rgb { .. } => ChromaFormat::Yuv444,
            Layout::Planes { chroma, .. } => chroma,
        }
    }

    fn has_alpha(&self) -> bool {
        match self.layout {
            Layout::Rgb { has_alpha } | Layout::Planes { has_alpha, .. } => has_alpha,
            _ => false,
        }
    }

    fn planes(&self) -> usize {
        let colors = match self.chroma() {
            ChromaFormat::Gray => 1,
            _ => 3,
        };
        colors + usize::from(self.has_alpha())
    }

    fn is_rgb(&self) -> bool {
        matches!(
            self.layout,
            Layout::Rgb { .. } | Layout::Planes { is_rgb: true, .. }
        )
    }
}

/// The layout for the number of bits per pixel in older files.
fn layout(bits_per_pixel: u16) -> Result<Layout> {
    Ok(match bits_per_pixel {
        12 => Layout::Yuv420,
        16 => Layout::Yuv422,
        24 => Layout::Rgb { has_alpha: false },
        32 => Layout::Rgb { has_alpha: true },
        _ => return Err(Error::Invalid("the number of bits per pixel")),
    })
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    bits_per_pixel: u16,
    config: Vec<u8>,
    /// Whether packets can have slices (HuffYUV MT).
    has_slices: bool,
    /// What comes from the three above, once a frame needs it.
    setup: Option<Setup>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    pub fn with_slices() -> Decoder {
        Decoder {
            has_slices: true,
            ..Decoder::default()
        }
    }

    fn setup(&mut self, height: usize) -> Result<&Setup> {
        if self.setup.is_none() {
            self.setup = Some(Setup::new(&self.config, self.bits_per_pixel, height)?);
        }
        Ok(self.setup.as_ref().expect("it was made just now"))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.setup = None;
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits_per_pixel = bits;
        self.setup = None;
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.config = config.to_vec();
        self.setup = None;
        match config {
            [] => Ok(()),
            // The number of bits may not be known yet. It matters only for older files.
            _ => Setup::new(config, self.bits_per_pixel, 0).map(|_| ()),
        }
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let (width, height) = size;
        check_size(width, height)?;
        let slices = match self.has_slices {
            true => find_slices(data, height)?,
            false => None,
        };
        let setup = self.setup(height)?;
        let (samples, result) = match setup.bit_depth {
            8 => {
                let (picture, result) = decode_frame::<u8>(setup, data, size, slices)?;
                (Samples::Bytes(Arc::new(picture)), result)
            }
            _ => {
                let (picture, result) = decode_frame::<u16>(setup, data, size, slices)?;
                (Samples::Words(Arc::new(picture)), result)
            }
        };
        let mut info = FrameInfo::new(width, height, timestamp);
        info.bit_depth = setup.bit_depth;
        if setup.has_alpha() {
            info.alpha_depth = setup.bit_depth;
        }
        if setup.is_rgb() {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        info.is_key = true;
        info.is_damaged = result.is_err();
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}

/// The data of the slices of a picture, the lowest one first, and how many rows each has.
type Slices<'a> = (Vec<&'a [u8]>, usize);

/// Looks for a list of slices at the end of a packet.
fn find_slices(data: &[u8], height: usize) -> Result<Option<Slices<'_>>> {
    let Some((start, end)) = data.split_last_chunk::<16>().filter(|_| data.len() > 32) else {
        return Ok(None);
    };
    let words = |bytes: &[u8]| -> Vec<usize> {
        let words = bytes.as_chunks().0.iter();
        words
            .map(|&word| u32::from_le_bytes(word) as usize)
            .collect()
    };
    let [0, count, rows, list] = words(end)[..] else {
        return Ok(None);
    };
    if count == 1 {
        return Ok(None);
    }
    if count == 0 || rows == 0 || count.checked_mul(rows).is_none_or(|all| all > height) {
        return Err(Error::Invalid("the number of slices"));
    }
    let list = start.get(list..).and_then(|list| list.get(..8 * count));
    let slices = words(list.ok_or(Error::UnexpectedEnd)?);
    let slices = slices.as_chunks().0.iter().map(|&[at, size]| {
        let slice = data.get(at..).and_then(|data| data.get(..size));
        slice.ok_or(Error::UnexpectedEnd)
    });
    Ok(Some((slices.collect::<Result<_>>()?, rows)))
}

/// Decodes a frame. The result tells whether all of it was there.
fn decode_frame<S: Sample + Default>(
    setup: &Setup,
    data: &[u8],
    (width, height): (usize, usize),
    slices: Option<Slices>,
) -> Result<(Picture<S>, Result<()>)> {
    // Every sample of luma has at least one bit.
    if data.len() < (width * height).div_ceil(8) {
        return Err(Error::UnexpectedEnd);
    }
    let chroma = setup.chroma();
    if slices.is_some() && (setup.codes.is_none() || chroma.shifts(1).1 > 0) {
        return Err(Error::Unsupported("slices of this kind"));
    }
    let mut picture = Picture::new(width, height, chroma, setup.planes(), S::default())?;
    if matches!(setup.layout, Layout::Planes { .. }) {
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            // FFmpeg stores less than there is if the size cannot be divided. The rest is
            // filled in later.
            let (x, y) = chroma.shifts(index);
            plane.width = width.div_ceil(1 << x);
            plane.height = height.div_ceil(1 << y);
            let size = plane.width * plane.height;
            plane.samples.resize(size, S::default());
        }
    }
    let Some((slices, rows)) = slices else {
        let result = decode_slice(setup, data, &mut picture, width, 0..height)?;
        return Ok((picture, result));
    };
    let mut result = Ok(());
    let mut end = height;
    for slice in slices {
        let read = decode_slice(setup, slice, &mut picture, width, end - rows..end);
        result = result.and(read.and_then(|rows| rows));
        end -= rows;
    }
    if end > 0 {
        result = result.and(Err(Error::Invalid("there are too few slices")));
    }
    Ok((picture, result))
}

/// Decodes some rows, which depend on no others. The inner result tells whether all of them were
/// there.
fn decode_slice<S: Sample>(
    setup: &Setup,
    data: &[u8],
    picture: &mut Picture<S>,
    width: usize,
    range: Range<usize>,
) -> Result<Result<()>> {
    // Four bytes at a time are in the wrong order.
    let mut data = data.to_vec();
    data.resize(data.len().next_multiple_of(4), 0);
    for bytes in data.as_chunks_mut::<4>().0 {
        bytes.reverse();
    }
    let mut bits = BitReader::new(&data);
    let own_codes = match &setup.codes {
        Some(_) => None,
        None => {
            let codes = setup.read_codes(&mut bits)?;
            bits.align();
            Some(codes)
        }
    };
    let codes = own_codes.as_ref().or(setup.codes.as_ref());
    let codes = codes.ok_or(Error::Missing("the codes"))?;

    let chroma = setup.chroma();
    let height = range.len();
    let mut planes = Vec::new();
    for (index, plane) in picture.planes.iter_mut().enumerate() {
        let (x, y) = chroma.shifts(index);
        // There are no slices if some rows have no chroma.
        let end = if y > 0 { plane.height } else { range.end };
        planes.push(Rows::new(
            &mut plane.samples[(range.start >> y) * plane.width..end * plane.width],
            plane.width,
            (width >> x, height >> y),
            setup,
        ));
    }
    match (setup.layout, &mut planes[..]) {
        (Layout::Planes { .. }, planes) => {
            for (plane, codes) in planes.iter_mut().zip(codes) {
                rows::read_plane(setup, codes, &mut bits, plane);
                plane.fill_edges();
            }
        }
        (Layout::Rgb { .. }, planes) => {
            rows::read_rgb(setup, codes, &mut bits, planes, height);
            for plane in planes {
                plane.turn_over();
            }
        }
        (_, [y, u, v]) => {
            // Samples come in pairs, and the first rows in groups of four.
            let group = match (setup.layout, setup.prediction) {
                (Layout::Yuv422, Prediction::Median) => 4,
                _ => 2,
            };
            if !width.is_multiple_of(group) || width < 4 && setup.prediction == Prediction::Median {
                return Err(Error::Invalid("the width"));
            }
            rows::read_yuv(setup, codes, &mut bits, [y, u, v], (width, height));
        }
        _ => return Err(Error::Invalid("the number of planes")),
    }
    Ok(bits.check())
}
