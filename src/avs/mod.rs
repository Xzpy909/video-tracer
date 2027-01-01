//! AVS1 (GB/T 20090.2), the first video format of the Chinese Audio Video Standard.

mod filter;
mod intra;
mod motion;
#[cfg(test)]
mod random;
pub(crate) mod residue;
mod tables;

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples, reduce};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::startcode::sections;
use intra::{Edge, Mode};
use motion::{Around, Guess, Prediction, Vector};
use residue::{Content, read_number, read_signed};
use tables::{CHROMA_QUANTIZERS, PATTERNS};

// Start codes. Slices have the number of their first row of macroblocks.
const LAST_SLICE: u8 = 0xaf;
const SEQUENCE: u8 = 0xb0;
const INTRA_PICTURE: u8 = 0xb3;
const EXTENSION: u8 = 0xb5;
const INTER_PICTURE: u8 = 0xb6;

/// What applies to the whole video.
#[derive(Debug, Clone, PartialEq)]
struct Sequence {
    width: usize,
    height: usize,
    is_progressive: bool,
    /// Whether all pictures are shown in the order of the stream.
    low_delay: bool,
    aspect_code: u32,
    /// The part that should be shown, which only matters for the shape of the pixels.
    display_size: Option<(u32, u32)>,
    color: Color,
}

impl Sequence {
    fn parse(bits: &mut BitReader) -> Result<Sequence> {
        if bits.take(8) != 0x20 {
            return Err(Error::Unsupported("other profiles than Jizhun"));
        }
        bits.skip(8); // Level.
        let is_progressive = bits.flag();
        let (width, height) = (bits.take(14) as usize, bits.take(14) as usize);
        // Old streams have 0 for 4:2:0.
        if bits.take(2) > 1 {
            return Err(Error::Unsupported("AVS1 with other than 4:2:0"));
        }
        bits.skip(3); // Always 8 bits for a sample.
        let aspect_code = bits.take(4);
        // Frame rate and bit rate, with a marker between its parts.
        bits.skip(4 + 18 + 1 + 12);
        let low_delay = bits.flag();
        bits.check()?;
        check_size(width, height)?;
        Ok(Sequence {
            width,
            height,
            is_progressive,
            low_delay,
            aspect_code,
            display_size: None,
            color: Color::default(),
        })
    }

    /// Reads what follows the sequence header.
    fn extend(&mut self, bits: &mut BitReader) {
        if let Some((color, size)) = read_display(bits) {
            self.color = color;
            self.display_size = size;
        }
    }

    fn pixel_aspect(&self) -> Option<(u32, u32)> {
        let whole = (self.width as u32, self.height as u32);
        pixel_aspect(self.aspect_code, self.display_size.unwrap_or(whole))
    }
}

/// Reads the extension that tells how to show the video: the meaning of its colors, and the
/// size of the part that should be shown.
pub(crate) fn read_display(bits: &mut BitReader) -> Option<(Color, Option<(u32, u32)>)> {
    if bits.take(4) != 2 {
        return None;
    }
    bits.skip(3); // What kind of television it was made for.
    let mut color = Color {
        full_range: Some(bits.flag()),
        ..Color::default()
    };
    if bits.flag() {
        color.primaries = bits.take(8) as u8;
        color.transfer = bits.take(8) as u8;
        color.matrix = bits.take(8) as u8;
    }
    let width = bits.take(14);
    bits.skip(1);
    let height = bits.take(14);
    bits.check().ok()?;
    let size = Some((width, height)).filter(|&(w, h)| w > 0 && h > 0);
    Some((color, size))
}

/// The shape of a pixel, from the code for the shape of the part that is shown.
pub(crate) fn pixel_aspect(code: u32, (width, height): (u32, u32)) -> Option<(u32, u32)> {
    let (x, y) = match code {
        1 => return Some((1, 1)),
        2 => (4, 3),
        3 => (16, 9),
        4 => (221, 100),
        _ => return None,
    };
    Some(reduce(x * height, y * width))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    I,
    P,
    B,
}

/// What applies to one picture.
#[derive(Debug, Clone)]
struct Header {
    kind: Kind,
    /// When it is shown, in halves of a frame.
    time: i32,
    is_progressive: bool,
    top_first: bool,
    repeats_field: bool,
    /// Whether the quantizer stays the same everywhere.
    has_fixed_quantizer: bool,
    quantizer: u8,
    /// Whether P pictures are only predicted from the last picture.
    has_one_reference: bool,
    /// Whether numbers tell how many macroblocks are skipped.
    has_skip_counts: bool,
    /// What is added to quantizers for the filter, if there is one.
    filter: Option<[i32; 2]>,
}

impl Header {
    /// `is_old` is set for streams from before the standard was final.
    fn parse(
        bits: &mut BitReader,
        code: u8,
        sequence: &Sequence,
        is_old: &mut bool,
    ) -> Result<Header> {
        bits.skip(16); // How full the buffer is.
        let kind = if code == INTER_PICTURE {
            match bits.take(2) {
                1 => Kind::P,
                2 => Kind::B,
                _ => return Err(Error::Invalid("the kind of a picture")),
            }
        } else {
            if bits.flag() {
                bits.skip(24); // The time of day.
            }
            // Old streams lack a marker here. They are all progressive, and show no field twice.
            // So this bit and the next two are known.
            let next = bits.peek(11);
            *is_old &= !sequence.low_delay && next & 7 == 4;
            if !*is_old {
                bits.skip(1);
            }
            Kind::I
        };
        let time = 2 * bits.take(8) as i32;
        if sequence.low_delay {
            read_number(bits)?; // How often the buffer is checked.
        }
        let is_progressive = bits.flag();
        if !is_progressive && !bits.flag() {
            return Err(Error::Unsupported("AVS1 with separate fields"));
        }
        let (top_first, repeats_field) = (bits.flag(), bits.flag());
        let has_fixed_quantizer = bits.flag();
        let quantizer = bits.take(6) as u8;
        let has_one_reference = kind == Kind::P && bits.flag();
        bits.skip(4);
        let has_skip_counts = kind != Kind::I && bits.flag();
        let filter = match bits.flag() {
            true => None,
            false if bits.flag() => Some([read_signed(bits)?, read_signed(bits)?]),
            false => Some([0; 2]),
        };
        if filter.iter().flatten().any(|offset| offset.abs() > 64) {
            return Err(Error::Invalid("the strength of the filter"));
        }
        bits.check()?;
        Ok(Header {
            kind,
            time,
            is_progressive,
            top_first,
            repeats_field,
            has_fixed_quantizer,
            quantizer,
            has_one_reference,
            has_skip_counts,
            filter,
        })
    }
}

/// How far away the references are in time, to make vectors longer or shorter.
#[derive(Debug, Clone, Copy, Default)]
pub struct Distances {
    distances: [i32; 2],
    /// 512 divided by them.
    inverses: [i32; 2],
    /// The same for the reference picture of a B picture, with 16384.
    direct: [u32; 2],
    /// For blocks that are predicted from both sides with one vector.
    symmetric: i32,
}

impl Distances {
    fn new(header: &Header, references: &[Option<Reference>; 2]) -> Result<Distances> {
        let times = references
            .each_ref()
            .map(|r| r.as_ref().map_or(0, |r| r.time));
        let is_b = header.kind == Kind::B;
        let next = if is_b { -1 } else { 1 } * (header.time - times[0]);
        let distances = [next & 511, (header.time - times[1]) & 511];
        let inverses = distances.map(|distance| if distance > 0 { 512 / distance } else { 0 });
        let symmetric = distances[0] * inverses[1];
        if is_b && symmetric > 32768 {
            return Err(Error::Invalid("the time of a B picture"));
        }
        let direct = match &references[0] {
            Some(reference) if is_b => reference.inverses,
            _ => distances.map(|d| if d > 0 { 16384 / d as u32 } else { 0 }),
        };
        Ok(Distances {
            distances,
            inverses,
            direct,
            symmetric,
        })
    }

    /// Changes a vector as if it pointed to another picture.
    fn scale(&self, vector: Vector, source: i8) -> (i32, i32) {
        let factor = self.distances[source as usize] * self.inverses[vector.source.max(0) as usize];
        let scaled = |value: i16| {
            let product = i64::from(value) * i64::from(factor);
            ((product + 256 - i64::from(value < 0)) >> 9) as i32
        };
        (scaled(vector.x), scaled(vector.y))
    }

    /// Makes two vectors from the one that the next picture has at the same place.
    fn split(&self, vector: Vector) -> [Vector; 2] {
        let factor = self.direct[usize::from(vector.source == 1)];
        let scaled = |value: i16, distance: i32| {
            let product = factor
                .wrapping_mul(value.unsigned_abs().into())
                .wrapping_mul(distance as u32);
            let result = (product.wrapping_add(factor).wrapping_sub(1) >> 14) as i32;
            if value < 0 { -result } else { result }
        };
        let [next, before] = self.distances;
        let both = |distance: i32, sign: i32, source: i8| Vector {
            x: (sign * scaled(vector.x, distance)) as i16,
            y: (sign * scaled(vector.y, distance)) as i16,
            source,
        };
        [both(before, 1, 1), both(next, -1, 0)]
    }

    /// The vector to the other side.
    fn mirror(&self, vector: Vector) -> Vector {
        let mirrored = |value: i16| (-((i32::from(value) * self.symmetric + 256) >> 9)) as i16;
        Vector {
            x: mirrored(vector.x),
            y: mirrored(vector.y),
            source: 0,
        }
    }
}

/// What is known of a macroblock for the ones after it, and for the filter.
#[derive(Debug, Clone, Copy)]
struct Macroblock {
    /// For both directions, by block.
    vectors: [[Vector; 4]; 2],
    /// How the blocks are predicted from their neighbours, or -1.
    modes: [i8; 4],
    quantizer: u8,
    /// Whether the left and right half have different vectors, and the upper and lower one.
    is_split: [bool; 2],
    /// Whether the slice has a macroblock above it.
    has_top: bool,
}

impl Macroblock {
    fn is_intra(&self) -> bool {
        self.vectors[0][0].source == motion::INTRA
    }
}

/// A picture that others are predicted from.
#[derive(Debug, Clone)]
struct Reference {
    picture: Arc<Picture<u8>>,
    macroblocks: Arc<Vec<Macroblock>>,
    time: i32,
    /// 16384 divided by the distances of its own references.
    inverses: [u32; 2],
    is_damaged: bool,
}

/// How a macroblock of a B picture is divided, and where its parts are predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Direct,
    /// From an earlier picture.
    Forward,
    /// From a later one.
    Backward,
    /// From both, with one vector.
    Symmetric,
}

use Direction::{Backward, Direct, Forward, Symmetric};

/// Both parts of a macroblock of a B picture, for every second kind from the fourth on.
const PARTS: [[Direction; 2]; 9] = [
    [Forward, Forward],
    [Backward, Backward],
    [Forward, Backward],
    [Backward, Forward],
    [Forward, Symmetric],
    [Backward, Symmetric],
    [Symmetric, Forward],
    [Symmetric, Backward],
    [Symmetric, Symmetric],
];

/// The parts of a macroblock: one or more blocks with the same vector, by the first one, and
/// how their vectors are guessed.
type Shape = &'static [(usize, Guess)];

const ONE: Shape = &[(0, Guess::Middle)];
const ROWS: Shape = &[(0, Guess::Top), (2, Guess::Left)];
const COLUMNS: Shape = &[(0, Guess::Left), (1, Guess::Corner)];
const FOUR: Shape = &[
    (0, Guess::Middle),
    (1, Guess::Middle),
    (2, Guess::Middle),
    (3, Guess::Middle),
];

/// Whether a shape divides a macroblock into columns, and into rows.
fn is_split(shape: Shape) -> [bool; 2] {
    [
        shape.len() > 1 && shape[1].0 == 1,
        shape.len() > 1 && shape[shape.len() - 1].0 >= 2,
    ]
}

/// Decodes one picture.
struct PictureDecoder<'a> {
    header: &'a Header,
    distances: Distances,
    references: &'a [Option<Reference>; 2],
    is_old: bool,
    picture: Picture<u8>,
    macroblocks: Vec<Macroblock>,
    /// The size in macroblocks.
    columns: usize,
    rows: usize,
}

/// The state within a slice.
struct Slice<'a> {
    bits: BitReader<'a>,
    first_row: usize,
    quantizer: u8,
    has_fixed_quantizer: bool,
}

impl PictureDecoder<'_> {
    /// Decodes the rows of a slice. Returns how many macroblocks there are before an error.
    fn slice(&mut self, slice: &mut Slice, rows: Range<usize>) -> (usize, Result<()>) {
        let first = rows.start * self.columns;
        let mut skipped = None;
        for index in first..rows.end * self.columns {
            let result = self.macroblock(slice, index, &mut skipped);
            if let Err(error) = result.and_then(|()| slice.bits.check()) {
                return (index - first, Err(error));
            }
        }
        ((rows.end * self.columns).saturating_sub(first), Ok(()))
    }

    fn macroblock(
        &mut self,
        slice: &mut Slice,
        index: usize,
        skipped: &mut Option<u32>,
    ) -> Result<()> {
        if self.header.kind == Kind::I {
            return self.intra(slice, index, None);
        }
        let mut number = 0;
        if self.header.has_skip_counts {
            let count = match *skipped {
                Some(count) => count,
                None => read_number(&mut slice.bits)?,
            };
            *skipped = count.checked_sub(1);
            number = u32::from(count == 0);
        }
        if number > 0 || !self.header.has_skip_counts {
            number += read_number(&mut slice.bits)?;
        }
        let last = if self.header.kind == Kind::P { 4 } else { 23 };
        match number.checked_sub(last + 1) {
            Some(pattern) => self.intra(slice, index, Some(pattern)),
            None => self.inter(slice, index, number),
        }
    }

    /// Whether there are macroblocks to the left, above, and above to the right.
    fn neighbours(&self, slice: &Slice, index: usize) -> [bool; 3] {
        let column = index % self.columns;
        let has_top = index / self.columns > slice.first_row;
        [column > 0, has_top, has_top && column + 1 < self.columns]
    }

    /// Reads which blocks have coefficients, and the quantizer. `pattern` is the code if it is
    /// known already.
    fn pattern(slice: &mut Slice, pattern: u32, is_intra: bool) -> Result<u8> {
        let Some(&(intra, inter)) = PATTERNS.get(pattern as usize) else {
            return Err(Error::Invalid("the pattern of a macroblock"));
        };
        let pattern = if is_intra { intra } else { inter };
        if pattern > 0 && !slice.has_fixed_quantizer {
            let change = read_signed(&mut slice.bits)?;
            slice.quantizer = ((i32::from(slice.quantizer) + change) & 63) as u8;
        }
        Ok(pattern)
    }

    fn intra(&mut self, slice: &mut Slice, index: usize, pattern: Option<u32>) -> Result<()> {
        let [has_left, has_top, has_corner] = self.neighbours(slice, index);
        let left = has_left.then(|| self.macroblocks[index - 1].modes);
        let top = has_top.then(|| self.macroblocks[index - self.columns].modes);
        let mut modes = [0; 4];
        for block in 0..4 {
            let left = match block % 2 {
                0 => left.map_or(-1, |modes| modes[block + 1]),
                _ => modes[block - 1],
            };
            let top = match block / 2 {
                0 => top.map_or(-1, |modes| modes[block + 2]),
                _ => modes[block - 2],
            };
            let guess = match left.min(top) {
                -1 => 2,
                guess => guess,
            };
            modes[block] = if slice.bits.flag() {
                guess
            } else {
                let mode = slice.bits.take(2) as i8;
                mode + i8::from(mode >= guess)
            };
        }
        let chroma_mode = read_number(&mut slice.bits)?;
        let pattern = match pattern {
            Some(pattern) => pattern,
            None => read_number(&mut slice.bits)?,
        };
        let pattern = Self::pattern(slice, pattern, true)?;
        let (x, y) = (16 * (index % self.columns), 16 * (index / self.columns));
        for (block, &mode) in modes.iter().enumerate() {
            let has = [has_left || block % 2 == 1, has_top || block >= 2];
            let mode = Mode::for_luma(mode, has[0], has[1])?;
            // How many samples there are above, from the block on.
            let above = match block {
                0 | 2 => 16,
                1 if has_corner => 16,
                _ => 8,
            };
            let beside = if block == 0 { 16 } else { 8 };
            let place = (x + 8 * (block % 2), y + 8 * (block / 2));
            self.predict(0, place, mode, has, [above, beside]);
            if pattern >> block & 1 != 0 {
                self.block(slice, 0, place, Content::Intra)?;
            }
        }
        let mode = Mode::for_chroma(chroma_mode, has_left, has_top)?;
        for plane in 1..3 {
            let above = if has_corner { 9 } else { 8 };
            self.predict(plane, (x / 2, y / 2), mode, [has_left, has_top], [above, 8]);
        }
        self.chroma(slice, (x / 2, y / 2), pattern)?;
        self.macroblocks[index] = Macroblock {
            vectors: [[Vector::none(motion::INTRA); 4]; 2],
            modes,
            quantizer: slice.quantizer,
            is_split: [true; 2],
            has_top,
        };
        Ok(())
    }

    /// Predicts a block from its neighbours. `counts` tells how many samples there are above
    /// and to the left of it.
    fn predict(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        mode: Mode,
        [has_left, has_top]: [bool; 2],
        counts: [usize; 2],
    ) {
        let plane = &mut self.picture.planes[plane];
        let (stride, samples) = (plane.width, &mut plane.samples[..]);
        let at = y * stride + x;
        let mut edges: [Edge; 2] = [[0; 18]; 2];
        if has_top {
            edges[0][1..][..counts[0]].copy_from_slice(&samples[at - stride..][..counts[0]]);
        }
        if has_left {
            let column = samples[at - 1..].iter().step_by(stride);
            for (edge, &sample) in edges[1][1..].iter_mut().zip(column).take(counts[1]) {
                *edge = sample;
            }
        }
        for (edge, count) in edges.iter_mut().zip(counts) {
            edge[0] = edge[1];
            let last = edge[count];
            edge[count + 1..].fill(last);
        }
        if has_left && has_top {
            let corner = samples[at - stride - 1];
            edges.iter_mut().for_each(|edge| edge[0] = corner);
        }
        intra::predict(&mut samples[at..], stride, mode, &edges[0], &edges[1]);
    }

    /// Reads a block of differences, and adds them.
    fn block(
        &mut self,
        slice: &mut Slice,
        plane: usize,
        (x, y): (usize, usize),
        content: Content,
    ) -> Result<()> {
        let mut block = [0; 64];
        let quantizer = match content {
            Content::Chroma => CHROMA_QUANTIZERS[usize::from(slice.quantizer)],
            _ => slice.quantizer,
        };
        residue::read_block(&mut slice.bits, content, quantizer, &mut block)?;
        let plane = &mut self.picture.planes[plane];
        let at = y * plane.width + x;
        residue::add_block(&mut plane.samples[at..], plane.width, &block);
        Ok(())
    }

    fn chroma(&mut self, slice: &mut Slice, place: (usize, usize), pattern: u8) -> Result<()> {
        for plane in 1..3 {
            if pattern >> (3 + plane) & 1 != 0 {
                self.block(slice, plane, place, Content::Chroma)?;
            }
        }
        Ok(())
    }

    /// The vectors around a macroblock, for both directions.
    fn around(&self, slice: &Slice, index: usize) -> [Around; 2] {
        let [has_left, has_top, has_corner] = self.neighbours(slice, index);
        [0, 1].map(|direction| {
            let mut around = Around::new();
            let blocks = |index: usize| &self.macroblocks[index].vectors[direction];
            if has_left {
                let left = blocks(index - 1);
                (around.0[4], around.0[8]) = (left[1], left[3]);
            }
            if has_top {
                let top = blocks(index - self.columns);
                (around.0[1], around.0[2]) = (top[2], top[3]);
            }
            if has_corner {
                around.0[3] = blocks(index - self.columns + 1)[2];
            }
            if has_left && has_top {
                around.0[0] = blocks(index - self.columns - 1)[3];
            }
            around
        })
    }

    fn inter(&mut self, slice: &mut Slice, index: usize, number: u32) -> Result<()> {
        let mut around = self.around(slice, index);
        let is_p = self.header.kind == Kind::P;
        let shape = match is_p {
            true => self.p_vectors(slice, &mut around[0], number)?,
            false => self.b_vectors(slice, &mut around, index, number)?,
        };
        let vectors = around.map(|around| around.blocks());
        let (x, y) = (16 * (index % self.columns), 16 * (index / self.columns));
        self.compensate((x, y), &vectors, shape.len() == 1);
        if number > 0 {
            let pattern = read_number(&mut slice.bits)?;
            let pattern = Self::pattern(slice, pattern, false)?;
            for block in 0..4 {
                if pattern >> block & 1 != 0 {
                    let place = (x + 8 * (block % 2), y + 8 * (block / 2));
                    self.block(slice, 0, place, Content::Inter)?;
                }
            }
            self.chroma(slice, (x / 2, y / 2), pattern)?;
        }
        self.macroblocks[index] = Macroblock {
            vectors,
            modes: [if self.is_old { 2 } else { -1 }; 4],
            quantizer: slice.quantizer,
            is_split: is_split(shape),
            has_top: self.neighbours(slice, index)[1],
        };
        Ok(())
    }

    /// Stores the vector of a part of a macroblock in all of its blocks.
    fn fill(around: &mut Around, shape: Shape, block: usize, vector: Vector) {
        let split = is_split(shape);
        for (other, at) in motion::BLOCKS.into_iter().enumerate() {
            let is_same_column = !split[0] || other % 2 == block % 2;
            let is_same_row = !split[1] || other / 2 == block / 2;
            if is_same_column && is_same_row {
                around.0[at] = vector;
            }
        }
    }

    fn p_vectors(&self, slice: &mut Slice, around: &mut Around, number: u32) -> Result<Shape> {
        let shape = match number {
            0 => {
                Self::fill(around, ONE, 0, around.guess_skipped(&self.distances));
                return Ok(ONE);
            }
            1 => ONE,
            2 => ROWS,
            3 => COLUMNS,
            _ => FOUR,
        };
        let mut sources = [0; 4];
        if !self.header.has_one_reference {
            for source in &mut sources[..shape.len()] {
                *source = slice.bits.take(1) as i8;
            }
        }
        let is_wide = !is_split(shape)[0];
        for (&(block, guess), source) in shape.iter().zip(sources) {
            let mut vector = around.guess(block, is_wide, guess, source, &self.distances);
            motion::read_vector(&mut slice.bits, &mut vector)?;
            Self::fill(around, shape, block, vector);
        }
        Ok(shape)
    }

    fn b_vectors(
        &self,
        slice: &mut Slice,
        around: &mut [Around; 2],
        index: usize,
        number: u32,
    ) -> Result<Shape> {
        let (shape, directions) = match number {
            0 | 1 => (FOUR, [Direct; 4]),
            2 => (ONE, [Forward; 4]),
            3 => (ONE, [Backward; 4]),
            4 => (ONE, [Symmetric; 4]),
            23 => {
                let kinds = [Direct, Forward, Backward, Symmetric];
                let kinds = [(); 4].map(|()| kinds[slice.bits.take(2) as usize]);
                (FOUR, kinds)
            }
            _ => {
                let [first, second] = PARTS[(number as usize - 5) / 2];
                let shape = if number % 2 == 1 { ROWS } else { COLUMNS };
                (shape, [first, second, second, second])
            }
        };
        let is_wide = !is_split(shape)[0];
        let next = self.references[0].as_ref();
        let next = next.map(|next| &next.macroblocks[index]);
        // If the next picture has no vectors here, they come from the neighbours.
        let whole = [1, 0].map(|source| {
            let around = &around[1 - source as usize];
            around.guess(0, true, Guess::Middle, source, &self.distances)
        });
        for (&(block, guess), direction) in shape.iter().zip(directions) {
            match direction {
                Direct => {
                    let both = match next {
                        Some(next) if next.vectors[0][block].source >= 0 => {
                            self.distances.split(next.vectors[0][block])
                        }
                        _ => whole,
                    };
                    for (around, vector) in around.iter_mut().zip(both) {
                        Self::fill(around, shape, block, vector);
                    }
                }
                Forward | Symmetric => {
                    let mut vector = around[0].guess(block, is_wide, guess, 1, &self.distances);
                    motion::read_vector(&mut slice.bits, &mut vector)?;
                    Self::fill(&mut around[0], shape, block, vector);
                    if direction == Symmetric {
                        let vector = self.distances.mirror(vector);
                        Self::fill(&mut around[1], shape, block, vector);
                    }
                }
                Backward => {}
            }
        }
        // All vectors to later pictures come last.
        for (&(block, guess), direction) in shape.iter().zip(directions) {
            if direction == Backward {
                let mut vector = around[1].guess(block, is_wide, guess, 0, &self.distances);
                motion::read_vector(&mut slice.bits, &mut vector)?;
                Self::fill(&mut around[1], shape, block, vector);
            }
        }
        Ok(shape)
    }

    /// Predicts a macroblock from other pictures.
    fn compensate(&mut self, place: (usize, usize), vectors: &[[Vector; 4]; 2], is_whole: bool) {
        let mut result: Prediction = [[0; 256]; 3];
        let mut other = result;
        for block in 0..if is_whole { 1 } else { 4 } {
            let at = (8 * (block % 2), 8 * (block / 2));
            let mut is_first = true;
            for vectors in vectors {
                let vector = vectors[block];
                let source = match vector.source {
                    0 => &self.references[0],
                    // Only damaged streams lack the older one.
                    1 if self.references[1].is_some() => &self.references[1],
                    1 => &self.references[0],
                    _ => continue,
                };
                let Some(source) = source else { continue };
                let target = if is_first { &mut result } else { &mut other };
                motion::predict(target, &source.picture, place, at, is_whole, vector);
                if !is_first {
                    motion::average(&mut result, &other, at, is_whole);
                }
                is_first = false;
            }
        }
        for (index, (plane, source)) in self.picture.planes.iter_mut().zip(&result).enumerate() {
            let shift = usize::from(index > 0);
            let size = 16 >> shift;
            let first = (place.1 >> shift) * plane.width + (place.0 >> shift);
            let rows = plane.samples[first..].chunks_mut(plane.width);
            for (row, source) in rows.zip(source.chunks(16)).take(size) {
                row[..size].copy_from_slice(&source[..size]);
            }
        }
    }

    /// Fills in macroblocks that are lost.
    fn conceal(&mut self, indices: Range<usize>) {
        for index in indices {
            let (x, y) = (16 * (index % self.columns), 16 * (index / self.columns));
            let source = i8::from(self.header.kind == Kind::B);
            let vectors = [[Vector::none(source); 4], [Vector::none(motion::UNUSED); 4]];
            if self.references[0].is_some() {
                self.compensate((x, y), &vectors, true);
            }
            self.macroblocks[index] = Macroblock {
                vectors,
                quantizer: self.header.quantizer,
                ..MISSING
            };
        }
    }
}

const MISSING: Macroblock = Macroblock {
    vectors: [[Vector::none(motion::INTRA); 4]; 2],
    modes: [-1; 4],
    quantizer: 0,
    is_split: [false; 2],
    has_top: false,
};

/// Removes two bits wherever they were put in so that the data does not look like a start code:
/// they are at the end of a byte with the value 2 after two that are 0.
pub(crate) fn unescape(data: &[u8]) -> Cow<'_, [u8]> {
    let is_escape = |at: usize| at >= 2 && data[at - 2..=at] == [0, 0, 2];
    if !(2..data.len()).any(is_escape) {
        return Cow::Borrowed(data);
    }
    let mut bytes = Vec::with_capacity(data.len());
    let (mut waiting, mut count) = (0u32, 0);
    for (at, &byte) in data.iter().enumerate() {
        let (bits, value) = match is_escape(at) {
            true => (6, u32::from(byte) >> 2),
            false => (8, byte.into()),
        };
        waiting = waiting << bits | value;
        count += bits;
        if count >= 8 {
            count -= 8;
            bytes.push((waiting >> count) as u8);
        }
    }
    if count > 0 {
        bytes.push((waiting << (8 - count)) as u8);
    }
    Cow::Owned(bytes)
}

pub(crate) struct Decoder {
    sequence: Option<Sequence>,
    /// The last picture that others are predicted from, and the one before.
    references: [Option<Reference>; 2],
    /// Whether the stream looks as if it is from before the standard was final.
    is_old: bool,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            sequence: None,
            references: [None, None],
            is_old: true,
        }
    }

    fn read_sequence(&mut self, data: &[u8]) -> Result<()> {
        let sequence = Sequence::parse(&mut BitReader::new(data))?;
        let size = (sequence.width, sequence.height);
        if let Some(old) = &self.sequence
            && (old.width, old.height) != size
        {
            self.references = [None, None];
        }
        self.sequence = Some(sequence);
        Ok(())
    }

    /// Decodes a picture from its header and its slices.
    fn decode_picture(
        &mut self,
        code: u8,
        data: &[u8],
        slices: &[(u8, &[u8])],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let sequence = self.sequence.as_ref();
        let sequence = sequence.ok_or(Error::Missing("a sequence header"))?;
        let data = unescape(data);
        let mut bits = BitReader::new(&data);
        let header = Header::parse(&mut bits, code, sequence, &mut self.is_old)?;
        match (header.kind, &self.references) {
            (Kind::P, [None, _]) | (Kind::B, [None, _] | [_, None]) => {
                return Err(Error::Missing("a picture to predict from"));
            }
            _ => {}
        }
        let distances = Distances::new(&header, &self.references)?;
        let columns = sequence.width.div_ceil(16);
        let rows = sequence.height.div_ceil(16);
        let mut decoder = PictureDecoder {
            header: &header,
            distances,
            references: &self.references,
            is_old: self.is_old,
            picture: Picture::new(16 * columns, 16 * rows, ChromaFormat::Yuv420, 3, 128)?,
            macroblocks: vec![MISSING; columns * rows],
            columns,
            rows,
        };
        let (missing, result) = decoder.slices(bits, slices);
        if let Some(offsets) = header.filter {
            let is_b = header.kind == Kind::B;
            let macroblocks = &decoder.macroblocks;
            filter::filter(&mut decoder.picture, macroblocks, columns, offsets, is_b);
        }

        let mut info = FrameInfo::new(sequence.width, sequence.height, timestamp);
        info.pixel_aspect = sequence.pixel_aspect();
        info.color = sequence.color;
        info.is_key = header.kind == Kind::I;
        info.interlaced = (!header.is_progressive).then_some(match header.top_first {
            true => FieldOrder::TopFirst,
            false => FieldOrder::BottomFirst,
        });
        info.extra_fields = match (header.repeats_field, sequence.is_progressive) {
            (false, _) => 0,
            (true, false) => 1,
            // Then these two say how many whole frames to add.
            (true, true) if header.top_first => 4,
            (true, true) => 2,
        };
        info.missing_macroblocks = missing;
        let used = match header.kind {
            Kind::I => 0,
            Kind::P => 1,
            Kind::B => 2,
        };
        let mut references = self.references[..used].iter().flatten();
        info.is_damaged = missing > 0 || references.any(|reference| reference.is_damaged);

        let picture = Arc::new(decoder.picture);
        let macroblocks = decoder.macroblocks;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        if header.kind != Kind::B {
            self.references.swap(0, 1);
            self.references[0] = Some(Reference {
                picture,
                macroblocks: Arc::new(macroblocks),
                time: header.time,
                inverses: distances.direct,
                is_damaged: frame.info.is_damaged,
            });
        }
        match header.kind == Kind::B || sequence.low_delay {
            true => output.show(frame),
            false => output.show_later(frame),
        }
        result
    }
}

impl PictureDecoder<'_> {
    /// Decodes all slices. `bits` is what follows the header. Returns how many macroblocks are
    /// missing, and the first error.
    fn slices(&mut self, bits: BitReader, slices: &[(u8, &[u8])]) -> (usize, Result<()>) {
        let mut result = Ok(());
        let mut starts: Vec<(usize, Option<&[u8]>)> = Vec::new();
        for &(row, data) in slices {
            if usize::from(row) < self.rows {
                starts.push((row.into(), Some(data)));
            }
        }
        starts.sort_by_key(|start| start.0);
        starts.dedup_by_key(|start| start.0);
        // In old streams the macroblocks come right after the header.
        if starts.first().is_none_or(|start| start.0 > 0) {
            starts.insert(0, (0, None));
        }
        let mut missing = 0;
        for (number, &(row, data)) in starts.iter().enumerate() {
            let end = starts.get(number + 1).map_or(self.rows, |next| next.0);
            let data = data.map(unescape);
            let mut slice = Slice {
                bits: bits.clone(),
                first_row: row,
                quantizer: self.header.quantizer,
                has_fixed_quantizer: self.header.has_fixed_quantizer,
            };
            let (done, error) = match &data {
                Some(data) => {
                    slice.bits = BitReader::new(data);
                    match self.slice_header(&mut slice) {
                        Ok(()) => self.slice(&mut slice, row..end),
                        Err(error) => (0, Err(error)),
                    }
                }
                None => self.slice(&mut slice, row..end),
            };
            result = result.and(error);
            self.conceal(row * self.columns + done..end * self.columns);
            missing += (end - row) * self.columns - done;
        }
        (missing, result)
    }

    fn slice_header(&self, slice: &mut Slice) -> Result<()> {
        if !self.header.has_fixed_quantizer {
            slice.has_fixed_quantizer = slice.bits.flag();
            slice.quantizer = slice.bits.take(6) as u8;
        }
        if self.header.kind != Kind::I && slice.bits.flag() {
            return Err(Error::Unsupported("AVS1 with changes of brightness"));
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // Only the headers are needed, and some containers have other data here.
        self.decode(config, None, &mut Output::default())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        let mut picture = None;
        let mut slices = Vec::new();
        for section in sections(data) {
            match section.code {
                0..=LAST_SLICE => {
                    slices.push((section.code, section.data));
                    continue;
                }
                SEQUENCE | INTRA_PICTURE | INTER_PICTURE => {
                    if let Some((code, data)) = picture.take() {
                        let done = self.decode_picture(code, data, &slices, timestamp, output);
                        result = result.and(done);
                    }
                    slices.clear();
                }
                _ => {}
            }
            match section.code {
                SEQUENCE => result = result.and(self.read_sequence(section.data)),
                EXTENSION if picture.is_none() => {
                    if let Some(sequence) = &mut self.sequence {
                        sequence.extend(&mut BitReader::new(section.data));
                    }
                }
                INTRA_PICTURE | INTER_PICTURE => picture = Some((section.code, section.data)),
                _ => {}
            }
        }
        match picture {
            Some((code, data)) => {
                result.and(self.decode_picture(code, data, &slices, timestamp, output))
            }
            None => result,
        }
    }

    fn finish(&mut self, output: &mut Output) {
        output.finish();
    }

    fn reset(&mut self) {
        self.references = [None, None];
    }
}

/// Where the packets of a raw stream start.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let is_picture = |code| matches!(code, INTRA_PICTURE | INTER_PICTURE);
    crate::codec::starts_before_pictures(stream, |code| code == SEQUENCE, is_picture)
}
