//! Sorenson Video 3, which QuickTime 5 and 6 used for most films on the web.
//!
//! It was made out of an early draft of H.264: 4x4 blocks, prediction from the samples around
//! them and macroblocks in many parts. It has B pictures too, and vectors in thirds of a sample.

mod intra;
#[cfg(test)]
mod random;
mod tables;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::inflate::inflate;
use crate::output::Output;
use crate::picture::{ChromaFormat, Lines, Picture, check_size};

use intra::{Around, Place};
pub(crate) use tables::ZIGZAG;
use tables::*;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// Takes a number. Before each of its bits there is a 0, and at the end a 1.
pub(crate) fn number(bits: &mut BitReader) -> Result<u32> {
    let word = bits.peek(32);
    let count = (word & 0xaaaa_aaaa).leading_zeros() / 2;
    if count == 16 {
        return Err(Error::Invalid("a number is too long"));
    }
    bits.skip(2 * count + 1);
    let value = (0..count).fold(1, |value, i| value << 1 | (word >> (30 - 2 * i) & 1));
    Ok(value - 1)
}

/// 0, 1, -1, 2, -2...
pub(crate) fn signed_number(bits: &mut BitReader) -> Result<i32> {
    let value = number(bits)? as i32;
    let size = (value + 1) >> 1;
    Ok(if value & 1 == 1 { size } else { -size })
}

/// What is in the sample description of MOV files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    size: Option<(usize, usize)>,
    has_halves: bool,
    has_thirds: bool,
    /// There are no B pictures.
    low_delay: bool,
    /// Parts of the packets are scrambled with this.
    watermark: Option<[u8; 2]>,
}

impl Default for Header {
    fn default() -> Header {
        Header {
            size: None,
            has_halves: true,
            has_thirds: true,
            low_delay: false,
            watermark: None,
        }
    }
}

impl Header {
    fn parse(config: &[u8]) -> Result<Header> {
        let start = config.windows(4).position(|name| name == b"SEQH");
        let Some(start) = start else {
            return Ok(Header::default());
        };
        let rest = &config[start + 4..];
        let (size, rest) = rest.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let size = u32::from_be_bytes(*size) as usize;
        let data = rest.get(..size).ok_or(Error::UnexpectedEnd)?;
        let mut bits = BitReader::new(data);
        let size = match bits.take(3) {
            7 => (bits.take(12) as usize, bits.take(12) as usize),
            code => SIZES[code as usize],
        };
        let mut header = Header {
            size: Some(size),
            has_halves: bits.flag(),
            has_thirds: bits.flag(),
            low_delay: bits.take(5) & 1 == 1,
            watermark: None,
        };
        bits.skip(1);
        skip_extra(&mut bits)?;
        if bits.flag() {
            header.watermark = Some(watermark(data, &mut bits)?);
        }
        Ok(header)
    }
}

/// Skips bytes that are not used, each with a 1 before it.
fn skip_extra(bits: &mut BitReader) -> Result<()> {
    while bits.flag() {
        bits.skip(8);
        bits.check()?;
    }
    bits.check()
}

/// The checksum of the picture that is the watermark.
fn watermark(data: &[u8], bits: &mut BitReader) -> Result<[u8; 2]> {
    let (width, height) = (number(bits)? as usize, number(bits)? as usize);
    number(bits)?;
    bits.skip(10);
    number(bits)?;
    bits.align();
    bits.check()?;
    check_size(width, height)?;
    let picture = inflate(&data[bits.position() / 8..], 4 * width * height)?;
    let checksum = picture.iter().fold(0u16, |checksum, &byte| {
        (0..8).fold(checksum ^ u16::from(byte) << 8, |checksum, _| {
            (checksum << 1) ^ ((checksum >> 15) * 0x1021)
        })
    });
    Ok(checksum.to_le_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    P,
    B,
    I,
}

/// Finds the slices in a packet.
fn split(mut data: &[u8], watermark: Option<[u8; 2]>) -> Result<Vec<(u8, Vec<u8>)>> {
    let mut slices = Vec::new();
    while let Some((&first, rest)) = data.split_first() {
        let length = usize::from(first >> 5 & 3);
        let is_valid = matches!(first & 0x9f, 1 | 2) && length > 0;
        if !is_valid || rest.len() < length {
            if slices.is_empty() {
                return Err(Error::Invalid("the start of a slice"));
            }
            break;
        }
        let size = rest[..length]
            .iter()
            .fold(0, |size, &byte| size << 8 | usize::from(byte));
        // The bytes for the size are in the way, so what belongs there is at the end.
        let end = size + length;
        if size < length - 1 || rest.len() < end {
            if slices.is_empty() {
                return Err(Error::UnexpectedEnd);
            }
            break;
        }
        let mut slice = [&rest[size + 1..end], &rest[length..=size]].concat();
        if let Some(watermark) = watermark {
            let scrambled = slice.iter_mut().skip(1).take(4);
            scrambled
                .zip(watermark.iter().cycle())
                .for_each(|(byte, key)| *byte ^= key);
        }
        slices.push((first & 0x9f, slice));
        data = &rest[end..];
    }
    match slices.is_empty() {
        true => Err(Error::UnexpectedEnd),
        false => Ok(slices),
    }
}

struct Slice<'a> {
    kind: Kind,
    /// The number of the picture.
    number: u8,
    quantizer: usize,
    /// Macroblocks can change the quantizer.
    is_adaptive: bool,
    bits: BitReader<'a>,
}

impl Slice<'_> {
    fn parse(code: u8, data: &[u8], macroblocks: usize, has_watermark: bool) -> Result<Slice<'_>> {
        let mut bits = BitReader::new(data);
        let kind = match number(&mut bits)? {
            0 => Kind::P,
            1 => Kind::B,
            2 => Kind::I,
            _ => return Err(Error::Invalid("the kind of a picture")),
        };
        if code == 2 {
            // The number of the first macroblock.
            let most = macroblocks as u32 - 1;
            bits.skip(if macroblocks < 64 {
                6
            } else {
                1 + most.ilog2()
            });
        } else if bits.flag() {
            return Err(Error::Unsupported("encrypted Sorenson Video 3"));
        }
        let number = bits.take(8) as u8;
        let quantizer = bits.take(5) as usize;
        let is_adaptive = bits.flag();
        bits.skip(if has_watermark { 5 } else { 4 });
        skip_extra(&mut bits)?;
        Ok(Slice {
            kind,
            number,
            quantizer,
            is_adaptive,
            bits,
        })
    }
}

/// A vector in sixths of a sample.
type Vector = [i16; 2];

/// A picture that others are predicted from.
struct Reference {
    picture: Arc<Picture<u8>>,
    /// How each macroblock is split, unless it just repeats the picture before or is not
    /// predicted from it.
    parts: Vec<Option<u8>>,
    /// One for each 4x4 block.
    vectors: Vec<Vector>,
    is_damaged: bool,
}

/// How exact vectors are, or that they come from the next picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Steps {
    Full,
    Halves,
    Thirds,
    /// Halves without anything in the stream. The factor and divisor for the two directions.
    Direct([(i32, i32); 2]),
}

/// How samples between others are made: factors for the sample and those to the right, below
/// and both, then what to add, a factor and a shift instead of a division.
type Mix = ([u32; 4], u32, u32, u32);

/// By fractions to the right, and then down.
const HALVES: [Mix; 4] = [
    ([1, 0, 0, 0], 0, 1, 0),
    ([1, 1, 0, 0], 1, 1, 1),
    ([1, 0, 1, 0], 1, 1, 1),
    ([1, 1, 1, 1], 2, 1, 2),
];

const THIRDS: [Mix; 9] = [
    ([1, 0, 0, 0], 0, 1, 0),
    ([2, 1, 0, 0], 1, 683, 11),
    ([1, 2, 0, 0], 1, 683, 11),
    ([2, 0, 1, 0], 1, 683, 11),
    ([4, 3, 3, 2], 6, 2731, 15),
    ([3, 4, 2, 3], 6, 2731, 15),
    ([1, 0, 2, 0], 1, 683, 11),
    ([3, 2, 4, 3], 6, 2731, 15),
    ([2, 3, 3, 4], 6, 2731, 15),
];

/// Writes rows of `W` samples, or takes the mean with what is there.
fn mix<const W: usize>(
    target: &mut [u8],
    stride: usize,
    height: usize,
    (source, source_stride): (&[u8], usize),
    (factors, round, factor, shift): Mix,
    averages: bool,
) {
    let row_at = |at: usize| -> &[u8; W] { source[at..][..W].try_into().unwrap() };
    for (y, row) in target.chunks_mut(stride).take(height).enumerate() {
        let row: &mut [u8; W] = (&mut row[..W]).try_into().unwrap();
        let at = y * source_stride;
        let below = at + source_stride;
        let a = row_at(at);
        let mut mixed = *a;
        if shift > 0 {
            let (b, c, d) = (row_at(at + 1), row_at(below), row_at(below + 1));
            for (i, sample) in mixed.iter_mut().enumerate() {
                let sum = factors[0] * u32::from(a[i])
                    + factors[1] * u32::from(b[i])
                    + factors[2] * u32::from(c[i])
                    + factors[3] * u32::from(d[i]);
                *sample = (((sum + round) * factor) >> shift) as u8;
            }
        }
        match averages {
            false => *row = mixed,
            true => {
                for (target, sample) in row.iter_mut().zip(mixed) {
                    *target = ((u16::from(*target) + u16::from(sample) + 1) >> 1) as u8;
                }
            }
        }
    }
}

/// Width and height of the parts of a macroblock.
const PARTS: [(usize, usize); 7] = [(16, 16), (8, 16), (16, 8), (8, 8), (4, 8), (8, 4), (4, 4)];

fn middle(a: i16, b: i16, c: i16) -> i16 {
    a.max(b).min(a.min(b).max(c))
}

/// Everything about the picture that is being decoded.
struct Reading<'a> {
    header: &'a Header,
    kind: Kind,
    /// The size in macroblocks.
    width: usize,
    height: usize,
    picture: Picture<u8>,
    /// The pictures before and after.
    sources: [Option<&'a Reference>; 2],
    /// How much of the way between the two to go.
    direct: [(i32, i32); 2],
    /// For each direction.
    vectors: [Vec<Vector>; 2],
    parts: Vec<Option<u8>>,
    /// The modes of the last row and of the last column of each macroblock.
    modes: Vec<[[i8; 4]; 2]>,
    /// The first macroblock in this slice.
    first: usize,
    /// The coefficients of the macroblock.
    blocks: [[i16; 16]; 24],
}

const MEAN: i8 = 2;

impl Reading<'_> {
    /// Whether a macroblock is in this slice and was decoded already.
    fn is_known(&self, index: usize) -> bool {
        index >= self.first
    }

    fn predict(
        &mut self,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        vector: [i32; 2],
        fraction: Mix,
        direction: usize,
        averages: bool,
    ) {
        let Some(source) = self.sources[direction] else {
            return;
        };
        let place = |at: usize, vector: i32, size: usize, whole: usize| {
            (at as i32 + vector).clamp(-16, (16 * whole - size) as i32 + 15)
        };
        let source_x = place(x, vector[0], width, self.width);
        let source_y = place(y, vector[1], height, self.height);
        for (index, plane) in self.picture.planes.iter_mut().enumerate() {
            let view = source.picture.planes[index].view(Lines::All);
            let shift = index.min(1);
            let (x, y, width, height) = (x >> shift, y >> shift, width >> shift, height >> shift);
            let (source_x, source_y) = match index {
                0 => (source_x, source_y),
                // Halves go towards the same place.
                _ => (
                    (source_x + i32::from(source_x < 2 * x as i32)) >> 1,
                    (source_y + i32::from(source_y < 2 * y as i32)) >> 1,
                ),
            };
            let mut room = [0; 17 * 17];
            let block = view.block(source_x, source_y, width + 1, height + 1, &mut room);
            let stride = plane.width;
            let target = &mut plane.samples[y * stride + x..];
            match width {
                16 => mix::<16>(target, stride, height, block, fraction, averages),
                8 => mix::<8>(target, stride, height, block, fraction, averages),
                4 => mix::<4>(target, stride, height, block, fraction, averages),
                _ => mix::<2>(target, stride, height, block, fraction, averages),
            }
        }
    }

    /// Predicts a vector from those around. `x` and `y` are in 4x4 blocks, and so is the width.
    fn near_vector(
        &self,
        (mb_x, mb_y): (usize, usize),
        (x, y): (usize, usize),
        width: usize,
        direction: usize,
    ) -> Vector {
        let index = mb_y * self.width + mb_x;
        let stride = 4 * self.width;
        let at = (4 * mb_y + y) * stride + 4 * mb_x + x;
        let vectors = &self.vectors[direction];
        let has_left = x > 0 || mb_x > 0 && self.is_known(index - 1);
        let left = if has_left { vectors[at - 1] } else { [0; 2] };
        if y == 0 && (mb_y == 0 || !self.is_known(index - self.width)) {
            return left;
        }
        let above = vectors[at - stride];
        let has_right = match x + width {
            4 => y == 0 && mb_x + 1 < self.width,
            _ => true,
        };
        let other = match has_right {
            true => vectors[at - stride + width],
            false if y > 0 && !has_left || mb_x + x == 0 => [0; 2],
            false => vectors[at - stride - 1],
        };
        [0, 1].map(|i| middle(left[i], above[i], other[i]))
    }

    /// Predicts a macroblock in one direction.
    fn predict_parts(
        &mut self,
        bits: &mut BitReader,
        (mb_x, mb_y): (usize, usize),
        split: u8,
        steps: Steps,
        direction: usize,
        averages: bool,
    ) -> Result<()> {
        let size = PARTS[usize::from(split)];
        let (width, height) = size;
        let stride = 4 * self.width;
        let outside = match steps {
            Steps::Direct(_) => 96,
            _ => 0,
        };
        for y in (0..16).step_by(height) {
            for x in (0..16).step_by(width) {
                let (block_x, block_y) = (x / 4, y / 4);
                let first = (4 * mb_y + block_y) * stride + 4 * mb_x + block_x;
                let vector = match steps {
                    Steps::Direct(ways) => {
                        let (factor, divisor) = ways[direction];
                        let other = self.sources[1].map_or([0; 2], |next| next.vectors[first]);
                        other.map(|value| (2 * i32::from(value) * factor / divisor + 1) >> 1)
                    }
                    _ => {
                        let place = (block_x, block_y);
                        let near = self.near_vector((mb_x, mb_y), place, width / 4, direction);
                        near.map(i32::from)
                    }
                };
                let place = (16 * mb_x + x, 16 * mb_y + y);
                // It cannot lead out of the picture, but the difference is added after that.
                let limit = |value: i32, at: usize, whole: usize, size: usize| {
                    let at = 6 * at as i32;
                    let most = 6 * (16 * whole - size) as i32 + outside;
                    value.clamp(-outside - at, most - at)
                };
                let vector = [
                    limit(vector[0], place.0, self.width, width),
                    limit(vector[1], place.1, self.height, height),
                ];
                let change = match steps {
                    Steps::Direct(_) => [0; 2],
                    _ => {
                        let down = signed_number(bits)?;
                        let right = signed_number(bits)?;
                        let change = [right, down];
                        if change.iter().any(|&change| i16::try_from(change).is_err()) {
                            return Err(Error::Invalid("a vector"));
                        }
                        change
                    }
                };
                let add = |round: i32, divisor: i32| {
                    [0, 1].map(|i| (vector[i] + round).div_euclid(divisor) + change[i])
                };
                let (vector, whole, mix, scale) = match steps {
                    Steps::Full => {
                        let vector = add(3, 6);
                        (vector, vector, HALVES[0], 6)
                    }
                    Steps::Halves | Steps::Direct(_) => {
                        let vector = add(1, 3);
                        let fraction = (vector[0] & 1) + 2 * (vector[1] & 1);
                        let whole = vector.map(|value| value >> 1);
                        (vector, whole, HALVES[fraction as usize], 3)
                    }
                    Steps::Thirds => {
                        let vector = add(1, 2);
                        let [right, down] = vector.map(|value| value.rem_euclid(3));
                        let whole = vector.map(|value| value.div_euclid(3));
                        (vector, whole, THIRDS[(right + 3 * down) as usize], 2)
                    }
                };
                self.predict(place, size, whole, mix, direction, averages);
                let vector = vector.map(|value| (scale * value) as i16);
                let rows = self.vectors[direction][first..].chunks_mut(stride);
                rows.take(height / 4)
                    .for_each(|row| row[..width / 4].fill(vector));
            }
        }
        Ok(())
    }

    /// Reads how a macroblock is predicted, and does it.
    fn predict_macroblock(
        &mut self,
        bits: &mut BitReader,
        place: (usize, usize),
        code: u32,
    ) -> Result<()> {
        let (x, y) = place;
        if code == 0 {
            // A P picture starts as a copy of the one before.
            if self.kind == Kind::B {
                let next = self.sources[1].and_then(|next| next.parts[y * self.width + x]);
                match next {
                    None => {
                        let place = (16 * x, 16 * y);
                        self.predict(place, (16, 16), [0; 2], HALVES[0], 1, true);
                    }
                    Some(split) => {
                        let steps = Steps::Direct(self.direct);
                        self.predict_parts(bits, place, split, steps, 0, false)?;
                        self.predict_parts(bits, place, split, steps, 1, true)?;
                    }
                }
            }
            return Ok(());
        }
        let (halves, thirds) = (self.header.has_halves, self.header.has_thirds);
        let steps = if thirds && halves != bits.flag() {
            Steps::Thirds
        } else if halves && thirds != bits.flag() {
            Steps::Halves
        } else {
            Steps::Full
        };
        if self.kind == Kind::P {
            return self.predict_parts(bits, place, code as u8 - 1, steps, 0, false);
        }
        if code != 2 {
            self.predict_parts(bits, place, 0, steps, 0, false)?;
        }
        if code != 1 {
            self.predict_parts(bits, place, 0, steps, 1, code == 3)?;
        }
        Ok(())
    }

    /// Reads the mode of each 4x4 block, row by row.
    fn read_modes(
        &self,
        bits: &mut BitReader,
        (mb_x, mb_y): (usize, usize),
    ) -> Result<([[i8; 4]; 4], Around)> {
        let index = mb_y * self.width + mb_x;
        let around = Around {
            above: mb_y > 0 && self.is_known(index - self.width),
            left: mb_x > 0 && self.is_known(index - 1),
        };
        // With those around at the start.
        let mut modes = [[-1; 5]; 5];
        if around.above {
            modes[0][1..].copy_from_slice(&self.modes[index - self.width][0]);
        }
        if around.left {
            for (row, mode) in modes[1..].iter_mut().zip(self.modes[index - 1][1]) {
                row[0] = mode;
            }
        }
        for pair in 0..8 {
            let (x, y) = (pair / 2 % 2 * 2, pair / 4 * 2 + pair % 2);
            let places = *MODE_PAIRS
                .get(number(bits)? as usize)
                .ok_or(Error::Invalid("the mode of a block"))?;
            for (x, place) in (x..).zip(places) {
                let (above, left) = (modes[y][x + 1], modes[y + 1][x]);
                let choices = MODES[(above + 1) as usize][(left + 1) as usize];
                let mode = choices[usize::from(place)];
                if mode < 0 {
                    return Err(Error::Invalid("the mode of a block"));
                }
                modes[y + 1][x + 1] = mode;
            }
        }
        let inner = std::array::from_fn(|y| std::array::from_fn(|x| modes[y + 1][x + 1]));
        Ok((inner, around))
    }

    /// Decodes a macroblock.
    fn macroblock(&mut self, slice: &mut Slice, x: usize, y: usize) -> Result<()> {
        let bits = &mut slice.bits;
        let index = y * self.width + x;
        let code = number(bits)?;
        let code = match self.kind {
            Kind::I => code.saturating_add(8),
            Kind::B if code > 3 => code.saturating_add(4),
            _ => code,
        };
        let in_picture = Around {
            above: y > 0,
            left: x > 0,
        };
        let nothing = Around {
            above: false,
            left: false,
        };
        // The modes of 4x4 blocks, and the samples that can be used for those at the edge.
        let mut small = None;
        let mut chroma = None;
        self.modes[index] = [[MEAN; 4]; 2];
        match code {
            0..8 => {
                self.predict_macroblock(bits, (x, y), code)?;
                if self.kind == Kind::P && code > 0 {
                    self.parts[index] = Some(code as u8 - 1);
                }
            }
            8 => {
                let (modes, around) = self.read_modes(bits, (x, y))?;
                self.modes[index] = [modes[3], modes.map(|row| row[3])];
                small = Some((modes, around, true));
                chroma = Some(in_picture);
            }
            33 => {
                small = Some(([[MEAN; 4]; 4], nothing, false));
                chroma = Some(nothing);
            }
            9..33 => {
                let stride = 16 * self.width;
                let mut place = Place {
                    samples: &mut self.picture.planes[0].samples,
                    stride,
                    first: 16 * (y * stride + x),
                };
                intra::predict_16(&mut place, (code - 9) % 4, in_picture)?;
                chroma = Some(in_picture);
            }
            _ => return Err(Error::Invalid("the kind of a macroblock")),
        }
        if code == 0 && self.kind == Kind::P {
            return Ok(());
        }
        let is_large = matches!(code, 9..33);
        let parts = if is_large {
            let parts = (code - 9) / 4;
            (parts % 3 * 16 + parts / 3 * 15) as u8
        } else {
            let table = match code {
                0..8 => &INTER_PARTS,
                _ => &INTRA_PARTS,
            };
            let code = number(bits)? as usize;
            *table.get(code).ok_or(Error::Invalid("coefficients"))?
        };
        if is_large || self.kind != Kind::I && slice.is_adaptive && parts > 0 {
            let quantizer = slice.quantizer as i32 + signed_number(bits)?;
            slice.quantizer = match usize::try_from(quantizer) {
                Ok(quantizer @ 0..32) => quantizer,
                _ => return Err(Error::Invalid("the quantizer")),
            };
        }
        let quantizer = slice.quantizer;
        // One bit for each block.
        let mut used = 0u32;
        let mut means = None;
        if is_large {
            let mut block = [0; 16];
            read_block(bits, &mut block, 0, false)?;
            means = Some(transform_means(&block, quantizer));
        }
        let in_halves = small.is_some() && quantizer < 24;
        for block in 0..16 {
            // With 4x4 modes and vectors, the blocks of each 8x8 block come one after another.
            let (block_x, block_y) = match is_large {
                true => (block % 4, block / 4),
                false => (block / 4 % 2 * 2 + block % 2, block / 8 * 2 + block / 2 % 2),
            };
            let part = block_y / 2 * 2 + block_x / 2;
            if parts >> part & 1 == 1 {
                let index = 4 * block_y + block_x;
                used |= 1 << index;
                read_block(bits, &mut self.blocks[index], is_large.into(), in_halves)?;
            }
        }
        let mut chroma_means = [[0; 4]; 2];
        if parts & 0x30 != 0 {
            for means in &mut chroma_means {
                *means = read_chroma_means(bits)?;
            }
        }
        if parts & 0x20 != 0 {
            for index in 16..24 {
                used |= 1 << index;
                read_block(bits, &mut self.blocks[index], 1, false)?;
            }
        }
        bits.check()?;

        let stride = 16 * self.width;
        let first = 16 * (y * stride + x);
        let samples = &mut self.picture.planes[0].samples;
        for block in 0..16 {
            let (block_x, block_y) = (block / 4 % 2 * 2 + block % 2, block / 8 * 2 + block / 2 % 2);
            let index = 4 * block_y + block_x;
            let first = first + 4 * (block_y * stride + block_x);
            if let Some((modes, around, is_inside)) = &small {
                let around = Around {
                    above: around.above || *is_inside && block_y > 0,
                    left: around.left || *is_inside && block_x > 0,
                };
                let mut place = Place {
                    samples: &mut *samples,
                    stride,
                    first,
                };
                intra::predict_4(&mut place, modes[block_y][block_x], around);
            }
            let mean = means.map(|means| means[index]);
            let is_used = used >> index & 1 == 1;
            if is_used || mean.is_some_and(|mean| mean != 0) {
                let block = is_used.then_some(&mut self.blocks[index]);
                add_block(&mut samples[first..], stride, block, quantizer, mean);
            }
        }
        let stride = stride / 2;
        for plane in 0..2 {
            let first = 8 * (y * stride + x);
            let samples = &mut self.picture.planes[1 + plane].samples;
            if let Some(around) = chroma {
                let mut place = Place {
                    samples: &mut *samples,
                    stride,
                    first,
                };
                intra::predict_chroma(&mut place, around);
            }
            let quantizer = usize::from(CHROMA_QUANTIZERS[quantizer]);
            for block in 0..4 {
                let index = 16 + 4 * plane + block;
                let mean = chroma_means[plane][block];
                let is_used = used >> index & 1 == 1;
                if is_used || mean != 0 {
                    let first = first + 4 * (block / 2 * stride + block % 2);
                    let mean = QUANTIZERS[quantizer].wrapping_mul(mean) / 2;
                    let mean = mean.wrapping_mul(13 * 13);
                    let block = is_used.then_some(&mut self.blocks[index]);
                    add_block(&mut samples[first..], stride, block, quantizer, Some(mean));
                }
            }
        }
        Ok(())
    }
}

/// Reads the coefficients of a 4x4 block.
fn read_block(
    bits: &mut BitReader,
    block: &mut [i16; 16],
    first: usize,
    in_halves: bool,
) -> Result<()> {
    let (scan, limits): (_, &[usize]) = match in_halves {
        true => (&TWO_HALVES, &[8, 16]),
        false => (&ZIGZAG, &[16]),
    };
    let table = &COEFFICIENTS[usize::from(in_halves)];
    let mut place = first;
    for &limit in limits {
        loop {
            let value = number(bits)?;
            if value == 0 {
                break;
            }
            let code = (value + 1) >> 1;
            let (zeros, size) = match (code, in_halves) {
                (0..16, _) => {
                    let (zeros, size) = table[code as usize];
                    (u32::from(zeros), u32::from(size))
                }
                (_, true) => {
                    let (zeros, size) = (code & 7, code >> 3);
                    match zeros {
                        0 => (zeros, size + 8),
                        1 => (zeros, size + 2),
                        2..5 => (zeros, size),
                        _ => (zeros, size - 1),
                    }
                }
                (_, false) => {
                    let (zeros, size) = (code & 15, code >> 4);
                    match zeros {
                        0 => (zeros, size + 4),
                        1 | 2 => (zeros, size + 2),
                        3..10 => (zeros, size + 1),
                        _ => (zeros, size),
                    }
                }
            };
            place += zeros as usize;
            if place >= limit {
                return Err(Error::Invalid("too many coefficients"));
            }
            let size = size as i16;
            block[usize::from(scan[place])] = if value & 1 == 1 { size } else { -size };
            place += 1;
        }
        place = limit;
    }
    Ok(())
}

/// Reads the means of the four 4x4 blocks of Cb or Cr.
fn read_chroma_means(bits: &mut BitReader) -> Result<[i32; 4]> {
    let mut values = [0; 4];
    let mut place = 0;
    loop {
        let value = number(bits)?;
        if value == 0 {
            break;
        }
        let code = (value as usize + 1) >> 1;
        let (zeros, size) = match code {
            0..3 => (0, code),
            3 => (1, 1),
            _ => (code & 3, ((code + 9) >> 2) - (code & 3)),
        };
        place += zeros;
        let target = values.get_mut(place);
        let target = target.ok_or(Error::Invalid("too many coefficients"))?;
        *target = if value & 1 == 1 {
            size as i32
        } else {
            -(size as i32)
        };
        place += 1;
    }
    let [a, b, c, d] = values;
    Ok([a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d])
}

/// One direction of the transform.
pub(crate) fn transform([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    let (even, odd) = (13 * (a + c), 17 * b + 7 * d);
    let (other_even, other_odd) = (13 * (a - c), 7 * b - 17 * d);
    [
        even + odd,
        other_even + other_odd,
        other_even - other_odd,
        even - odd,
    ]
}

/// The means of the 4x4 blocks in a macroblock have a transform too.
fn transform_means(block: &[i16; 16], quantizer: usize) -> [i32; 16] {
    let rows: [[i32; 4]; 4] =
        std::array::from_fn(|y| transform(std::array::from_fn(|x| block[4 * y + x].into())));
    let columns: [[i32; 4]; 4] =
        std::array::from_fn(|x| transform(std::array::from_fn(|y| rows[y][x])));
    std::array::from_fn(|i| {
        let value = columns[i % 4][i / 4].wrapping_mul(QUANTIZERS[quantizer]);
        let value = value.wrapping_add(0x80000) >> 20;
        i32::from(value as i16).wrapping_mul(13 * 13 * 1538)
    })
}

/// Adds the coefficients to 4x4 samples and clears them. If there is a mean, it takes the
/// place of the first one.
fn add_block(
    samples: &mut [u8],
    stride: usize,
    block: Option<&mut [i16; 16]>,
    quantizer: usize,
    mean: Option<i32>,
) {
    let round = mean.unwrap_or(0).wrapping_add(0x80000);
    let mut changes = [[round >> 20; 4]; 4];
    if let Some(block) = block {
        if mean.is_some() {
            block[0] = 0;
        }
        let rows: [[i32; 4]; 4] = std::array::from_fn(|y| {
            transform(std::array::from_fn(|x| block[4 * y + x].into()))
                .map(|value| i32::from(value as i16))
        });
        let columns: [[i32; 4]; 4] =
            std::array::from_fn(|x| transform(std::array::from_fn(|y| rows[y][x])));
        changes = std::array::from_fn(|y| {
            std::array::from_fn(|x| {
                let value = columns[x][y].wrapping_mul(QUANTIZERS[quantizer]);
                value.wrapping_add(round) >> 20
            })
        });
        *block = [0; 16];
    }
    for (row, changes) in samples.chunks_mut(stride).zip(changes) {
        for (sample, change) in row.iter_mut().zip(changes) {
            *sample = (i32::from(*sample) + change).clamp(0, 255) as u8;
        }
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    header: Header,
    /// The size in the container, for streams without a header.
    size: Option<(usize, usize)>,
    /// The last two pictures that others are predicted from.
    references: [Option<Reference>; 2],
    /// The number of the last one, and how many pictures after the one before it is.
    number: u8,
    distance: u8,
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.header = Header::parse(config)?;
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.header.size.or(self.size);
        let (width, height) = size.ok_or(Error::Missing("the size of the video"))?;
        check_size(width, height)?;
        let (mb_width, mb_height) = (width.div_ceil(16), height.div_ceil(16));
        let count = mb_width * mb_height;
        let has_watermark = self.header.watermark.is_some();
        let slices = split(data, self.header.watermark)?;
        let mut slices = slices
            .iter()
            .map(|(code, data)| Slice::parse(*code, data, count, has_watermark));
        let mut slice = slices.next().ok_or(Error::UnexpectedEnd)??;
        let kind = slice.kind;

        let mut direct = [(0, 1); 2];
        let sources = match kind {
            Kind::I => [None, None],
            Kind::P => [self.references[1].as_ref(), None],
            Kind::B => {
                let distance = i32::from(slice.number.wrapping_sub(self.number_before()));
                let whole = i32::from(self.distance);
                direct = [(distance, whole), (distance - whole, whole)];
                [self.references[0].as_ref(), self.references[1].as_ref()]
            }
        };
        let is_missing = match kind {
            Kind::I => false,
            Kind::P => sources[0].is_none(),
            Kind::B => sources.iter().any(Option::is_none),
        };
        let fits = |source: &&Reference| {
            let plane = &source.picture.planes[0];
            (plane.width, plane.height) == (16 * mb_width, 16 * mb_height)
        };
        if is_missing || !sources.iter().flatten().all(fits) {
            return Err(Error::Missing("the picture before"));
        }
        if kind == Kind::B && !(1..direct[0].1).contains(&direct[0].0) {
            return Err(Error::Invalid("the number of a B picture"));
        }
        let picture = match sources[0] {
            Some(source) => Picture::clone(&source.picture),
            None => Picture::new(16 * mb_width, 16 * mb_height, ChromaFormat::Yuv420, 3, 128)?,
        };
        let mut is_damaged = sources.iter().flatten().any(|source| source.is_damaged);
        let mut reading = Reading {
            header: &self.header,
            kind,
            width: mb_width,
            height: mb_height,
            picture,
            sources,
            direct,
            vectors: [(); 2].map(|_| vec![[0; 2]; 16 * count]),
            parts: vec![None; count],
            modes: vec![[[MEAN; 4]; 2]; count],
            first: 0,
            blocks: [[0; 16]; 24],
        };
        let mut done = 0;
        let result = (0..count).try_for_each(|index| {
            let left = slice.bits.left() as u32;
            if left < 8 && (left == 0 || slice.bits.peek(left) == 0) {
                slice = slices.next().ok_or(Error::UnexpectedEnd)??;
                reading.first = index;
            }
            reading.macroblock(&mut slice, index % mb_width, index / mb_width)?;
            done += 1;
            Ok(())
        });
        is_damaged |= result.is_err();

        let picture = Arc::new(reading.picture);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.color = Color {
            full_range: Some(true),
            ..Color::default()
        };
        info.is_key = kind == Kind::I;
        info.is_damaged = is_damaged;
        info.missing_macroblocks = count - done;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        let [vectors, _] = reading.vectors;
        let parts = reading.parts;
        let number = slice.number;
        if kind != Kind::B {
            self.references.swap(0, 1);
            self.references[1] = Some(Reference {
                picture,
                parts,
                vectors,
                is_damaged,
            });
            self.distance = number.wrapping_sub(self.number);
            self.number = number;
        }
        match kind == Kind::B || self.header.low_delay {
            true => output.show(frame),
            false => output.show_later(frame),
        }
        result
    }

    fn finish(&mut self, output: &mut Output) {
        output.finish();
    }

    fn reset(&mut self) {
        self.references = [None, None];
    }
}

impl Decoder {
    /// The number of the picture before the last one.
    fn number_before(&self) -> u8 {
        self.number.wrapping_sub(self.distance)
    }
}
