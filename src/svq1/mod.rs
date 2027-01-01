//! Sorenson Video 1, which QuickTime 3 and 4 used for most films on the web.
//!
//! It has no transform. Areas get smaller until each can be described by its mean and up to six
//! blocks out of a fixed set, which are added to it.

#[cfg(test)]
mod random;
mod tables;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::mpeg4::tables::MOTION_CODES;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::vlc::Vlc;

use tables::*;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// The codes for areas, with prediction or without.
struct AreaCodes {
    stages: [Vlc; 6],
    means: Vlc,
    blocks: [&'static [i8]; 4],
}

struct Codes {
    kinds: Vlc,
    vectors: Vlc,
    intra: AreaCodes,
    inter: AreaCodes,
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    let area = |stages: &[[(u8, u8); 8]; 6], means: &[(u16, u8)], blocks| AreaCodes {
        stages: stages.map(|codes| {
            Vlc::new(
                (0..)
                    .zip(codes)
                    .map(|(value, (code, length))| (code.into(), length, value)),
            )
        }),
        means: Vlc::new(
            (0..)
                .zip(means)
                .map(|(value, &(code, length))| (code.into(), length, value)),
        ),
        blocks,
    };
    Codes {
        kinds: Vlc::new(KINDS),
        vectors: Vlc::new(MOTION_CODES),
        intra: area(&INTRA_STAGES, &INTRA_MEANS, INTRA_BLOCKS),
        inter: area(&INTER_STAGES, &INTER_MEANS, INTER_BLOCKS),
    }
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Key,
    /// Predicted from the last picture.
    Predicted,
    /// The same, but no other picture is predicted from this one.
    Unused,
}

struct Header {
    kind: Kind,
    /// Only key frames have it.
    size: Option<(usize, usize)>,
    /// The number of the picture.
    number: u8,
}

impl Header {
    fn parse(bits: &mut BitReader, code: u32) -> Result<Header> {
        let number = bits.take(8) as u8;
        let kind = match bits.take(2) {
            0 => Kind::Key,
            1 => Kind::Predicted,
            2 => Kind::Unused,
            _ => return Err(Error::Invalid("the kind of a picture")),
        };
        let mut size = None;
        if kind == Kind::Key {
            if matches!(code, 0x50 | 0x60) {
                // A checksum of the packet.
                bits.skip(16);
            }
            if code ^ 0x10 >= 0x50 {
                // A message, which is scrambled.
                let count = bits.take(8);
                bits.skip(8 * count);
            }
            bits.skip(5);
            size = Some(match bits.take(3) {
                7 => (bits.take(12) as usize, bits.take(12) as usize),
                number => SIZES[number as usize],
            });
        }
        // Whether there are checksums.
        if bits.flag() {
            bits.skip(2);
            if bits.take(2) != 0 {
                return Err(Error::Invalid("the header"));
            }
        }
        if bits.flag() {
            bits.skip(8);
            // Bytes that are not used, each with a 1 before it.
            while bits.flag() {
                bits.skip(8);
                bits.check()?;
            }
        }
        match bits.left() {
            0 => Err(Error::UnexpectedEnd),
            _ => Ok(Header { kind, size, number }),
        }
    }
}

/// Some encoders scramble the start of each packet.
fn unscramble(data: &mut [u8]) -> Result<()> {
    let words = data.get_mut(4..36).ok_or(Error::UnexpectedEnd)?;
    let words = words.as_chunks_mut::<4>().0;
    for i in 0..4 {
        let [a, b, c, d] = words[i];
        let other = words[7 - i];
        words[i] = [c ^ other[0], d ^ other[1], a ^ other[2], b ^ other[3]];
    }
    Ok(())
}

/// Reads an area of 16x16 samples. With prediction, this is the difference.
fn read_area(
    bits: &mut BitReader,
    samples: &mut [u8],
    stride: usize,
    is_predicted: bool,
    swaps_means: bool,
) -> Result<()> {
    let codes = match is_predicted {
        true => &CODES.inter,
        false => &CODES.intra,
    };
    let mut areas = vec![0];
    // First all areas of one size, and then those of half the size.
    for level in (0..6).rev() {
        let (width, height) = (1 << ((4 + level) / 2), 1 << ((3 + level) / 2));
        let mut smaller = Vec::new();
        for first in areas {
            if level > 0 && bits.flag() {
                let step = if level % 2 == 1 {
                    stride * height / 2
                } else {
                    width / 2
                };
                smaller.extend([first, first + step]);
                continue;
            }
            let rows = samples[first..].chunks_mut(stride).take(height);
            let rows = rows.map(|row| &mut row[..width]);
            let stages = usize::from(codes.stages[level].read(bits)?);
            if stages == 0 {
                if !is_predicted {
                    rows.for_each(|row| row.fill(0));
                }
                continue;
            }
            let stages = stages - 1;
            let mut mean = i32::from(codes.means.read(bits)?);
            if is_predicted {
                mean -= 256;
                if swaps_means && mean.abs() == 128 {
                    mean = -mean;
                }
            }
            let mut sums = [mean; 64];
            if stages > 0 {
                let blocks = codes.blocks.get(level);
                let blocks = blocks.ok_or(Error::Invalid("blocks for a large area"))?;
                let size = width * height;
                for stage in 0..stages {
                    let number = 16 * stage + bits.take(4) as usize;
                    for (sum, &change) in sums.iter_mut().zip(&blocks[size * number..][..size]) {
                        *sum += i32::from(change);
                    }
                }
            }
            for (y, row) in rows.enumerate() {
                for (x, sample) in row.iter_mut().enumerate() {
                    // Large areas only have a mean.
                    let change = sums[(y * width + x) % 64];
                    let old = if is_predicted { i32::from(*sample) } else { 0 };
                    *sample = (old + change).clamp(0, 255) as u8;
                }
            }
        }
        areas = smaller;
    }
    Ok(())
}

/// A vector in half samples.
type Vector = [i32; 2];

fn middle(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(a.min(b).max(c))
}

fn read_vector(bits: &mut BitReader, near: [Vector; 3]) -> Result<Vector> {
    let mut vector = [0; 2];
    for (i, value) in vector.iter_mut().enumerate() {
        let mut change = i32::from(CODES.vectors.read(bits)?);
        if change != 0 && bits.flag() {
            change = -change;
        }
        // It has 6 bits.
        let sum = change + middle(near[0][i], near[1][i], near[2][i]);
        *value = sum << 26 >> 26;
    }
    Ok(vector)
}

/// Predicts a square of samples. Vectors cannot lead outside.
fn predict<const N: usize>(
    target: &mut [u8],
    source: &Plane<u8>,
    (x, y): (usize, usize),
    vector: Vector,
) {
    let place = |at: usize, vector: i32, size: usize| {
        let most = 2 * (size - N) as i32;
        (2 * at as i32 + vector).clamp(0, most) as usize
    };
    let (x, y) = (
        place(x, vector[0], source.width),
        place(y, vector[1], source.height),
    );
    let (right, down) = (x % 2, y % 2 * source.width);
    let first = y / 2 * source.width + x / 2;
    for (row, target) in target.chunks_mut(source.width).take(N).enumerate() {
        let at = |gap: usize| &source.samples[first + row * source.width + gap..][..N];
        let [a, b, c, d] = [at(0), at(right), at(down), at(right + down)];
        for (i, sample) in target[..N].iter_mut().enumerate() {
            let sum = |values: [&[u8]; 4]| values.iter().map(|v| u16::from(v[i])).sum::<u16>();
            // With only one direction this is the same as the mean of two samples.
            *sample = ((sum([a, b, c, d]) + 2) >> 2) as u8;
        }
    }
}

/// Reads a block of a picture that is predicted.
fn read_block(
    bits: &mut BitReader,
    target: &mut [u8],
    source: &Plane<u8>,
    (x, y): (usize, usize),
    vectors: &mut [Vector],
    swaps_means: bool,
) -> Result<()> {
    let stride = source.width;
    // The first one is to the left. Of the others, which are for each 8 samples, those from here
    // on belong to the row above, until they are replaced.
    let above = x / 8 + 2;
    let near = match y {
        0 => [vectors[0]; 3],
        _ => [vectors[0], vectors[above], vectors[above + 2]],
    };
    match CODES.kinds.read(bits)? {
        kind @ (0 | 3) => {
            vectors[0] = [0; 2];
            vectors[above..above + 2].fill([0; 2]);
            if kind == 3 {
                return read_area(bits, target, stride, false, false);
            }
            predict::<16>(target, source, (x, y), [0; 2]);
            return Ok(());
        }
        1 => {
            let vector = read_vector(bits, near)?;
            vectors[0] = vector;
            vectors[above..above + 2].fill(vector);
            predict::<16>(target, source, (x, y), vector);
        }
        _ => {
            let first = read_vector(bits, near)?;
            let near = match y {
                0 => [first; 3],
                _ => [first, vectors[above + 1], near[2]],
            };
            let second = read_vector(bits, near)?;
            let third = read_vector(bits, [first, second, vectors[above - 1]])?;
            let fourth = read_vector(bits, [first, second, third])?;
            vectors[0] = second;
            vectors[above] = third;
            vectors[above + 1] = fourth;
            for (number, vector) in [first, second, third, fourth].into_iter().enumerate() {
                let (right, down) = (number % 2 * 8, number / 2 * 8);
                let target = &mut target[down * stride + right..];
                predict::<8>(target, source, (x + right, y + down), vector);
            }
        }
    }
    read_area(bits, target, stride, true, swaps_means)
}

/// The size of Cb and Cr is rounded down, so the last row or column can be missing. They get the
/// one next to it.
fn with_edges(picture: Arc<Picture<u8>>, (width, height): Size) -> Arc<Picture<u8>> {
    let (width, height) = (width.div_ceil(4), height.div_ceil(4));
    if picture.planes[1].width >= width && picture.planes[1].height >= height {
        return picture;
    }
    let mut picture = Arc::unwrap_or_clone(picture);
    for plane in &mut picture.planes[1..] {
        let rows = (0..height).map(|y| {
            let start = y.min(plane.height - 1) * plane.width;
            &plane.samples[start..][..plane.width]
        });
        let samples = rows.flat_map(|row| (0..width).map(|x| row[x.min(row.len() - 1)]));
        *plane = Plane {
            samples: samples.collect(),
            width,
            height,
        };
    }
    Arc::new(picture)
}

/// Width and height of what is shown.
type Size = (usize, usize);

#[derive(Default)]
pub(crate) struct Decoder {
    /// The last picture that others are predicted from, and its size.
    last: Option<(Arc<Picture<u8>>, Size)>,
    last_number: Option<u8>,
    has_config: bool,
    is_damaged: bool,
}

impl Decoder {
    /// Reads all planes.
    fn read_picture(
        &self,
        bits: &mut BitReader,
        picture: &mut Picture<u8>,
        last: Option<&Picture<u8>>,
        swaps_means: bool,
    ) -> Result<()> {
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let width = plane.width;
            let mut vectors = vec![[0; 2]; width / 8 + 3];
            for (y, rows) in plane.samples.chunks_mut(16 * width).enumerate() {
                vectors[0] = [0; 2];
                for x in (0..width).step_by(16) {
                    let target = &mut rows[x..];
                    match last {
                        None => read_area(bits, target, width, false, false)?,
                        Some(last) => {
                            let source = &last.planes[index];
                            let place = (x, 16 * y);
                            read_block(bits, target, source, place, &mut vectors, swaps_means)?;
                        }
                    }
                }
            }
            bits.check()?;
        }
        Ok(())
    }
}

impl Format for Decoder {
    /// What is in there does not matter, but old files have nothing.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.has_config = !config.is_empty();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut data = Cow::Borrowed(data);
        let code = BitReader::new(&data).take(22);
        if code & !0x70 != 0 || code & 0x60 == 0 {
            return Err(Error::Invalid("this is no picture of Sorenson Video 1"));
        }
        if code != 0x20 {
            unscramble(data.to_mut())?;
        }
        let mut bits = BitReader::new(&data);
        bits.skip(22);
        let header = Header::parse(&mut bits, code)?;
        // An old encoder does not count, and mixes up two means.
        let last_number = self.last_number.replace(header.number);
        let swaps_means = header.number == 0 && last_number == Some(0) && !self.has_config;

        let (mut picture, size, last) = match (header.size, &self.last) {
            (Some(size), _) => {
                check_size(size.0, size.1)?;
                let plane = |index: usize| {
                    let part = if index == 0 { 1 } else { 4 };
                    let (width, height) = (size.0 / part, size.1 / part);
                    let (width, height) = (
                        width.next_multiple_of(16).max(16),
                        height.next_multiple_of(16).max(16),
                    );
                    Plane {
                        samples: vec![128; width * height],
                        width,
                        height,
                    }
                };
                let picture = Picture {
                    chroma: ChromaFormat::Yuv410,
                    planes: (0..3).map(plane).collect(),
                };
                (picture, size, None)
            }
            (None, Some((last, size))) => (Picture::clone(last), *size, Some(last.clone())),
            (None, None) => return Err(Error::Missing("the picture before")),
        };
        let result = self.read_picture(&mut bits, &mut picture, last.as_deref(), swaps_means);
        let is_key = header.kind == Kind::Key;
        let is_damaged = result.is_err() || self.is_damaged && !is_key;
        let picture = Arc::new(picture);
        if header.kind != Kind::Unused {
            self.last = Some((picture.clone(), size));
            self.is_damaged = is_damaged;
        }
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = is_key;
        info.is_damaged = is_damaged;
        let samples = Samples::Bytes(with_edges(picture, size));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.last_number = None;
        self.is_damaged = false;
    }
}
