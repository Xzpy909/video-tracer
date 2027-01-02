//! CineForm HD, which cameras and editing programs use.
//!
//! A picture is stored as a small version of it and the details that are missing there, for
//! three sizes that follow each other. Two frames can also share one packet, which then has
//! their sum and their difference.
//!
//! A packet consists of tags with a value, and of coefficients after some of them.

#[cfg(test)]
mod random;
mod tables;
mod wavelet;

use std::sync::{Arc, Mutex};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::sensor::SensorPattern;

use tables::Runs;
use wavelet::Band;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// The tags that matter here. The others tell about the encoder, or what is known anyway.
/// Negative ones can be skipped by decoders that do not know them.
mod tag {
    pub const SAMPLE_TYPE: i16 = 1;
    pub const INDEX: i16 = 2;
    pub const MARKER: i16 = 4;
    pub const TRANSFORM: i16 = 10;
    pub const CHANNELS: i16 = 12;
    pub const WIDTH: i16 = 20;
    pub const HEIGHT: i16 = 21;
    pub const LOW_WIDTH: i16 = 27;
    pub const LOW_HEIGHT: i16 = 28;
    pub const HIGH_WIDTH: i16 = 41;
    pub const HIGH_HEIGHT: i16 = 42;
    pub const BAND_WIDTH: i16 = 49;
    pub const BAND_HEIGHT: i16 = 50;
    pub const BAND: i16 = 51;
    pub const ENCODING: i16 = 52;
    pub const QUANTIZER: i16 = 53;
    pub const COEFFICIENTS: i16 = 55;
    pub const CHANNEL: i16 = 62;
    pub const FLAGS: i16 = 68;
    pub const PRECISION: i16 = 70;
    pub const INPUT_FORMAT: i16 = 71;
    pub const CODES: i16 = 72;
    pub const PEAK_LEVEL: i16 = -74;
    pub const PEAK_PLACE_LOW: i16 = -75;
    pub const PEAK_PLACE_HIGH: i16 = -76;
    pub const SECOND_PASS: i16 = 82;
    pub const FORMAT: i16 = 84;
    pub const SHOWN_HEIGHT: i16 = -85;
}

/// The value of [`tag::MARKER`] before the small version of a channel.
const START_OF_LOW: u16 = 0x0f0f;

/// The most bands of a channel: all those of two frames.
const MOST_BANDS: usize = 17;

/// The kind of samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colors {
    Yuv422,
    Rgb,
    Rgba,
    /// As a sensor sees them.
    Raw,
}

impl Colors {
    fn channels(self) -> usize {
        match self {
            Colors::Yuv422 | Colors::Rgb => 3,
            Colors::Rgba | Colors::Raw => 4,
        }
    }

    fn chroma(self) -> ChromaFormat {
        match self {
            Colors::Yuv422 => ChromaFormat::Yuv422,
            _ => ChromaFormat::Yuv444,
        }
    }
}

/// How much smaller than the picture a band is, as a power of two.
fn level(band: usize, has_two_frames: bool) -> usize {
    match (band, has_two_frames) {
        (0..=3, _) => 3,
        (4..=6, _) | (7..=10, true) => 2,
        _ => 1,
    }
}

/// Large coefficients that do not fit into the codes are stored on their own.
#[derive(Debug, Clone, Copy, Default)]
struct Peaks {
    /// Coefficients beyond this are replaced. 0 stands for none.
    level: u16,
    /// Where they are, counted from `start`.
    place: u32,
    start: usize,
    next: usize,
}

/// What a packet has.
#[derive(Debug)]
struct Contents {
    /// The size that is stored, in luma samples. For a sensor it is that of a small picture.
    size: (usize, usize),
    shown_height: Option<usize>,
    colors: Colors,
    bit_depth: u8,
    has_two_frames: bool,
    is_progressive: bool,
    /// The bands of each channel.
    channels: Vec<[Option<Band>; MOST_BANDS]>,
}

/// What stays the same until a packet says something else.
#[derive(Debug, Clone, Copy, Default)]
struct Kept {
    size: Option<(usize, usize)>,
    has_two_frames: bool,
    is_progressive: bool,
}

struct Parser<'a> {
    data: &'a [u8],
    at: usize,
    codes: &'a [Runs; 2],
    kept: &'a mut Kept,
    width: usize,
    height: usize,
    shown_height: Option<usize>,
    colors: Colors,
    bit_depth: u8,
    sample_type: u16,
    contents: Option<Contents>,
    // For the next band.
    channel: usize,
    band: usize,
    low_size: (usize, usize),
    high_size: (usize, usize),
    encoding: u16,
    quantizer: u16,
    /// 0 for the first codes, and others for the second ones.
    code_kind: u16,
    has_differences: bool,
    peaks: Peaks,
}

impl<'a> Parser<'a> {
    fn new(data: &'a [u8], codes: &'a [Runs; 2], kept: &'a mut Kept) -> Parser<'a> {
        Parser {
            data,
            at: 0,
            codes,
            kept,
            width: 0,
            height: 0,
            shown_height: None,
            colors: Colors::Yuv422,
            bit_depth: 10,
            sample_type: 0,
            contents: None,
            channel: 0,
            band: 0,
            low_size: (0, 0),
            high_size: (0, 0),
            encoding: 0,
            quantizer: 1,
            code_kind: 0,
            has_differences: false,
            peaks: Peaks::default(),
        }
    }

    fn parse(&mut self) -> Result<()> {
        while let Some(&[a, b, c, d]) = self.data.get(self.at..self.at + 4) {
            self.at += 4;
            self.take(i16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]))?;
        }
        Ok(())
    }

    fn take(&mut self, tag: i16, value: u16) -> Result<()> {
        let number = usize::from(value);
        match tag {
            tag::SAMPLE_TYPE => self.sample_type = value,
            // The places of all channels.
            tag::INDEX => self.at += 4 * number,
            tag::MARKER if value == START_OF_LOW => self.read_low()?,
            tag::TRANSFORM => match value {
                0 | 2 => self.kept.has_two_frames = value == 2,
                _ => return Err(Error::Unsupported("this kind of transform")),
            },
            tag::CHANNELS if number > 4 => {
                return Err(Error::Unsupported("more than four channels"));
            }
            tag::WIDTH => self.width = number,
            tag::HEIGHT => self.height = number,
            tag::LOW_WIDTH => self.low_size.0 = number,
            tag::LOW_HEIGHT => self.low_size.1 = number,
            tag::HIGH_WIDTH | tag::BAND_WIDTH => self.high_size.0 = number,
            tag::HIGH_HEIGHT | tag::BAND_HEIGHT => self.high_size.1 = number,
            tag::BAND => self.band = number,
            tag::ENCODING => self.encoding = value,
            tag::QUANTIZER => self.quantizer = value,
            tag::COEFFICIENTS | tag::SECOND_PASS => self.read_high(tag == tag::SECOND_PASS)?,
            tag::CHANNEL => {
                self.channel = number;
                self.band = 0;
            }
            tag::FLAGS => self.kept.is_progressive = value & 1 > 0,
            tag::PRECISION => match value {
                10 | 12 => self.bit_depth = value as u8,
                _ => return Err(Error::Invalid("the number of bits")),
            },
            // Only if nothing else tells what it is.
            tag::INPUT_FORMAT if self.colors == Colors::Yuv422 => {
                self.colors = match value {
                    100..=105 => Colors::Raw,
                    122..=128 => Colors::Rgb,
                    30 => Colors::Rgba,
                    _ => Colors::Yuv422,
                }
            }
            tag::SHOWN_HEIGHT => self.shown_height = Some(number).filter(|&height| height > 0),
            tag::FORMAT => {
                self.colors = match value {
                    1 => Colors::Yuv422,
                    2 => Colors::Raw,
                    3 => Colors::Rgb,
                    4 => Colors::Rgba,
                    _ => return Err(Error::Unsupported("this kind of samples")),
                }
            }
            tag::CODES => {
                self.code_kind = value & 15;
                self.has_differences = value & 16 > 0;
            }
            tag::PEAK_LEVEL if self.peaks.place > 0 => {
                self.peaks.level = value;
                let place = self.peaks.start + self.peaks.place as usize;
                self.peaks.next = place.saturating_sub(4);
            }
            tag::PEAK_PLACE_LOW | tag::PEAK_PLACE_HIGH => {
                let place = self.peaks.place;
                self.peaks.place = match tag {
                    tag::PEAK_PLACE_LOW => place & 0xffff_0000 | u32::from(value),
                    _ => place & 0xffff | u32::from(value) << 16,
                };
                self.peaks.start = self.at;
                self.peaks.level = 0;
            }
            _ => {
                // Chunks of something else. Larger ones consist of other tags.
                let chunk = tag.unsigned_abs();
                if chunk & 0xff00 == 0x4000 {
                    if chunk == 0x4001 {
                        self.peaks.level = 0;
                    }
                    self.at += 4 * number;
                }
            }
        }
        Ok(())
    }

    /// The end of the headers of the frame.
    fn start(&mut self) -> Result<Contents> {
        // What is stored of a sensor are four small pictures.
        let scale = if self.colors == Colors::Raw { 2 } else { 1 };
        let (last_width, last_height) = self.kept.size.unwrap_or((0, 0));
        let or = |own: usize, last: usize, low: usize| match (own, last) {
            (0, 0) => 8 * low,
            (0, last) => last,
            (own, _) => own,
        };
        let size = (
            or(self.width, last_width / scale, self.low_size.0),
            or(self.height, last_height / scale, self.low_size.1),
        );
        check_size(scale * size.0, scale * size.1)?;
        if self.shown_height.is_some_and(|shown| shown > size.1) {
            return Err(Error::Invalid("the height"));
        }
        self.kept.size = Some((scale * size.0, scale * size.1));
        let channels = self.colors.channels();
        Ok(Contents {
            size,
            shown_height: self.shown_height,
            colors: self.colors,
            bit_depth: self.bit_depth,
            has_two_frames: self.kept.has_two_frames,
            is_progressive: self.kept.is_progressive || self.colors == Colors::Raw,
            channels: (0..channels).map(|_| Default::default()).collect(),
        })
    }

    /// Finds the place for a band, and checks the size.
    fn place(&mut self, width: usize, height: usize) -> Result<&mut Option<Band>> {
        let contents = self.contents.as_mut();
        let contents = contents.ok_or(Error::Invalid("there is a band before the headers"))?;
        let (x_shift, _) = contents.colors.chroma().shifts(self.channel);
        let level = level(self.band, contents.has_two_frames);
        // Encoders fill up small pictures.
        let most = |size: usize| (size >> level) + 64;
        let is_fine = most(contents.size.0 >> x_shift) >= width && most(contents.size.1) >= height;
        if width < 3 || height < 3 || !is_fine {
            return Err(Error::Invalid("the size of a band"));
        }
        let bands = if contents.has_two_frames { 17 } else { 10 };
        let channel = contents.channels.get_mut(self.channel);
        let channel = channel.ok_or(Error::Invalid("the number of a channel"))?;
        let band = channel[..bands].get_mut(self.band);
        band.ok_or(Error::Invalid("the number of a band"))
    }

    /// Reads the small version of a channel, which has all its bits.
    fn read_low(&mut self) -> Result<()> {
        if self.contents.is_none() {
            self.contents = Some(self.start()?);
        }
        let (width, height) = self.low_size;
        self.band = 0;
        self.place(width, height)?;
        let data = self.data.get(self.at..self.at + 2 * width * height);
        let data = data.ok_or(Error::UnexpectedEnd)?;
        let samples = data.as_chunks().0.iter();
        *self.place(width, height)? = Some(Band {
            samples: samples.map(|&bytes| i16::from_be_bytes(bytes)).collect(),
            stride: width,
            width,
            height,
        });
        self.at += (2 * width * height).next_multiple_of(4);
        Ok(())
    }

    /// Reads details. A second pass has the higher bits of the same ones.
    fn read_high(&mut self, is_second_pass: bool) -> Result<()> {
        // A band that is not there.
        if self.band == 255 {
            return Ok(());
        }
        let (width, height) = self.high_size;
        // Rows are filled up with zeros.
        let stride = width.next_multiple_of(8);
        let mut band = match self.place(width, height)?.take() {
            Some(band) if is_second_pass && (band.width, band.height) == (width, height) => band,
            _ => Band::new(width, height, stride),
        };
        let mut kind = self.code_kind;
        // The small version of the difference between two frames always has these.
        if self.kept.has_two_frames && self.band == 7 && kind == 0 {
            kind = 1;
        }
        self.code_kind = 0;
        let data = self.data.get(self.at..).unwrap_or_default();
        let mut bits = BitReader::new(data);
        let result = self.read_coefficients(&mut band, &mut bits, kind, is_second_pass);
        if result.is_ok() && self.has_differences {
            for row in band.samples.chunks_exact_mut(stride) {
                let mut left = 0i16;
                for sample in &mut row[..width] {
                    left = left.wrapping_add(*sample);
                    *sample = left;
                }
            }
        }
        *self.place(width, height)? = Some(band);
        result?;
        bits.check()?;
        self.at += bits.position().div_ceil(8).next_multiple_of(4);
        Ok(())
    }

    fn read_coefficients(
        &mut self,
        band: &mut Band,
        bits: &mut BitReader,
        kind: u16,
        is_second_pass: bool,
    ) -> Result<()> {
        let codes = &self.codes[usize::from(kind > 0)];
        let quantizer = i32::from(self.quantizer);
        let is_lossless = self.encoding == 5;
        let mut at = 0;
        while let Some((run, value)) = codes.read(bits)? {
            let run = band.samples.get_mut(at..at + run);
            let run = run.ok_or(Error::Invalid("there are too many coefficients"))?;
            at += run.len();
            let value = match is_lossless {
                true => value,
                false => expand(value, kind) * quantizer,
            };
            if is_second_pass {
                for sample in run {
                    let all = *sample | (value << 8) as i16;
                    *sample = all.wrapping_mul(quantizer as i16);
                }
            } else if value != 0 {
                run.fill(value as i16);
            }
        }
        if self.peaks.level > 0 {
            for sample in &mut band.samples[..at] {
                if sample.unsigned_abs() > self.peaks.level {
                    let bytes = self.data.get(self.peaks.next..self.peaks.next + 2);
                    *sample = bytes.map_or(0, |bytes| i16::from_le_bytes([bytes[0], bytes[1]]));
                    self.peaks.next += 2;
                }
            }
        }
        Ok(())
    }
}

/// Small numbers stand for themselves, and larger ones for more.
#[inline(always)]
fn expand(value: i32, kind: u16) -> i32 {
    let size = value.abs();
    let size = match kind {
        0 => match size {
            0..40 => size,
            40..54 => 40 + 4 * (size - 40),
            54..64 => 40 + 4 * (14 + 4 * (size - 54)),
            // No encoder needs this one, and it has no meaning.
            _ => 0,
        },
        1 => size + ((768 * i64::from(size).pow(3)) >> 24) as i32,
        _ => size,
    };
    size * value.signum()
}

/// What is left to do for a channel.
enum Work<'a> {
    Frame(&'a mut Plane<u16>),
    /// Two frames that share a packet.
    Frames(&'a mut Plane<u16>, &'a mut Plane<u16>),
}

impl Contents {
    /// Puts the last level of a channel into a plane.
    fn show(&self, low: &Band, details: [&Band; 3], plane: &mut Plane<u16>) -> Result<()> {
        let most = (1 << self.bit_depth) - 1;
        let mut rows = plane.samples.chunks_exact_mut(plane.width);
        if self.is_progressive {
            let (left, right) = wavelet::halves(low, details)?;
            for (y, row) in rows.take(left.height).enumerate() {
                wavelet::widen(left.row(y), right.row(y), |x, sample| {
                    if let Some(place) = row.get_mut(x) {
                        *place = sample.clamp(0, most) as u16;
                    }
                });
            }
            return Ok(());
        }
        let (sum, difference) = wavelet::fields(low, details)?;
        for y in 0..sum.height {
            let (Some(first), Some(second)) = (rows.next(), rows.next()) else {
                break;
            };
            let samples = sum.row(y).iter().zip(difference.row(y));
            for ((&sum, &difference), (first, second)) in samples.zip(first.iter_mut().zip(second))
            {
                let (top, bottom) = wavelet::split(sum, difference);
                // Interlaced video always has 10 bits.
                *first = top.clamp(0, 1023) as u16;
                *second = bottom.clamp(0, 1023) as u16;
            }
        }
        Ok(())
    }

    fn decode_channel(&self, bands: &[Band], work: Work) -> Result<()> {
        let details = |first: usize| [&bands[first], &bands[first + 1], &bands[first + 2]];
        let mut low = wavelet::enlarge(&bands[0], details(1))?;
        if self.bit_depth == 12 {
            low.scale(2);
        }
        let mut low = wavelet::enlarge(&low, details(4))?;
        low.scale(2);
        match work {
            Work::Frame(plane) => self.show(&low, details(7), plane),
            Work::Frames(first, second) => {
                let mut difference = wavelet::enlarge(&bands[7], details(8))?;
                if (low.width, low.height) != (difference.width, difference.height) {
                    return Err(Error::Invalid("the size of a band"));
                }
                for (sum, difference) in low.samples.iter_mut().zip(&mut difference.samples) {
                    (*sum, *difference) = wavelet::split(*sum, *difference);
                }
                self.show(&low, details(14), first)?;
                self.show(&difference, details(11), second)
            }
        }
    }

    /// Decodes one frame or two. The result tells whether all of it was there.
    fn decode(mut self, threads: usize) -> Result<(Vec<Picture<u16>>, Result<()>)> {
        let mut result = Ok(());
        let count = if self.has_two_frames { 17 } else { 10 };
        let mut channels = Vec::with_capacity(self.channels.len());
        for bands in std::mem::take(&mut self.channels) {
            let [Some(low), ..] = &bands else {
                return Err(Error::Missing("a channel"));
            };
            // Without some of the details, the rest can still be shown.
            let (width, height) = (low.width, low.height);
            let mut sizes = vec![(width, height); 4];
            let factor = |band| 1 << (3 - level(band, self.has_two_frames));
            sizes.extend((4..count).map(|band| (width * factor(band), height * factor(band))));
            let bands = bands.into_iter().zip(sizes).map(|(band, (width, height))| {
                band.unwrap_or_else(|| {
                    result = Err(Error::UnexpectedEnd);
                    Band::new(width, height, width)
                })
            });
            channels.push(bands.collect::<Vec<_>>());
        }

        let (width, height) = self.size;
        let chroma = self.colors.chroma();
        let frames = 1 + usize::from(self.has_two_frames);
        let mut pictures = (0..frames)
            .map(|_| Picture::tight(width, height, chroma, channels.len(), 0))
            .collect::<Result<Vec<_>>>()?;
        let (first, second) = pictures.split_at_mut(1);
        let mut planes: Vec<_> = first[0].planes.iter_mut().map(Work::Frame).collect();
        if let Some(second) = second.first_mut() {
            let pairs = planes.into_iter().zip(&mut second.planes);
            let pairs = pairs.map(|(first, second)| match first {
                Work::Frame(first) => Work::Frames(first, second),
                both => both,
            });
            planes = pairs.collect();
        }
        // Cr is before Cb, and red before blue.
        if self.colors != Colors::Raw {
            planes.swap(1, 2);
        }
        let work: Vec<_> = channels.into_iter().zip(planes).collect();
        let failure = Mutex::new(None);
        parallel::for_each(threads, work, |(bands, work)| {
            if let Err(error) = self.decode_channel(&bands, work) {
                *failure.lock().unwrap() = Some(error);
            }
        });
        if let Some(error) = failure.into_inner().unwrap() {
            result = Err(error);
        }
        if self.colors == Colors::Rgba {
            for picture in &mut pictures {
                for sample in &mut picture.planes[3].samples {
                    // Its values are not used from end to end.
                    let value = (i32::from(*sample) - 256) * 8 * 9400;
                    *sample = (value >> 16).clamp(0, 4095) as u16;
                }
            }
        }
        if self.colors == Colors::Raw {
            let pictures = pictures
                .iter()
                .map(|picture| mosaic(picture, self.bit_depth));
            return Ok((pictures.collect::<Result<_>>()?, result));
        }
        Ok((pictures, result))
    }
}

/// Puts the four small pictures of a sensor together. They have the average of both greens, what
/// red and blue differ from it, and half of what the greens differ.
fn mosaic(parts: &Picture<u16>, bit_depth: u8) -> Result<Picture<u16>> {
    let [green, red, blue, half] = &parts.planes[..] else {
        return Err(Error::Missing("a channel"));
    };
    let width = green.width;
    let height = green.samples.len() / width;
    let mut picture = Picture::tight(2 * width, 2 * height, ChromaFormat::Gray, 1, 0)?;
    let (middle, most) = (1 << (bit_depth - 1), (1 << bit_depth) - 1);
    let rows = picture.planes[0].samples.chunks_exact_mut(4 * width);
    for (y, rows) in rows.enumerate() {
        let (first, second) = rows.split_at_mut(2 * width);
        let pairs = first.as_chunks_mut().0.iter_mut();
        for (x, (top, bottom)) in pairs.zip(second.as_chunks_mut().0).enumerate() {
            let sample = |plane: &Plane<u16>| i32::from(plane.samples[y * width + x]);
            let (green, half) = (sample(green), sample(half) - middle);
            let other = |plane| (sample(plane) - middle) * 2 + green;
            *top = [other(red), green + half].map(|value| value.clamp(0, most) as u16);
            *bottom = [green - half, other(blue)].map(|value| value.clamp(0, most) as u16);
        }
    }
    Ok(picture)
}

pub(crate) struct Decoder {
    threads: usize,
    codes: [Runs; 2],
    kept: Kept,
    /// The second frame of the last packet, which the next one shows.
    waiting: Option<Frame>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            codes: [Runs::first(), Runs::second()],
            kept: Kept::default(),
            waiting: None,
        }
    }
}

impl Format for Decoder {
    /// Every key frame has all that is needed.
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut parser = Parser::new(data, &self.codes, &mut self.kept);
        let parsed = parser.parse();
        let sample_type = parser.sample_type;
        let Some(contents) = parser.contents else {
            parsed?;
            if sample_type != 1 {
                return Err(Error::Missing("the contents of the frame"));
            }
            let frame = self.waiting.take();
            let mut frame = frame.ok_or(Error::Missing("the frame before this one"))?;
            frame.info.timestamp = timestamp;
            output.show(frame);
            return Ok(());
        };
        self.waiting = None;
        let (width, height) = contents.size;
        let height = contents.shown_height.unwrap_or(height);
        let is_raw = contents.colors == Colors::Raw;
        let scale = if is_raw { 2 } else { 1 };
        let mut info = FrameInfo::new(scale * width, scale * height, timestamp);
        info.sensor = is_raw.then_some(SensorPattern::Rggb);
        info.bit_depth = contents.bit_depth;
        if contents.colors == Colors::Rgba {
            info.alpha_depth = 12;
        }
        if contents.colors != Colors::Yuv422 {
            info.color = Color {
                matrix: if is_raw { 2 } else { 0 },
                full_range: Some(true),
                ..Color::default()
            };
        }
        // Which field comes first is not known.
        info.interlaced = (!contents.is_progressive).then_some(FieldOrder::TopFirst);
        info.is_key = true;
        let (pictures, result) = contents.decode(self.threads)?;
        let result = parsed.and(result);
        info.is_damaged = result.is_err();
        for (index, picture) in pictures.into_iter().enumerate() {
            let samples = Samples::Words(Arc::new(picture));
            let mut info = info.clone();
            if index > 0 {
                info.is_key = false;
                self.waiting = Some(Frame { samples, info });
            } else {
                output.show(Frame { samples, info });
            }
        }
        result
    }

    fn reset(&mut self) {
        self.waiting = None;
    }
}
