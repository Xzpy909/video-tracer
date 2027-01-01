//! Intel Indeo 4 and 5, which are also called Indeo Video Interactive.
//!
//! Luma can be split into four bands for smaller and larger detail, which are decoded on their
//! own. Each band consists of tiles, and these of macroblocks with blocks of 8x8 or 4x4 samples.

mod headers;
#[cfg(test)]
mod random;
mod tables;
mod transform;

use std::num::Wrapping;
use std::sync::{Arc, LazyLock};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::vlc::Vlc;

use headers::{BandHeader, PictureHeader};
use tables::*;
use transform::{Quarter, Transform, join_5_3, join_haar};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Version {
    Four,
    Five,
}

/// Reads numbers that start with their least significant bit. The bits of each byte are in the
/// opposite order here.
#[derive(Clone)]
struct Bits<'a> {
    bits: BitReader<'a>,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> u32 {
        self.bits.take(count).reverse_bits() >> (32 - count)
    }

    fn flag(&mut self) -> bool {
        self.bits.flag()
    }

    fn skip(&mut self, count: u32) {
        self.bits.skip(count);
    }

    fn align(&mut self) {
        self.bits.align();
    }

    fn check(&self) -> Result<()> {
        self.bits.check()
    }

    fn code(&mut self, codes: &Vlc) -> Result<u32> {
        codes.read(&mut self.bits).map(u32::from)
    }

    /// Takes a number that is coded as 0, 1, -1, 2, -2...
    fn signed(&mut self, codes: &Vlc) -> Result<i32> {
        self.code(codes).map(signed)
    }
}

fn signed(value: u32) -> i32 {
    let half = value.div_ceil(2) as i32;
    if value % 2 == 1 { half } else { -half }
}

/// Makes codes that start with some ones and a zero. Each number is how many bits come after
/// that, and the last ones have no zero.
fn make_codes(rows: &[u8]) -> Result<Vec<(u32, u8, u16)>> {
    let mut codes = Vec::new();
    for (ones, &more) in rows.iter().enumerate() {
        if codes.len() == 256 {
            break;
        }
        let has_zero = ones + 1 < rows.len();
        let free = u32::from(more) + u32::from(has_zero);
        let length = ones as u32 + free;
        if length > 13 {
            return Err(Error::Invalid("a code is too long"));
        }
        let first = ((1 << ones) - 1) << free;
        for code in 0..1 << more {
            if codes.len() < 256 {
                codes.push((first | code, length.max(1) as u8, codes.len() as u16));
            }
        }
    }
    Ok(codes)
}

static KNOWN_CODES: LazyLock<[Vec<Arc<Vlc>>; 2]> = LazyLock::new(|| {
    [&MACROBLOCK_CODES, &BLOCK_CODES].map(|tables| {
        let codes = tables.iter().map(|rows| make_codes(rows).unwrap());
        codes.map(|codes| Arc::new(Vlc::new(codes))).collect()
    })
});

/// Finds the codes that a header tells, and keeps the last that were not one of the usual ones.
#[derive(Default)]
struct Codes {
    last: Option<(Vec<u8>, Arc<Vlc>)>,
}

impl Codes {
    fn read(&mut self, bits: &mut Bits, is_coded: bool, is_block: bool) -> Result<Arc<Vlc>> {
        let known = &KNOWN_CODES[usize::from(is_block)];
        if !is_coded {
            return Ok(known[7].clone());
        }
        let number = bits.take(3) as usize;
        if number < 7 {
            return Ok(known[number].clone());
        }
        let count = bits.take(4);
        if count == 0 {
            return Err(Error::Invalid("there are no codes"));
        }
        let rows: Vec<_> = (0..count).map(|_| bits.take(4) as u8).collect();
        if let Some((last, codes)) = &self.last
            && *last == rows
        {
            return Ok(codes.clone());
        }
        let codes = Arc::new(Vlc::new(make_codes(&rows)?));
        self.last = Some((rows, codes.clone()));
        Ok(codes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Intra,
    /// Not predicted either, but macroblocks can be left out.
    IntraWithGaps,
    Inter,
    /// Predicted from the last picture and the next one.
    Both,
    /// Nothing is predicted from it but pictures of the same kind.
    Scalable,
    /// Nothing is predicted from it.
    Droppable,
    /// There is no picture, and the last one stays.
    Empty,
    /// The same, but the picture that came with the last key frame is shown now.
    Last,
}

impl Kind {
    /// Whether others are predicted from it.
    fn is_reference(self) -> bool {
        matches!(self, Kind::Intra | Kind::IntraWithGaps | Kind::Inter)
    }
}

/// The size of a picture, and how it is split.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    size: (usize, usize),
    tile: (usize, usize),
    /// Luma has four bands.
    has_bands: bool,
}

/// In which order coefficients are stored.
enum Order {
    Table(&'static [u8]),
    Rows(u8),
    Columns(u8),
}

impl Order {
    fn positions(self) -> Vec<u8> {
        match self {
            Order::Table(table) => table.to_vec(),
            Order::Rows(size) => (0..size * size).collect(),
            Order::Columns(size) => (0..size * size)
                .map(|at| at % size * size + at / size)
                .collect(),
        }
    }
}

struct Band {
    plane: usize,
    number: usize,
    width: usize,
    height: usize,
    /// The size in memory, which is a whole number of macroblocks.
    stride: usize,
    rows: usize,
    tile: (usize, usize),
    macroblock: usize,
    block: usize,
    /// Vectors are in half samples.
    has_halves: bool,
    transform: Transform,
    /// The first coefficient is predicted from the last block.
    has_mean: bool,
    scan: Vec<u8>,
    /// Steps for blocks that are not predicted, and for those that are.
    steps: [&'static [u16]; 2],
    /// How much coarser the steps get.
    scales: Option<[&'static [u8; 24]; 2]>,
    /// Pictures that take turns.
    pictures: [Vec<i16>; 4],
}

#[derive(Debug, Clone, Copy)]
struct Tile {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Band {
    fn new(layout: &Layout, plane: usize, number: usize) -> Band {
        let has_bands = plane == 0 && layout.has_bands;
        let size = |size: usize| match (plane, has_bands) {
            (0, false) => size,
            (0, true) => size.div_ceil(2),
            _ => size.div_ceil(4),
        };
        let (width, height) = (size(layout.size.0), size(layout.size.1));
        let whole = if plane == 0 { 16 } else { 8 };
        Band {
            plane,
            number,
            width,
            height,
            stride: width.next_multiple_of(whole),
            rows: height.next_multiple_of(whole),
            tile: (size(layout.tile.0), size(layout.tile.1)),
            macroblock: match (plane, has_bands) {
                (0, false) => 16,
                (0, true) => 8,
                _ => 4,
            },
            block: if plane == 0 { 8 } else { 4 },
            has_halves: false,
            transform: Transform::None,
            has_mean: false,
            scan: Vec::new(),
            steps: [&[], &[]],
            scales: None,
            pictures: Default::default(),
        }
    }

    fn tiles(&self) -> Vec<Tile> {
        let mut tiles = Vec::new();
        for y in (0..self.height).step_by(self.tile.1) {
            for x in (0..self.width).step_by(self.tile.0) {
                tiles.push(Tile {
                    x,
                    y,
                    width: self.tile.0.min(self.width - x),
                    height: self.tile.1.min(self.height - y),
                });
            }
        }
        tiles
    }

    /// How many macroblocks a tile has in a row, and in all.
    fn count(&self, tile: Tile) -> (usize, usize) {
        let columns = tile.width.div_ceil(self.macroblock);
        (columns, columns * tile.height.div_ceil(self.macroblock))
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Macroblock {
    /// The last picture is used for bit 0, and the next one for bit 1. With none of them, it is
    /// not predicted.
    kind: u8,
    /// Which blocks are coded.
    pattern: u32,
    /// How the steps change.
    steps: i8,
    /// To the right and down, in the last picture and in the next one.
    vectors: [[i8; 2]; 2],
}

/// Changes vectors of the first band to those of a smaller one.
fn scale(vector: [i8; 2], shift: usize) -> [i8; 2] {
    vector.map(|value| {
        let value = i32::from(value);
        if shift == 0 {
            return value as i8;
        }
        ((value + i32::from(value > 0) + (shift as i32 - 1)) >> shift) as i8
    })
}

/// Where a macroblock is predicted from.
#[derive(Clone, Copy)]
struct Source {
    /// The last picture or the next one.
    picture: usize,
    /// How far away it is in memory.
    offset: isize,
    has_half: [bool; 2],
}

/// Reads one band of a picture.
struct BandReader<'a, 'b> {
    version: Version,
    band: &'a Band,
    kind: Kind,
    header: &'a BandHeader,
    picture: &'a PictureHeader,
    samples: &'a mut [i16],
    /// The last picture and the next one.
    sources: [&'a [i16]; 2],
    bits: &'a mut Bits<'b>,
    /// How much smaller vectors are than those of the first band.
    shift: usize,
}

impl BandReader<'_, '_> {
    /// `known` are the macroblocks that were here in the last picture, and they become those of
    /// this one. `first` are those of the first band, unless this is it.
    fn read_tile(
        &mut self,
        tile: Tile,
        start: &mut usize,
        known: &mut [Macroblock],
        first: Option<&[Macroblock]>,
    ) -> Result<()> {
        if self.bits.flag() {
            self.bits.check()?;
            return self.copy_tile(tile, known, first);
        }
        let mut length = 0;
        if self.bits.flag() {
            length = self.bits.take(8) as usize;
            if length == 255 {
                length = self.bits.take(24) as usize;
            }
        }
        self.bits.align();
        if length == 0 {
            return Err(Error::Invalid("a tile has no length"));
        }
        self.read_macroblocks(known, first)?;
        let (columns, _) = self.band.count(tile);
        let mut mean = Wrapping(0);
        for (number, macroblock) in known.iter().enumerate() {
            let x = tile.x + number % columns * self.band.macroblock;
            let y = tile.y + number / columns * self.band.macroblock;
            self.read_blocks(macroblock, x, y, &mut mean)?;
        }
        self.bits.align();
        self.bits.check()?;
        if (self.bits.bits.position() - *start) / 8 != length {
            return Err(Error::Invalid("the length of a tile"));
        }
        *start += 8 * length;
        Ok(())
    }

    fn read_macroblocks(
        &mut self,
        list: &mut [Macroblock],
        first: Option<&[Macroblock]>,
    ) -> Result<()> {
        let header = self.header;
        let codes = &*self.picture.macroblocks;
        let is_first = first.is_none();
        if is_first
            && (header.takes_vectors
                || self.version == Version::Five && header.takes_steps && header.changes_steps)
        {
            return Err(Error::Invalid("the first band takes vectors of others"));
        }
        let bits = &mut *self.bits;
        // Changes of the steps have 8 bits before they get a sign.
        let steps = |bits: &mut Bits| -> Result<i8> {
            let value = bits.code(codes)? as u8 as i8;
            let half = value >> 1;
            Ok(if value & 1 == 1 {
                half + 1
            } else {
                half.wrapping_neg()
            })
        };
        let mut vector = [0i32; 2];
        for (number, macroblock) in list.iter_mut().enumerate() {
            let first = first.map(|first| &first[number]);
            let taken = first.filter(|_| header.takes_vectors);
            *macroblock = Macroblock::default();
            if bits.flag() {
                if self.kind == Kind::Intra {
                    return Err(Error::Invalid("a macroblock is left out in a key frame"));
                }
                macroblock.kind = 1;
                if is_first && self.picture.changes_steps {
                    macroblock.steps = steps(bits)?;
                }
                if let Some(first) = taken {
                    macroblock.vectors[0] = scale(first.vectors[0], self.shift);
                }
                continue;
            }
            macroblock.kind = match (taken, self.kind) {
                (Some(first), _) => first.kind,
                (None, Kind::Intra | Kind::IntraWithGaps) => 0,
                (None, Kind::Both) => bits.take(2) as u8,
                _ => bits.take(1) as u8,
            };
            let is_split = self.band.macroblock != self.band.block;
            macroblock.pattern = bits.take(if is_split { 4 } else { 1 });
            if header.takes_steps {
                macroblock.steps = match first {
                    Some(first) if header.changes_steps => first.steps,
                    _ => 0,
                };
            } else if macroblock.pattern != 0 || is_first && self.picture.changes_steps {
                macroblock.steps = steps(bits)?;
            }
            if macroblock.kind == 0 {
                continue;
            }
            let mut next = |bits: &mut Bits| -> Result<[i8; 2]> {
                vector[1] += bits.signed(codes)?;
                vector[0] += bits.signed(codes)?;
                Ok(vector.map(|value| value as i8))
            };
            let negative = |vector: [i8; 2]| vector.map(i8::wrapping_neg);
            macroblock.vectors[0] = match taken {
                Some(first) => scale(first.vectors[0], self.shift),
                None => next(bits)?,
            };
            if macroblock.kind == 3 && taken.is_none() {
                macroblock.vectors[1] = negative(next(bits)?);
            }
            if macroblock.kind == 2 {
                macroblock.vectors = [[0; 2], negative(macroblock.vectors[0])];
            }
        }
        bits.align();
        bits.check()
    }

    /// Finds where a macroblock is predicted from. All of it has to be in the picture.
    fn source(&self, x: usize, y: usize, next: bool, vector: [i8; 2]) -> Result<Source> {
        let halves = i32::from(self.band.has_halves);
        let whole = vector.map(|value| i32::from(value) >> halves);
        let has_half = vector.map(|value| i32::from(value) & halves == 1);
        let size = self.band.macroblock as i32;
        let is_inside = |place: usize, axis: usize, end: usize| {
            let first = place as i32 + whole[axis];
            first >= 0 && first + size + i32::from(has_half[axis]) <= end as i32
        };
        if !is_inside(x, 0, self.band.stride) || !is_inside(y, 1, self.band.rows) {
            return Err(Error::Invalid("a vector goes out of the picture"));
        }
        Ok(Source {
            picture: next.into(),
            offset: whole[1] as isize * self.band.stride as isize + whole[0] as isize,
            has_half,
        })
    }

    fn sources(&self, macroblock: &Macroblock, x: usize, y: usize) -> Result<[Option<Source>; 2]> {
        let mut sources = [None; 2];
        for (index, source) in sources.iter_mut().enumerate() {
            if macroblock.kind >> index & 1 == 1 {
                *source = Some(self.source(x, y, index == 1, macroblock.vectors[index])?);
            }
        }
        Ok(sources)
    }

    /// Takes a tile without any data from the last picture.
    fn copy_tile(
        &mut self,
        tile: Tile,
        list: &mut [Macroblock],
        first: Option<&[Macroblock]>,
    ) -> Result<()> {
        let header = self.header;
        let starts_again = self.version == Version::Four || !header.changes_steps;
        let mut is_moved = false;
        for (number, macroblock) in list.iter_mut().enumerate() {
            macroblock.kind = 1;
            macroblock.pattern = 0;
            let Some(first) = first else {
                if starts_again {
                    macroblock.steps = header.quantizer as i8;
                    macroblock.vectors = [[0; 2]; 2];
                }
                continue;
            };
            if header.takes_vectors {
                macroblock.vectors[0] = scale(first[number].vectors[0], self.shift);
                is_moved |= macroblock.vectors[0] != [0; 2];
            }
        }
        if !is_moved {
            let stride = self.band.stride;
            for y in tile.y..tile.y + tile.height {
                let row = y * stride + tile.x..y * stride + tile.x + tile.width;
                self.samples[row.clone()].copy_from_slice(&self.sources[0][row]);
            }
            return Ok(());
        }
        let (columns, _) = self.band.count(tile);
        for (number, macroblock) in list.iter().enumerate() {
            let x = tile.x + number % columns * self.band.macroblock;
            let y = tile.y + number / columns * self.band.macroblock;
            self.read_blocks(macroblock, x, y, &mut Wrapping(0))?;
        }
        Ok(())
    }

    fn read_blocks(
        &mut self,
        macroblock: &Macroblock,
        x: usize,
        y: usize,
        mean: &mut Wrapping<i32>,
    ) -> Result<()> {
        let (band, size) = (self.band, self.band.block);
        let is_intra = macroblock.kind == 0;
        let sources = self.sources(macroblock, x, y)?;
        let quantizer = self.header.quantizer + i32::from(macroblock.steps);
        let quantizer = match &band.scales {
            Some(scales) => scales[usize::from(!is_intra)][quantizer.clamp(0, 23) as usize].into(),
            None => quantizer.clamp(0, 31) as u32,
        };
        let parts = band.macroblock / size;
        for number in 0..parts * parts {
            let (x, y) = (x + number % parts * size, y + number / parts * size);
            let at = y * band.stride + x;
            let mut block = [Wrapping(0); 64];
            let is_coded = macroblock.pattern >> number & 1 == 1;
            if is_coded {
                self.read_block(&mut block, band.steps[usize::from(!is_intra)], quantizer)?;
                if is_intra && band.has_mean {
                    *mean += block[0];
                    block[0] = *mean;
                }
                band.transform.apply(&mut block, size);
            } else if is_intra {
                band.transform.apply_to_first(*mean, &mut block, size);
            }
            let block = block.map(|number| number.0 as i16);
            let mut predicted = [0; 64];
            self.predict(sources, at, &mut predicted);
            let rows = self.samples[at..].chunks_mut(band.stride);
            let content = block.chunks(size).zip(predicted.chunks(size));
            for (row, (block, predicted)) in rows.zip(content).take(size) {
                for ((sample, change), predicted) in row.iter_mut().zip(block).zip(predicted) {
                    *sample = predicted.wrapping_add(*change);
                }
            }
        }
        Ok(())
    }

    /// Reads the coefficients of a block.
    fn read_block(
        &mut self,
        block: &mut [Wrapping<i32>; 64],
        steps: &[u16],
        quantizer: u32,
    ) -> Result<()> {
        let (codes, runs) = (&*self.header.blocks, &self.header.runs);
        let mut next = 0;
        loop {
            let code = self.bits.code(codes)?;
            if code == runs.end.into() {
                break;
            }
            let (run, value) = if code == runs.escape.into() {
                let run = self.bits.code(codes)? + 1;
                let low = self.bits.code(codes)?;
                let high = self.bits.code(codes)?;
                (run, signed(high << 6 | low))
            } else {
                let (run, value) = runs.pairs[code as usize];
                (run.into(), value.into())
            };
            next += run as usize;
            let position = next.checked_sub(1).and_then(|at| self.band.scan.get(at));
            let Some(&position) = position else {
                return Err(Error::Invalid("too many coefficients"));
            };
            let step = ((u32::from(steps[usize::from(position)]) * quantizer) >> 9) as i32;
            let mut value = Wrapping(value);
            if step > 1 {
                let rest = Wrapping(((step ^ 1) - 1) >> 1);
                let is_positive = value.0 > 0;
                value *= step;
                value += if is_positive { rest } else { -rest };
            }
            block[usize::from(position)] = value;
        }
        if next == 0 {
            return Err(Error::Invalid("a coded block without coefficients"));
        }
        self.bits.check()
    }

    fn predict(&self, sources: [Option<Source>; 2], at: usize, block: &mut [i16; 64]) {
        let size = self.band.block;
        let read = |source: Source, block: &mut [i16; 64]| {
            let samples = self.sources[source.picture];
            let start = at.wrapping_add_signed(source.offset);
            let [right, down] = source.has_half.map(usize::from);
            for (y, row) in block.chunks_mut(size).enumerate().take(size) {
                let start = start + y * self.band.stride;
                let here = &samples[start..][..size];
                if !source.has_half.contains(&true) {
                    row.copy_from_slice(here);
                    continue;
                }
                let below = start + down * self.band.stride;
                let others = [start + right, below, below + right].map(|at| &samples[at..][..size]);
                for (x, sample) in row.iter_mut().enumerate() {
                    let sum = others.iter().map(|row| i32::from(row[x])).sum::<i32>();
                    *sample = ((i32::from(here[x]) + sum) >> 2) as i16;
                }
            }
        };
        match sources {
            [None, None] => {}
            [Some(source), None] | [None, Some(source)] => read(source, block),
            [Some(last), Some(next)] => {
                read(last, block);
                let mut other = [0; 64];
                read(next, &mut other);
                for (sample, other) in block.iter_mut().zip(other) {
                    *sample = sample.wrapping_add(other) >> 1;
                }
            }
        }
    }
}

/// Which of the pictures in memory have which role.
struct Buffers {
    target: usize,
    last: usize,
    /// Where the picture before the last one is in Indeo 4.
    before: usize,
    /// Which of the first two pictures the next one in Indeo 5 goes to.
    next: usize,
    /// The other picture for those of [`Kind::Scalable`], once there are two of them.
    scalable: Option<usize>,
}

impl Default for Buffers {
    fn default() -> Buffers {
        Buffers {
            target: 0,
            last: 1,
            before: 3,
            next: 0,
            scalable: None,
        }
    }
}

impl Buffers {
    fn advance_4(&mut self, before: Kind, kind: Kind) {
        if before.is_reference() {
            if !kind.is_reference() {
                std::mem::swap(&mut self.last, &mut self.before);
            }
            std::mem::swap(&mut self.target, &mut self.last);
        }
    }

    fn advance_5(&mut self, before: Kind, kind: Kind) {
        if before.is_reference() {
            self.next ^= 1;
            (self.target, self.last) = (self.next, self.next ^ 1);
        } else if before == Kind::Scalable {
            self.last = self.target;
            self.target = self.scalable.replace(self.target).unwrap_or(2);
        }
        if kind.is_reference() {
            if kind == Kind::Intra {
                self.next = 0;
            }
            self.scalable = None;
            (self.target, self.last) = (self.next, self.next ^ 1);
        }
    }
}

pub(crate) struct Decoder {
    version: Version,
    layout: Option<Layout>,
    /// Those of luma come first.
    bands: Vec<Band>,
    /// The macroblocks of each tile in the first band.
    macroblocks: Vec<Vec<Macroblock>>,
    codes: Codes,
    buffers: Buffers,
    /// Which pictures in memory have errors, or are predicted from one with errors.
    damaged: [bool; 4],
    has_key: bool,
    kind: Kind,
    /// A picture that came with a key frame, and is shown after the B frames.
    waiting: Option<Frame>,
}

impl Decoder {
    pub fn new(version: Version) -> Decoder {
        Decoder {
            version,
            layout: None,
            bands: Vec::new(),
            macroblocks: Vec::new(),
            codes: Codes::default(),
            buffers: Buffers::default(),
            damaged: [false; 4],
            has_key: false,
            kind: Kind::Intra,
            waiting: None,
        }
    }

    /// Makes new bands, unless nothing has changed.
    fn set_layout(&mut self, layout: Layout) {
        if self.layout.as_ref() == Some(&layout) {
            return;
        }
        let count = if layout.has_bands { 4 } else { 1 };
        let places = (0..count).map(|number| (0, number)).chain([(1, 0), (2, 0)]);
        self.bands = places
            .map(|(plane, number)| Band::new(&layout, plane, number))
            .collect();
        self.layout = Some(layout);
        self.has_key = false;
        self.set_macroblocks();
    }

    fn set_macroblocks(&mut self) {
        let band = &self.bands[0];
        let tiles = band.tiles().into_iter();
        self.macroblocks = tiles
            .map(|tile| vec![Macroblock::default(); band.count(tile).1])
            .collect();
    }

    fn read_layout_5(&mut self, bits: &mut Bits) -> Result<()> {
        self.has_key = false;
        let (layout, bands) = headers::layout_5(bits)?;
        let has_bands = layout.has_bands;
        self.set_layout(layout);
        let mut is_changed = false;
        let bands = bands.iter().chain(bands.last());
        for (band, new) in self.bands.iter_mut().zip(bands) {
            band.has_halves = new.has_halves;
            is_changed |= band.macroblock != new.macroblock;
            band.macroblock = new.macroblock;
            band.block = new.block;
            let (transform, order, steps) =
                headers::transform_5(band.plane, band.number, has_bands);
            band.transform = transform;
            band.has_mean = matches!(transform, Transform::Both(_));
            band.scan = order.positions();
            band.steps = [&INTRA_5[steps], &INTER_5[steps]];
            band.scales = Some([&INTRA_SCALES_5[steps], &INTER_SCALES_5[steps]]);
        }
        if is_changed {
            self.set_macroblocks();
        }
        Ok(())
    }

    /// Reads a picture, if there is one.
    fn read_picture(
        &mut self,
        bits: &mut Bits,
        timestamp: Option<i64>,
    ) -> Result<Option<(Frame, Result<()>)>> {
        let kind = match self.version {
            Version::Four => headers::kind_4(bits)?,
            Version::Five => headers::kind_5(bits)?,
        };
        let before = std::mem::replace(&mut self.kind, kind);
        if kind == Kind::Last {
            return Ok(None);
        }
        let is_empty = kind == Kind::Empty;
        if !is_empty {
            match self.version {
                Version::Four => self.set_layout(headers::layout_4(bits)?),
                Version::Five if kind == Kind::Intra => self.read_layout_5(bits)?,
                Version::Five => {}
            }
        }
        let is_intra = matches!(kind, Kind::Intra | Kind::IntraWithGaps);
        if !self.has_key && !is_intra {
            return Err(Error::Missing("the picture before"));
        }
        if kind == Kind::Scalable && self.bands.len() == 3 {
            self.kind = Kind::Inter;
            return Err(Error::Invalid("the type of a picture"));
        }
        let header = match self.version {
            _ if is_empty => None,
            Version::Four => Some(headers::picture_4(bits, &mut self.codes)?),
            Version::Five => Some(headers::picture_5(bits, &mut self.codes)?),
        };
        match self.version {
            Version::Four => self.buffers.advance_4(before, kind),
            Version::Five => self.buffers.advance_5(before, kind),
        }
        let Some(header) = header else {
            return Ok(None);
        };
        self.has_key = true;
        let Buffers {
            target,
            last,
            before,
            ..
        } = self.buffers;
        let sources = match kind {
            Kind::Both => [before, last],
            _ => [last; 2],
        };
        let result = (0..self.bands.len())
            .try_for_each(|index| self.read_band(index, &header, sources, bits));
        let is_damaged =
            result.is_err() || kind != Kind::Intra && sources.iter().any(|&at| self.damaged[at]);
        self.damaged[target] = is_damaged;
        let mut info = FrameInfo::new(0, 0, timestamp);
        (info.width, info.height) = self.layout.as_ref().unwrap().size;
        info.is_key = kind == Kind::Intra;
        info.is_damaged = is_damaged;
        let samples = Samples::Bytes(Arc::new(self.finish_picture(target)?));
        Ok(Some((Frame { samples, info }, result)))
    }

    fn read_band(
        &mut self,
        index: usize,
        picture: &PictureHeader,
        sources: [usize; 2],
        bits: &mut Bits,
    ) -> Result<()> {
        let first_size = self.bands[0].macroblock;
        let target = self.buffers.target;
        let band = &mut self.bands[index];
        for picture in [target, sources[0], sources[1]] {
            band.pictures[picture].resize(band.stride * band.rows, 0);
        }
        let header = match self.version {
            Version::Four => headers::band_4(bits, band, self.kind, picture, &mut self.codes)?,
            Version::Five => headers::band_5(bits, picture, &mut self.codes)?,
        };
        if band.macroblock > first_size {
            return Err(Error::Invalid("the first band has small macroblocks"));
        }
        let mut samples = std::mem::take(&mut band.pictures[target]);
        let band = &self.bands[index];
        let mut start = bits.bits.position();
        let mut reader = BandReader {
            version: self.version,
            band,
            kind: self.kind,
            header: &header,
            picture,
            samples: &mut samples,
            sources: sources.map(|index| &*band.pictures[index]),
            bits,
            shift: (first_size >> 3) - (band.macroblock >> 3),
        };
        let mut own = Vec::new();
        let result = band
            .tiles()
            .into_iter()
            .enumerate()
            .try_for_each(|(number, tile)| {
                let first = self.macroblocks.get_mut(number);
                let first = first.ok_or(Error::Invalid("the number of tiles"))?;
                if index == 0 {
                    return reader.read_tile(tile, &mut start, first, None);
                }
                let (_, count) = band.count(tile);
                if count != first.len() {
                    return Err(Error::Invalid("the number of macroblocks"));
                }
                own.clear();
                own.resize(count, Macroblock::default());
                reader.read_tile(tile, &mut start, &mut own, Some(first))
            });
        bits.align();
        self.bands[index].pictures[target] = samples;
        result
    }

    /// Makes the picture that is shown.
    fn finish_picture(&self, target: usize) -> Result<Picture<u8>> {
        let layout = self.layout.as_ref().unwrap();
        let (width, height) = layout.size;
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv410, 3, 128)?;
        let (luma, chroma) = self.bands.split_at(self.bands.len() - 2);
        let quarters = || {
            [0, 1, 2, 3].map(|number: usize| Quarter {
                samples: &luma[number].pictures[target],
                stride: luma[number].stride,
            })
        };
        // A band that was not reached has no samples.
        let is_whole = luma.iter().all(|band| !band.pictures[target].is_empty());
        match (layout.has_bands, self.version) {
            (false, _) => show_band(&luma[0], target, &mut picture.planes[0]),
            _ if !is_whole => {}
            (true, Version::Four) => join_haar(quarters(), &mut picture.planes[0]),
            (true, Version::Five) => join_5_3(quarters(), &mut picture.planes[0]),
        }
        // Cr comes before Cb.
        show_band(&chroma[1], target, &mut picture.planes[1]);
        show_band(&chroma[0], target, &mut picture.planes[2]);
        Ok(picture)
    }

    /// Finds the picture that comes after a key frame in the same packet.
    fn find_next(bits: &mut Bits) -> Option<usize> {
        // A text comes first.
        while bits.take(8) != 0 {
            bits.check().ok()?;
        }
        let position = bits.bits.position();
        let start = (position + 64) & !31;
        bits.bits.back_to(start);
        (bits.bits.left() > 18 && bits.take(21) == 0xbfff8).then_some(start / 8)
    }
}

fn show_band(band: &Band, picture: usize, plane: &mut Plane<u8>) {
    let rows = band.pictures[picture].chunks(band.stride);
    for (row, samples) in plane.samples.chunks_mut(plane.width).zip(rows) {
        for (to, &sample) in row.iter_mut().zip(samples) {
            *to = (i32::from(sample) + 128).clamp(0, 255) as u8;
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let data: Vec<_> = data.iter().map(|byte| byte.reverse_bits()).collect();
        let new = |data| Bits {
            bits: BitReader::new(data),
        };
        let mut bits = new(&data);
        let Some((frame, result)) = self.read_picture(&mut bits, timestamp)? else {
            if self.kind == Kind::Last
                && let Some(mut frame) = self.waiting.take()
            {
                frame.info.timestamp = timestamp;
                output.show(frame);
            }
            return Ok(());
        };
        output.show(frame);
        result?;
        if (self.version, self.kind) == (Version::Four, Kind::Intra)
            && let Some(start) = Decoder::find_next(&mut bits)
        {
            self.waiting = None;
            if let Some((frame, result)) = self.read_picture(&mut new(&data[start..]), None)? {
                self.waiting = Some(frame);
                result?;
            }
        }
        Ok(())
    }

    fn finish(&mut self, output: &mut Output) {
        if let Some(frame) = self.waiting.take() {
            output.show(frame);
        }
    }

    fn reset(&mut self) {
        *self = Decoder::new(self.version);
    }
}
