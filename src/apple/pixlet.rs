//! Pixlet. A picture is stored as a small version of it and the details that are missing there,
//! for four sizes that follow each other.

use std::sync::Arc;

use super::Numbers;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};

pub(super) const LEVELS: usize = 4;

/// What comes before the coefficients of each band.
pub(super) const MAGIC: u32 = 0xdead_beef;

/// A part of a plane. Each row is `stride` after the one before.
struct Band<'a> {
    samples: &'a mut [i16],
    stride: usize,
    width: usize,
    height: usize,
}

/// Reads a number below `(1 << size) - 1`, where 0 has one bit less, after one that counts how
/// often that fits.
fn read_rest(bits: &mut BitReader, size: u32, count: u32) -> u32 {
    let value = bits.peek(size);
    let most = count.wrapping_mul((1 << size) - 1);
    match value {
        0 | 1 => {
            bits.skip(size - 1);
            most
        }
        _ => {
            bits.skip(size);
            most.wrapping_add(value - 1)
        }
    }
}

/// Counts bits that are 1, up to `most`. The bit after fewer ones is a 0.
fn read_ones(bits: &mut BitReader, most: u32) -> u32 {
    let ones = (!bits.peek(most))
        .wrapping_shl(32 - most)
        .leading_zeros()
        .min(most);
    bits.skip((ones + 1).min(most));
    ones
}

/// How the numbers of a band are stored.
enum Kind {
    Low,
    High {
        /// The size of large numbers.
        bits: u32,
        quantizer: i32,
        /// How fast the size of codes changes.
        speed: i32,
    },
}

/// Reads the coefficients of a band. The sizes of the codes follow the last ones, and there are
/// runs of zeros after small ones.
fn read_band(bits: &mut BitReader, band: Band, kind: &Kind) -> Result<()> {
    let total = band.width * band.height;
    let wrong = Error::Invalid("the coefficients");
    let (mut state, mut extra, mut at) = (3i64, 0, 0);
    while at < total {
        let sum = (state >> 8) + 3;
        if sum & 0xfff_ffff == 0 {
            return Err(wrong);
        }
        let size = (sum as u32).ilog2().min(14);
        let (most, large) = match *kind {
            Kind::Low => (8, 16),
            Kind::High { bits, .. } => (25 - bits, bits),
        };
        let number = match read_ones(bits, most) {
            ones if ones >= most => bits.take(large),
            _ if size == 0 => return Err(wrong),
            ones => read_rest(bits, size, ones),
        };
        let number = number.wrapping_add(extra);
        let half = i64::from(number.wrapping_add(1) >> 1);
        let is_negative = number & 1 == 1;
        let (value, speed) = match *kind {
            Kind::Low => (half, 120),
            Kind::High {
                quantizer, speed, ..
            } if number > 0 => {
                let quantizer = i64::from(quantizer);
                (quantizer * half + (quantizer >> 1), i64::from(speed))
            }
            Kind::High { speed, .. } => (0, i64::from(speed)),
        };
        let value = if is_negative { -value } else { value };
        band.samples[at / band.width * band.stride + at % band.width] = value as i16;
        at += 1;
        let change = speed.wrapping_mul(number.into());
        state = state.wrapping_add(change.wrapping_sub(speed.wrapping_mul(state) >> 8));
        extra = 0;
        if !(0..64).contains(&state) || at >= total {
            continue;
        }

        let size = ((state as u32 + 8) >> 5) + (state as u32).leading_zeros() - 24;
        let run = match (read_ones(bits, 8), kind) {
            (ones @ 0..8, _) => read_rest(bits, size, ones),
            (_, Kind::Low) => bits.take(16),
            _ => {
                let size_of_run = if bits.flag() { 16 } else { 8 };
                bits.take(size_of_run) + 8 * ((1 << size) - 1)
            }
        };
        let end = at + run as usize;
        if run > 0xffff || end > total {
            return Err(wrong);
        }
        for at in at..end {
            band.samples[at / band.width * band.stride + at % band.width] = 0;
        }
        bits.check()?;
        at = end;
        state = 0;
        extra = u32::from(run < 0xffff);
    }
    bits.align();
    bits.check()
}

/// Makes two samples out of each of a small version (`low`) and of its details. Each of them has
/// a function that gives what is at a place, also a bit outside.
#[inline(always)]
fn combine(low: [i16; 4], high: [i16; 3], scale: u64) -> (i16, i16) {
    let [low_0, low_1, low_2, low_3] = low.map(i64::from);
    let [high_0, high_1, high_2] = high.map(i64::from);
    let first = -325392907 * (low_0 + low_2) + 3687786320 * low_1 + 1518500249 * (high_0 + high_1);
    let second =
        -65078576 * (low_0 + low_3) + 1583578880 * (low_1 + low_2) + 303700064 * (high_0 + high_2)
            - 3644400640 * high_1;
    let scaled = |value: i64| {
        let value = ((value >> 32) as u64).wrapping_mul(scale) >> 32;
        (value as i32).clamp(-0x8000, 0x7fff) as i16
    };
    (scaled(first), scaled(second))
}

/// The places that [`combine`] needs, as the samples are mirrored at the edges.
fn places(at: usize, half: usize) -> ([usize; 4], [usize; 3]) {
    let last = half - 1;
    let low = [
        at.checked_sub(1).unwrap_or(1.min(last)),
        at,
        if at < last { at + 1 } else { last },
        match last - at {
            0 => last.saturating_sub(1),
            1 => last,
            _ => at + 2,
        },
    ];
    let high = [
        at.saturating_sub(1),
        at,
        if at < last {
            at + 1
        } else {
            last.saturating_sub(1)
        },
    ];
    (low, high)
}

/// Makes the picture in the first corner of a plane twice as large in both directions.
fn enlarge(plane: &mut Plane<i16>, (width, height): (usize, usize), (across, down): (u64, u64)) {
    let stride = plane.width;
    let half = width / 2;
    let mut all = vec![0; width * height];
    for (from, to) in plane
        .samples
        .chunks(stride)
        .zip(all.chunks_exact_mut(width))
    {
        let (low, high) = from[..width].split_at(half);
        let pairs = to.as_chunks_mut::<2>().0;
        let edges = 1..half.saturating_sub(2).max(1);
        for (at, pair) in pairs.iter_mut().enumerate() {
            let (first, second) = if edges.contains(&at) {
                let low = low[at - 1..at + 3].first_chunk().unwrap();
                let high = high[at - 1..at + 2].first_chunk().unwrap();
                combine(*low, *high, across)
            } else {
                let places = places(at, half);
                combine(
                    places.0.map(|at| low[at]),
                    places.1.map(|at| high[at]),
                    across,
                )
            };
            *pair = [first, second];
        }
    }
    let half = height / 2;
    let (low, high) = all.split_at(half * width);
    for (at, rows) in plane.samples.chunks_mut(2 * stride).take(half).enumerate() {
        let places = places(at, half);
        let low = places.0.map(|at| &low[at * width..][..width]);
        let high = places.1.map(|at| &high[at * width..][..width]);
        let (first, second) = rows.split_at_mut(stride);
        for (x, (first, second)) in first[..width].iter_mut().zip(second).enumerate() {
            let pair = combine(low.map(|row| row[x]), high.map(|row| row[x]), down);
            (*first, *second) = pair;
        }
    }
}

/// Reads a plane.
fn read_plane(data: &mut Numbers, plane: &mut Plane<i16>) -> Result<()> {
    let mut scales = [(0, 0); LEVELS];
    for scale in scales.iter_mut().rev() {
        let mut next = || match data.long()? as i32 {
            0 => Err(Error::Invalid("the scale is 0")),
            number => Ok((1_000_000 << 32) / i64::from(number) as u64),
        };
        let down = next()?;
        *scale = (next()?, down);
    }
    data.long()?;
    let stride = plane.width;
    let (width, height) = (plane.width >> LEVELS, plane.height >> LEVELS);
    plane.samples[0] = data.word()? as i16;
    let bits = &mut BitReader::new(data.0);
    // The first row, the first column and the rest.
    for (start, width, height) in [
        (1, width - 1, 1),
        (stride, 1, height - 1),
        (stride + 1, width - 1, height - 1),
    ] {
        let band = Band {
            samples: &mut plane.samples[start..],
            stride,
            width,
            height,
        };
        read_band(bits, band, &Kind::Low)?;
    }
    data.0 = &data.0[bits.position() / 8..];

    for index in 0..3 * LEVELS {
        let shift = LEVELS - index / 3;
        let (width, height) = (plane.width >> shift, plane.height >> shift);
        let mut next = || Ok(data.long()? as i32);
        let [a, b, quantizer, speed] = [next()?, next()?, next()?, next()?];
        if data.long()? != MAGIC {
            return Err(Error::Invalid("the start of a band"));
        }
        let largest = if i64::from(b) >= i64::from(a).abs() {
            b
        } else {
            a
        };
        let largest = (largest ^ largest >> 31) as u32;
        let size = match largest {
            0 => 1,
            _ => largest.ilog2() + 2,
        };
        if size > 16 {
            return Err(Error::Invalid("the size of coefficients"));
        }
        let start = match index % 3 {
            0 => width,
            1 => height * stride,
            _ => height * stride + width,
        };
        let band = Band {
            samples: &mut plane.samples[start..],
            stride,
            width,
            height,
        };
        let bits = &mut BitReader::new(data.0);
        let kind = Kind::High {
            bits: size,
            quantizer,
            speed,
        };
        read_band(bits, band, &kind)?;
        data.0 = &data.0[bits.position() / 8..];
    }

    // The small version has only differences: from the sum of those above, and from the left.
    let mut sums = vec![0i16; width];
    for row in plane.samples.chunks_mut(stride).take(height) {
        let mut before = 0i16;
        for (sample, sum) in row.iter_mut().zip(&mut sums) {
            *sum = sum.wrapping_add(*sample);
            before = before.wrapping_add(*sum);
            *sample = before;
        }
    }
    for (level, scale) in scales.into_iter().enumerate() {
        let shift = LEVELS - 1 - level;
        enlarge(plane, (plane.width >> shift, plane.height >> shift), scale);
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Decoder;

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut data = Numbers(data);
        let size = data.long()? as usize;
        let own = size.checked_sub(4).and_then(|size| data.0.get(..size));
        data.0 = own.ok_or(Error::UnexpectedEnd)?;
        data.array::<8>()?;
        if data.long()? != 1 {
            return Err(Error::Invalid("the header"));
        }
        data.long()?;
        let [width, height] = [data.long()?, data.long()?].map(|size| size as usize);
        check_size(width, height)?;
        if data.long()? != LEVELS as u32 {
            return Err(Error::Invalid("the number of sizes"));
        }
        let depth = data.long()?;
        if !(8..=15).contains(&depth) {
            return Err(Error::Unsupported("this number of bits"));
        }
        data.array::<8>()?;
        let step = 2 << LEVELS;
        let (all_width, all_height) = (width.next_multiple_of(step), height.next_multiple_of(step));
        let format = ChromaFormat::Yuv420;
        let mut numbers = Picture::new(all_width, all_height, format, 3, 0i16)?;
        let mut planes = numbers.planes.iter_mut();
        let result = planes.try_for_each(|plane| read_plane(&mut data, plane));

        let largest = (1i64 << depth) - 1;
        let half = 1i32 << (depth - 1);
        let planes = numbers
            .planes
            .into_iter()
            .enumerate()
            .map(|(index, plane)| {
                let luma = |sample: i16| {
                    // It is stored as its square root.
                    let sample = i64::from(sample).clamp(0, largest);
                    (sample * sample * 65535 / largest / largest) as u16
                };
                let chroma = |sample: i16| {
                    let sample = (i32::from(sample) + half).clamp(0, largest as i32);
                    (sample << (16 - depth)) as u16
                };
                let samples = plane.samples.into_iter();
                Plane {
                    width: plane.width,
                    height: plane.height,
                    samples: match index {
                        0 => samples.map(luma).collect(),
                        _ => samples.map(chroma).collect(),
                    },
                }
            });
        let picture = Picture {
            chroma: format,
            planes: planes.collect(),
        };
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = true;
        info.is_damaged = result.is_err();
        info.bit_depth = 16;
        info.color.full_range = Some(true);
        let samples = Samples::Words(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
