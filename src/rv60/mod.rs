//! RealVideo 6, also known as RealMedia HD.
//!
//! It is close to H.265: blocks of 64x64 samples are divided into smaller ones, which are
//! predicted from samples around them in 35 ways or from two pictures. Coefficients have codes
//! like in RealVideo 4.

mod filter;
mod intra;
mod lengths;
mod motion;
#[cfg(test)]
mod random;
mod residue;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::svq3::signed_number;

use filter::Filter;
use intra::{Around, Place};
use motion::{Motion, Source, Vector};
use residue::{Coefficients, Quant, Shape};

/// The size of the largest blocks. Each row of them is stored on its own.
const LARGEST: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PictureKind {
    I,
    P,
    B,
}

/// What a packet starts with.
#[derive(Debug, Clone)]
struct Header {
    kind: PictureKind,
    quant: u32,
    /// How much finer the codes are than the quantiser.
    code_change: u32,
    size: (usize, usize),
    /// Blocks can come from the picture before the last one too.
    has_older: bool,
    /// How the quantiser changes within the picture.
    quant_change: u32,
    has_filter: bool,
    filters_chroma: bool,
}

/// Takes one or two bits for a number from 0 to 2.
fn read_012(bits: &mut BitReader) -> u32 {
    match bits.flag() {
        true => bits.take(1) + 1,
        false => 0,
    }
}

impl Header {
    fn read(bits: &mut BitReader) -> Result<Header> {
        if bits.take(2) != 3 {
            return Err(Error::Invalid("the start of the picture"));
        }
        bits.skip(6);
        let kind = match bits.take(2) {
            0 => PictureKind::I,
            1 => PictureKind::P,
            2 => PictureKind::B,
            _ => return Err(Error::Invalid("the kind of picture")),
        };
        let quant = bits.take(6);
        bits.skip(3);
        let code_change = bits.take(2);
        bits.skip(3);
        // The time.
        bits.skip(24);
        let width = 4 * (bits.take(11) as usize + 1);
        let height = 4 * bits.take(11) as usize;
        check_size(width, height)?;
        bits.skip(1);
        let has_older = kind != PictureKind::I && {
            if bits.flag() {
                bits.skip(3);
            }
            bits.flag()
        };
        read_012(bits);
        read_012(bits);
        let quant_change = read_012(bits);
        let has_filter = bits.flag();
        let filters_chroma = has_filter && !bits.flag();
        if bits.flag() {
            let count = bits.take(2);
            if count > 0 {
                bits.skip(2);
                // 2 bytes, then 4 and 8.
                bits.skip(8 * ((2 << count) - 2));
            }
        }
        bits.check()?;
        Ok(Header {
            kind,
            quant,
            code_change,
            size: (width, height),
            has_older,
            quant_change,
            has_filter,
            filters_chroma,
        })
    }

    /// Reads how much the quantiser changes for a block, and returns the new one and the one that
    /// chooses the codes.
    fn read_quant(&self, bits: &mut BitReader) -> Result<(usize, usize)> {
        let change = match self.quant_change {
            0 => 0,
            1 => match read_012(bits) {
                2 => -1,
                change => change as i32,
            },
            _ if !bits.flag() => 0,
            _ => [1, 2, -1, -2][bits.take(2) as usize],
        };
        let quant = self.quant as i32 + change;
        if !(0..32).contains(&quant) {
            return Err(Error::Invalid("the quantiser"));
        }
        let quant = quant as usize;
        let code = quant
            + match self.code_change {
                0 => 0,
                2.. if quant <= 18 => 10,
                _ if quant <= 25 => 5,
                _ => 0,
            };
        Ok((quant, code))
    }
}

/// Returns the data of each row of the largest blocks, after the sizes of them.
fn read_rows<'a>(bits: &mut BitReader, data: &'a [u8], count: usize) -> Result<Vec<&'a [u8]>> {
    let length = bits.take(5) + 1;
    let signs: Vec<_> = (0..count).map(|_| bits.flag()).collect();
    let mut size = 0i64;
    let mut sizes = Vec::new();
    for is_larger in signs {
        let change = i64::from(bits.take(length));
        // The first size is stored as it is.
        size += if is_larger || sizes.is_empty() {
            change
        } else {
            -change
        };
        sizes.push(usize::try_from(size).map_err(|_| Error::Invalid("the size of a row"))?);
        bits.check()?;
    }
    bits.align();
    let mut data = &data[bits.position() / 8..];
    let rows = sizes.into_iter().map(|size| {
        let row;
        (row, data) = data.split_at(size.min(data.len()));
        row
    });
    Ok(rows.collect())
}

/// How a block is divided for prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parts {
    One,
    Rows,
    Columns,
    Quarters,
    /// A quarter is above the rest, and the other way around.
    ThinRowFirst,
    ThinRowLast,
    ThinColumnFirst,
    ThinColumnLast,
}

const PARTS: [Parts; 8] = [
    Parts::One,
    Parts::Rows,
    Parts::Columns,
    Parts::Quarters,
    Parts::ThinRowFirst,
    Parts::ThinRowLast,
    Parts::ThinColumnFirst,
    Parts::ThinColumnLast,
];

/// A place and a size in samples.
type Area = ((usize, usize), (usize, usize));

impl Parts {
    /// The parts of a block of this size.
    fn areas(self, size: usize) -> impl Iterator<Item = Area> {
        let (half, quarter) = (size / 2, size / 4);
        let rows = |first: usize| vec![((0, 0), (size, first)), ((0, first), (size, size - first))];
        let columns =
            |first: usize| vec![((0, 0), (first, size)), ((first, 0), (size - first, size))];
        let areas = match self {
            Parts::One => vec![((0, 0), (size, size))],
            Parts::Rows => rows(half),
            Parts::Columns => columns(half),
            Parts::Quarters => [(0, 0), (half, 0), (0, half), (half, half)]
                .map(|place| (place, (half, half)))
                .to_vec(),
            Parts::ThinRowFirst => rows(quarter),
            Parts::ThinRowLast => rows(size - quarter),
            Parts::ThinColumnFirst => columns(quarter),
            Parts::ThinColumnLast => columns(size - quarter),
        };
        areas.into_iter()
    }
}

/// How the mode of a block is stored.
#[derive(Clone, Copy)]
enum Mode {
    /// One of three that are likely.
    Likely(usize),
    /// The number among all others.
    Other(usize),
    Fixed(usize),
}

impl Mode {
    fn read(bits: &mut BitReader) -> Mode {
        match bits.flag() {
            true => Mode::Likely(read_012(bits) as usize),
            false => Mode::Other(bits.take(5) as usize),
        }
    }
}

/// What was decoded of 4x4 samples.
#[derive(Clone, Copy)]
struct Block {
    /// If it is predicted from its surroundings, the way how.
    mode: Option<u8>,
}

/// Where the filter goes after all blocks of a large one are decoded.
struct Filtered {
    x: usize,
    y: usize,
    size: usize,
    /// How many samples each transform has.
    step: usize,
    is_intra: bool,
    is_skipped: bool,
}

/// Everything about the picture that is being decoded.
struct Reading<'a> {
    header: &'a Header,
    /// Its size is a multiple of 16.
    picture: Picture<u8>,
    /// The ones to predict from: for the first, the older and the later [`Source`].
    sources: [Option<&'a Picture<u8>>; 3],
    /// How many blocks of 4x4 samples are in a row, with room for whole large blocks.
    stride: usize,
    blocks: Vec<Block>,
    motions: Vec<Motion>,
    filter: Option<Filter>,
    /// Which blocks of 8x8 samples in this large one have coefficients.
    coded: [bool; 64],
    filtered: Vec<Filtered>,
}

impl<'a> Reading<'a> {
    fn new(
        header: &'a Header,
        picture: Picture<u8>,
        sources: [Option<&'a Picture<u8>>; 3],
    ) -> Reading<'a> {
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let stride = width.next_multiple_of(LARGEST) / 4;
        let count = stride * (height.next_multiple_of(LARGEST) / 4);
        let filter = header
            .has_filter
            .then(|| Filter::new(width, height, header.filters_chroma));
        Reading {
            header,
            picture,
            sources,
            stride,
            blocks: vec![Block { mode: Some(0) }; count],
            motions: vec![Motion::default(); count],
            filter,
            coded: [false; 64],
            filtered: Vec::new(),
        }
    }

    fn size(&self) -> (usize, usize) {
        let plane = &self.picture.planes[0];
        (plane.width, plane.height)
    }

    /// Reads a row of the largest blocks.
    fn read_row(&mut self, bits: &mut BitReader, y: usize) -> Result<()> {
        for x in (0..self.size().0).step_by(LARGEST) {
            let (quant, code) = self.header.read_quant(bits)?;
            self.coded = [false; 64];
            self.filtered.clear();
            self.read_block(bits, (x, y), LARGEST, (quant, code))?;
            bits.check()?;
            self.filter(quant);
        }
        Ok(())
    }

    fn filter(&mut self, quant: usize) {
        let Some(filter) = &mut self.filter else {
            return;
        };
        for block in &self.filtered {
            let places = |start: usize| (start..start + block.size).step_by(block.step);
            for y in places(block.y) {
                for x in places(block.x) {
                    let is_coded = self.coded[y % LARGEST / 8 * 8 + x % LARGEST / 8];
                    let strength = match block.is_intra {
                        true => 2,
                        false => u8::from(is_coded && !block.is_skipped),
                    };
                    filter.filter(
                        &mut self.picture,
                        (x, y, block.step),
                        (quant, strength),
                        (&self.motions, self.stride),
                    );
                }
            }
        }
    }

    fn read_block(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        size: usize,
        (quant, code): (usize, usize),
    ) -> Result<()> {
        let (width, height) = self.size();
        if x >= width || y >= height {
            return Ok(());
        }
        if x + size > width || y + size > height || size > 8 && bits.flag() {
            let half = size / 2;
            for (right, down) in [(0, 0), (half, 0), (0, half), (half, half)] {
                self.read_block(bits, (x + right, y + down), half, (quant, code))?;
            }
            return Ok(());
        }
        let kind = match self.header.kind {
            PictureKind::I => 0,
            _ => bits.take(2),
        };
        let is_intra = kind == 0;
        // Both 2 and 3 take the vectors from around the block, but only 3 has coefficients.
        let is_skipped = kind == 2;
        let parts = match kind {
            0 => self.read_intra(bits, (x, y), size)?,
            1 => self.read_vectors(bits, (x, y), size)?,
            _ => {
                let index = (0..3).take_while(|_| bits.flag()).count();
                self.take_near((x, y), size, index)?;
                Parts::One
            }
        };
        let is_whole = parts == Parts::One;
        self.filtered.push(Filtered {
            x,
            y,
            size,
            step: if size == 8 || size == 16 && !is_whole {
                8
            } else {
                16
            },
            is_intra,
            is_skipped,
        });
        if is_skipped {
            return Ok(());
        }
        let quant = Quant {
            value: quant,
            code,
            is_intra,
        };
        match (size, is_whole) {
            (8, true) => self.read_small(bits, (x, y), quant),
            (8, false) => self.read_small_quarters(bits, (x, y), quant),
            (16, false) => self.read_quarters(bits, (x, y), quant),
            _ => self.read_large(bits, (x, y), size, quant),
        }
    }

    /// Reads the modes of a block and predicts it, but not luma if it has quarters with modes of
    /// their own.
    fn read_intra(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        size: usize,
    ) -> Result<Parts> {
        let at = y / 4 * self.stride + x / 4;
        let has_quarters = size == 8 && bits.flag();
        if has_quarters {
            let modes = [(); 4].map(|()| Mode::read(bits));
            for (quarter, mode) in modes.into_iter().enumerate() {
                let mode = self.find_mode((x, y), 4, quarter, mode);
                let at = at + quarter / 2 * self.stride + quarter % 2;
                self.blocks[at].mode = Some(mode);
            }
        } else {
            let mode = match size {
                LARGEST => Mode::Fixed(usize::from(!bits.flag())),
                _ => Mode::read(bits),
            };
            let mode = self.find_mode((x, y), size, 0, mode);
            let block = Block { mode: Some(mode) };
            for row in self.blocks[at..].chunks_mut(self.stride).take(size / 4) {
                row[..size / 4].fill(block);
            }
            self.predict_luma((x, y), size);
        }
        let mode = self.blocks[at].mode.unwrap_or(0).into();
        for plane in &mut self.picture.planes[1..] {
            let place = Place {
                x: x / 2,
                y: y / 2,
                size: size / 2,
            };
            let around = Around::new(plane, place, 2);
            intra::predict(plane, place, &around, mode, false);
        }
        Ok(match has_quarters {
            true => Parts::Quarters,
            false => Parts::One,
        })
    }

    fn predict_luma(&mut self, (x, y): (usize, usize), size: usize) {
        let mode = self.blocks[y / 4 * self.stride + x / 4].mode;
        let plane = &mut self.picture.planes[0];
        let place = Place { x, y, size };
        let around = Around::new(plane, place, 1);
        intra::predict(plane, place, &around, mode.unwrap_or(0).into(), true);
    }

    /// Finds the mode of a block, or of one of its quarters, with those around it.
    fn find_mode(&self, (x, y): (usize, usize), size: usize, quarter: usize, mode: Mode) -> u8 {
        if let Mode::Fixed(mode) = mode {
            return mode as u8;
        }
        let (width, height) = self.size();
        let (right, down) = (quarter % 2, quarter / 2);
        let at = y / 4 * self.stride + x / 4;
        // These places are not always next to the quarter.
        let above = y > 0 && x + 4 * right + size <= width;
        let above = above.then(|| at - self.stride + right);
        let left = x > 0 && y + 4 * down + size <= height;
        let left = left.then(|| at + down * self.stride - 1);
        let corner = match (right, down) {
            (_, 0) => (x + 4 * right > 0 && y > 0).then(|| at + right - self.stride - 1),
            _ => (x > 0).then(|| at - 1),
        };
        let mut likely = [0; 3];
        let mut count = 0;
        let near = [above, left, corner].into_iter().flatten();
        let near = near.filter_map(|at| self.blocks[at].mode);
        for mode in near.chain([0, 1, 10, 26, 18, 2]) {
            if count < 3 && !likely[..count].contains(&mode) {
                likely[count] = mode;
                count += 1;
            }
        }
        match mode {
            Mode::Likely(index) => likely[index],
            Mode::Other(number) | Mode::Fixed(number) => {
                likely.sort_unstable();
                (likely.into_iter())
                    .fold(number as u8, |mode, likely| mode + u8::from(mode >= likely))
            }
        }
    }

    /// Stores what is known of a part that is predicted from other pictures, and predicts it.
    fn predict(&mut self, ((x, y), size): Area, motion: Motion) -> Result<()> {
        let at = y / 4 * self.stride + x / 4;
        for row in 0..size.1 / 4 {
            let range = at + row * self.stride..at + row * self.stride + size.0 / 4;
            self.blocks[range.clone()].fill(Block { mode: None });
            self.motions[range].fill(motion);
        }
        let [first, older, later] = self.sources;
        let sources = match motion.source {
            Source::None => [None, None],
            Source::First => [Some((first, 0)), None],
            Source::Older => [Some((older, 0)), None],
            Source::Later => [Some((later, 1)), None],
            Source::Both => [Some((first, 0)), Some((later, 1))],
        };
        for (number, (source, vector)) in sources.into_iter().flatten().enumerate() {
            let source = source.ok_or(Error::Missing("a frame to predict from"))?;
            let vector = motion.vectors[vector];
            let is_second = number > 0;
            motion::predict(&mut self.picture, source, (x, y), size, vector, is_second);
        }
        Ok(())
    }

    /// Reads the vectors of a block and predicts it.
    fn read_vectors(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        size: usize,
    ) -> Result<Parts> {
        let parts = PARTS[bits.take(if size == 8 { 2 } else { 3 }) as usize];
        let mut motions = [Motion::default(); 4];
        let areas = || parts.areas(size);
        for (_, motion) in areas().zip(&mut motions) {
            let source = match self.header.kind {
                PictureKind::B => match size == 8 && parts != Parts::One || bits.flag() {
                    true if bits.flag() => Source::Later,
                    true => Source::First,
                    false => Source::Both,
                },
                _ if self.header.has_older && bits.flag() => Source::Older,
                _ => Source::First,
            };
            motion.source = source;
            for (direction, vector) in motion.vectors.iter_mut().enumerate() {
                if source.has(direction) {
                    *vector = read_vector(bits)?;
                }
            }
        }
        let width = self.size().0;
        for (((right, down), size), motion) in areas().zip(motions) {
            let (x, y) = (x + right, y + down);
            let at = y / 4 * self.stride + x / 4;
            let near = [
                (x > 0).then(|| at - 1),
                (y > 0).then(|| at - self.stride),
                (y > 0 && x + size.0 + 4 <= width).then(|| at - self.stride + size.0 / 4),
            ];
            let near = near.into_iter().flatten().map(|at| &self.motions[at]);
            let motion = motion.predict(near);
            // The next parts need this one, but not its samples.
            self.predict(((x, y), size), motion)?;
        }
        Ok(parts)
    }

    /// Predicts a block like one of those around it.
    fn take_near(&mut self, (x, y): (usize, usize), size: usize, index: usize) -> Result<()> {
        let (width, height) = self.size();
        let at = y / 4 * self.stride + x / 4;
        let stride = self.stride;
        let count = size / 4;
        let near = [
            (x > 0).then(|| at - 1),
            (y > 0).then(|| at - stride),
            (y > 0 && x + size < width).then(|| at - stride + count),
            (x > 0 && y + size < height).then(|| at + stride * count - 1),
            (x > 0).then(|| at + stride * (count - 1) - 1),
            (y > 0).then(|| at - stride + count - 1),
            (x > 0 && y > 0).then(|| at - stride - 1),
        ];
        let mut found = [Motion {
            source: Source::First,
            vectors: [[0; 2]; 2],
        }; 4];
        let mut found_count = 0;
        for at in near.into_iter().flatten() {
            let motion = self.motions[at];
            let is_new = motion.source != Source::None && !found[..found_count].contains(&motion);
            if is_new && found_count < 4 {
                found[found_count] = motion;
                found_count += 1;
            }
        }
        self.predict(((x, y), (size, size)), found[index])
    }

    /// Notes that there are coefficients in 8x8 samples.
    fn set_coded(&mut self, x: usize, y: usize) {
        self.coded[y % LARGEST / 8 * 8 + x % LARGEST / 8] = true;
    }

    /// Reads the coefficients of 8x8 samples.
    fn read_small(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        quant: Quant,
    ) -> Result<()> {
        let pattern = quant.small_pattern(bits, false)?;
        if pattern == 0 {
            return Ok(());
        }
        self.set_coded(x, y);
        let coefficients = Coefficients::read(bits, quant, pattern, Shape::Small)?;
        if pattern & 15 > 0 {
            coefficients.add_8x8(0, &mut self.picture.planes[0], x, y);
        }
        self.add_small_chroma(&coefficients, pattern, (x, y));
        Ok(())
    }

    fn add_small_chroma(
        &mut self,
        coefficients: &Coefficients,
        pattern: u32,
        (x, y): (usize, usize),
    ) {
        for plane in 1..3 {
            if pattern >> (3 + plane) & 1 > 0 {
                let output = &mut self.picture.planes[plane];
                coefficients.add_4x4(plane, 0, output, x / 2, y / 2);
            }
        }
    }

    /// The same if the samples are divided.
    fn read_small_quarters(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        quant: Quant,
    ) -> Result<()> {
        let pattern = quant.small_pattern(bits, true)?;
        if pattern > 0 {
            self.set_coded(x, y);
        }
        let coefficients = Coefficients::read(bits, quant, pattern, Shape::SmallQuarters)?;
        for quarter in 0..4 {
            let (x, y) = (x + 4 * (quarter % 2), y + 4 * (quarter / 2));
            if quant.is_intra {
                self.predict_luma((x, y), 4);
            }
            if pattern >> quarter & 1 > 0 {
                coefficients.add_4x4(0, quarter, &mut self.picture.planes[0], x, y);
            }
        }
        self.add_small_chroma(&coefficients, pattern, (x, y));
        Ok(())
    }

    /// Reads those of 16x16 samples that are divided.
    fn read_quarters(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        quant: Quant,
    ) -> Result<()> {
        if !bits.flag() {
            return Ok(());
        }
        let pattern = quant.large_pattern(bits, true)?;
        let coefficients = Coefficients::read(bits, quant, pattern, Shape::LargeQuarters)?;
        for block in (0..24).filter(|block| pattern >> block & 1 > 0) {
            let (plane, index, columns) = match block {
                0..16 => (0, block, 4),
                _ => (block / 4 - 3, block % 4, 2),
            };
            let (right, down) = (index % columns, index / columns);
            let shift = usize::from(plane > 0);
            let output = &mut self.picture.planes[plane];
            let place = ((x >> shift) + 4 * right, (y >> shift) + 4 * down);
            coefficients.add_4x4(plane, index, output, place.0, place.1);
            let step = if plane == 0 { 4 } else { 8 };
            self.set_coded(x + step * right, y + step * down);
        }
        Ok(())
    }

    /// Reads those of one or more blocks of 16x16 samples.
    fn read_large(
        &mut self,
        bits: &mut BitReader,
        (x, y): (usize, usize),
        size: usize,
        quant: Quant,
    ) -> Result<()> {
        let columns = size / 16;
        let parts = bits.take((columns * columns) as u32);
        for part in (0..columns * columns).filter(|part| parts >> part & 1 > 0) {
            let (x, y) = (x + 16 * (part % columns), y + 16 * (part / columns));
            for (right, down) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                self.set_coded(x + right, y + down);
            }
            let pattern = quant.large_pattern(bits, false)?;
            if pattern == 0 {
                continue;
            }
            let coefficients = Coefficients::read(bits, quant, pattern, Shape::Large)?;
            if pattern & 0xffff > 0 {
                coefficients.add_16x16(&mut self.picture.planes[0], x, y);
            }
            for plane in 1..3 {
                if pattern >> (12 + 4 * plane) & 15 > 0 {
                    let output = &mut self.picture.planes[plane];
                    coefficients.add_8x8(plane, output, x / 2, y / 2);
                }
            }
        }
        Ok(())
    }
}

fn read_vector(bits: &mut BitReader) -> Result<Vector> {
    Ok([signed_number(bits)? as i16, signed_number(bits)? as i16])
}

/// A picture that others are predicted from.
struct Reference {
    picture: Arc<Picture<u8>>,
    size: (usize, usize),
    is_damaged: bool,
}

#[derive(Default)]
pub(crate) struct Decoder {
    /// The last two. The newest one comes last.
    references: [Option<Reference>; 2],
}

impl Format for Decoder {
    /// What files have about the video is of no use here.
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let Some(&count) = data.first() else {
            return Ok(());
        };
        // There is a table of slices like in RealVideo 4, but it is not needed.
        let data = data.get(9 + 8 * usize::from(count)..);
        let data = data.ok_or(Error::UnexpectedEnd)?;
        let bits = &mut BitReader::new(data);
        let header = Header::read(bits)?;
        let (width, height) = header.size;
        let rows = read_rows(bits, data, height.div_ceil(LARGEST))?;

        for reference in &mut self.references {
            reference.take_if(|reference| reference.size != header.size);
        }
        let [before, last] = self.references.each_ref().map(Option::as_ref);
        let (sources, needed) = match header.kind {
            PictureKind::I => ([None; 3], 0),
            PictureKind::P => ([last, before, None], 1),
            PictureKind::B => ([before, None, last], 2),
        };
        if sources.iter().flatten().count() < needed {
            return Err(Error::Missing("a frame to predict from"));
        }
        let picture = match last {
            // What is missing later stays like this.
            Some(last) => Picture::clone(&last.picture),
            None => {
                let [width, height] = [width, height].map(|size| size.next_multiple_of(16));
                Picture::new(width, height, ChromaFormat::Yuv420, 3, 128)?
            }
        };
        let pictures = sources.map(|source| Some(&*source?.picture));
        let mut reading = Reading::new(&header, picture, pictures);
        let mut result = Ok(());
        for (row, data) in rows.into_iter().enumerate() {
            let this = reading.read_row(&mut BitReader::new(data), LARGEST * row);
            result = result.and(this);
        }

        let picture = Arc::new(reading.picture);
        let is_damaged = result.is_err() || sources.iter().flatten().any(|s| s.is_damaged);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = header.kind == PictureKind::I;
        info.is_damaged = is_damaged;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        if header.kind == PictureKind::B {
            output.show(frame);
            return result;
        }
        output.show_later(frame);
        self.references.swap(0, 1);
        self.references[1] = Some(Reference {
            picture,
            size: header.size,
            is_damaged,
        });
        result
    }

    fn reset(&mut self) {
        self.references = [None, None];
    }
}
