//! LCEVC (ISO/IEC 23094-2), which adds details to the video of another format.

mod details;
mod entropy;
mod header;
#[cfg(test)]
mod random;
mod scale;

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::picture::{ChromaFormat, Picture, Plane, Sample, check_size};

use header::{NAME, Scale, Settings, State};
use scale::MIDDLE;

/// Adds the details of LCEVC (ISO/IEC 23094-2), Low Complexity Enhancement Video Coding, to
/// frames that another decoder made.
///
/// The video itself is in another format, mostly H.264 or HEVC, and can be shown without
/// this. The details make it larger and better. They are stored in user data of that format
/// (SEI with type 4), in units with types of their own, or in another track.
///
/// Frames of decoders that are not in this library can be made with [`Frame::from_planes`].
///
/// ```no_run
/// # fn next() -> Option<(video_tracer::Frame, Vec<u8>)> { None }
/// let mut enhancer = video_tracer::Enhancer::new();
/// // Frames in the order in which they are shown, and the data for each of them.
/// while let Some((frame, data)) = next() {
///     let frame = enhancer.enhance(&frame, &data).unwrap_or(frame);
///     println!("{}x{}", frame.width(), frame.height());
/// }
/// ```
#[derive(Debug, Default)]
pub struct Enhancer {
    state: State,
    /// The details that stay from frame to frame, for each plane.
    memory: Vec<Plane<i16>>,
    /// Whether some of these are missing.
    is_damaged: bool,
}

impl Enhancer {
    /// Starts without any data.
    pub fn new() -> Enhancer {
        Enhancer::default()
    }

    /// The same for data of a certain version, from 0 to 2. Streams tell their version, except
    /// for some from before the format became a standard. Their frames are damaged if this
    /// takes them for version 2, which it does otherwise.
    pub fn with_version(version: u8) -> Enhancer {
        Enhancer {
            state: State::with_version(version),
            ..Enhancer::default()
        }
    }

    /// Adds details to a frame. This must get the frames in the order in which they are shown.
    /// `data` is a unit of LCEVC with or without a start code, or the content of user data
    /// with it, without the bytes that prevent start codes there.
    ///
    /// The new frame keeps the timestamp. After an error, the frame can be shown as it is, and
    /// the next ones lack some details, until these start again. [`Frame::is_damaged`] tells
    /// it, also if only some of the details of a frame are damaged.
    ///
    /// Streams can ask for noise, and leave it to decoders how to make it. This one
    /// adds none.
    pub fn enhance(&mut self, base: &Frame, data: &[u8]) -> Result<Frame> {
        // Until the end of this, which an error may prevent.
        let was_damaged = std::mem::replace(&mut self.is_damaged, true);
        let (is_key, data) = unit(data)?;
        let parts = self.state.parse(&data, is_key)?;
        let (details, version) = (&parts.details, self.state.version());
        let settings = self.state.settings()?;
        check(base, settings)?;
        let mut is_damaged = false;
        if !settings.has_memory {
            self.memory.clear();
        } else if details.is_fresh || !has_memory_for(&self.memory, settings) {
            is_damaged = !details.is_fresh;
            self.memory = clear_memory(settings);
        } else {
            is_damaged = was_damaged;
        }
        let mut planes = Vec::new();
        let count = match settings.chroma {
            ChromaFormat::Gray => 1,
            _ => 3,
        };
        for plane in 0..count {
            let chunks = parts.chunks.get(plane);
            let mut add = |target: &mut Plane<i16>, layer| {
                if let Some(chunks) = chunks {
                    let place = (layer, plane);
                    let added = details::add(target, settings, details, chunks, place, version);
                    is_damaged |= added.is_err();
                }
            };
            let mut samples = load(base, plane, settings.plane_size(2, plane));
            if settings.scales[1] != Scale::Not {
                samples = scale::enlarge(&samples, settings.scales[1], settings);
            }
            add(&mut samples, 1);
            if settings.scales[0] != Scale::Not {
                samples = scale::enlarge(&samples, settings.scales[0], settings);
            }
            match self.memory.get_mut(plane) {
                Some(memory) => {
                    add(memory, 0);
                    for (sample, more) in samples.samples.iter_mut().zip(&memory.samples) {
                        *sample = sample.saturating_add(*more);
                    }
                }
                None => add(&mut samples, 0),
            }
            let mut samples = store(&samples, settings.depth);
            if plane == 0 && self.state.sharpness > 0 {
                scale::sharpen(&mut samples, self.state.sharpness, settings.depth);
            }
            planes.push(samples);
        }
        let mut frame = self.finish(base, &planes)?;
        frame.info.is_damaged |= is_damaged;
        self.is_damaged = is_damaged;
        Ok(frame)
    }

    /// Cuts off what is not shown.
    fn finish(&self, base: &Frame, planes: &[Plane<u16>]) -> Result<Frame> {
        let settings = self.state.settings()?;
        let (x, y) = settings.chroma.shifts(1);
        let [left, right, top, bottom] = self.state.crop;
        let crop = [left << x, right << x, top << y, bottom << y];
        let width = settings.size.0.saturating_sub(crop[0] + crop[1]);
        let height = settings.size.1.saturating_sub(crop[2] + crop[3]);
        check_size(width, height)?;
        let depth = settings.depth;
        let samples = match depth {
            8 => Samples::Bytes(Arc::new(cut(
                planes,
                settings.chroma,
                (width, height),
                &crop,
            ))),
            _ => Samples::Words(Arc::new(cut(
                planes,
                settings.chroma,
                (width, height),
                &crop,
            ))),
        };
        let mut info = FrameInfo {
            width,
            height,
            bit_depth: depth as u8,
            ..base.info.clone()
        };
        let is_even = settings.scales.iter().all(|scale| *scale != Scale::Width);
        info.pixel_aspect = self.state.aspect.or(info.pixel_aspect.filter(|_| is_even));
        info.color = self.state.color.unwrap_or(info.color);
        Ok(Frame { samples, info })
    }
}

/// Finds out where the unit starts, and whether it needs nothing before it. Takes out the bytes
/// that prevent start codes.
fn unit(data: &[u8]) -> Result<(bool, Vec<u8>)> {
    let data = data.strip_prefix(&NAME).unwrap_or(data);
    let data = match data {
        [0, 0, 1, rest @ ..] | [0, 0, 0, 1, rest @ ..] => rest,
        _ => data,
    };
    let (kind, data) = match data {
        [first @ (0x79 | 0x7b), 0xff, rest @ ..] => (first >> 1 & 31, rest),
        _ => return Err(Error::Invalid("this is not LCEVC")),
    };
    // A bit that is 1 comes after the data.
    let end = data.iter().rposition(|byte| *byte != 0);
    let end = end.filter(|end| data[*end] == 0x80);
    let data = &data[..end.ok_or(Error::UnexpectedEnd)?];
    let mut unit = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &byte in data {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        unit.push(byte);
    }
    Ok((kind == 29, unit))
}

/// Whether the details are for this frame.
fn check(base: &Frame, settings: &Settings) -> Result<()> {
    if base.chroma_format() != settings.chroma {
        return Err(Error::Invalid("the details are for other kinds of chroma"));
    }
    if base.bit_depth(0) > 15 {
        return Err(Error::Unsupported("LCEVC for 16 bits"));
    }
    // Streams tell sizes that are multiples of a block, and the frame may be a bit smaller.
    let size = settings.layer_size(2);
    let is_near = |a: usize, b: usize| a <= b && b - a < 16;
    match is_near(base.width(), size.0) && is_near(base.height(), size.1) {
        true => Ok(()),
        false => Err(Error::Invalid("the details are for frames of another size")),
    }
}

fn clear_memory(settings: &Settings) -> Vec<Plane<i16>> {
    let plane = |plane| {
        let (width, height) = settings.plane_size(0, plane);
        Plane {
            samples: vec![0; width * height],
            width,
            height,
        }
    };
    (0..settings.planes).map(plane).collect()
}

fn has_memory_for(memory: &[Plane<i16>], settings: &Settings) -> bool {
    let sizes = memory.iter().map(|plane| (plane.width, plane.height));
    sizes.eq((0..settings.planes).map(|plane| settings.plane_size(0, plane)))
}

/// Gives samples 15 bits, with 0 in the middle. The last ones are repeated if some are missing.
fn load(frame: &Frame, plane: usize, (width, height): (usize, usize)) -> Plane<i16> {
    let shift = 15 - u32::from(frame.bit_depth(plane));
    let load = |sample: u16| (i32::from(sample) << shift) - MIDDLE;
    let mut samples = Vec::with_capacity(width * height);
    let mut add = |row: &mut dyn Iterator<Item = u16>| {
        let start = samples.len();
        samples.extend(row.take(width).map(|sample| load(sample) as i16));
        let last = samples.last().copied().unwrap_or(0);
        samples.resize(start + width, last);
    };
    if let Some(rows) = frame.rows(plane) {
        rows.take(height)
            .for_each(|row| add(&mut row.iter().map(|sample| u16::from(*sample))));
    }
    if let Some(rows) = frame.rows_16(plane) {
        rows.take(height)
            .for_each(|row| add(&mut row.iter().copied()));
    }
    while samples.len() < width * height {
        samples.extend_from_within(samples.len().saturating_sub(width)..);
    }
    Plane {
        samples,
        width,
        height,
    }
}

/// Gives samples the number of bits that the stream wants.
fn store(plane: &Plane<i16>, depth: u32) -> Plane<u16> {
    let shift = 15 - depth;
    let (half, most) = (1 << (shift - 1), (1 << depth) - 1);
    let store =
        |sample: &i16| ((i32::from(*sample) + MIDDLE + half) >> shift).clamp(0, most) as u16;
    Plane {
        samples: plane.samples.iter().map(store).collect(),
        width: plane.width,
        height: plane.height,
    }
}

fn cut<S: Sample>(
    planes: &[Plane<u16>],
    chroma: ChromaFormat,
    (width, height): (usize, usize),
    crop: &[usize; 4],
) -> Picture<S> {
    let plane = |(number, plane): (usize, &Plane<u16>)| {
        let (x, y) = chroma.shifts(number);
        let (width, height) = (width.div_ceil(1 << x), height.div_ceil(1 << y));
        let rows = plane.samples.chunks_exact(plane.width);
        let rows = rows.skip(crop[2] >> y).take(height);
        let mut samples = Vec::with_capacity(width * height);
        for row in rows {
            let row = &row[crop[0] >> x..][..width];
            samples.extend(row.iter().map(|sample| S::from_word(*sample)));
        }
        Plane {
            samples,
            width,
            height,
        }
    };
    Picture {
        chroma,
        planes: planes.iter().enumerate().map(plane).collect(),
    }
}
