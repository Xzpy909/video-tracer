//! Reads the macroblocks of a picture, and works out their samples at once, because some
//! are predicted from what is next to them.

use std::sync::LazyLock;

use super::Version;
use super::headers::{Config, PictureHeader, Split, zero_to_two};
use super::predict::Source;
use super::tables::*;
use super::transform;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::idct::{self, Block};
use crate::motion::{self, Mode, Target};
use crate::mpeg4::tables as shared;
use crate::picture::{Lines, Picture};
use crate::scan::{HORIZONTAL, VERTICAL, ZIGZAG};
use crate::vc1::coefficients::{self, Table};
use crate::vc1::tables as vc1;
use crate::vlc::Vlc;

struct Codes {
    /// Version 1 has the codes of MPEG-4: for I pictures and for P pictures.
    patterns_1: [Vlc; 2],
    patterns_2: [Vlc; 2],
    patterns_luma: Vlc,
    /// The size of first coefficients in versions 1 and 2, for luma and for chroma.
    dc_sizes: [Vlc; 2],
    vectors: Vlc,
    /// All blocks together, from version 3 on.
    patterns_i: Vlc,
    patterns_p: [Vlc; 4],
    vector_pairs: [Vlc; 2],
    directions: Vlc,
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    let codes = |codes: &[(u32, u8, u16)]| Vlc::new(codes.iter().copied());
    // The codes are the same as in MPEG-4, but with ones and zeros exchanged.
    let inverted = |codes: &[(u32, u8, u16)]| {
        let invert =
            |&(code, length, size): &(u32, u8, u16)| (code ^ ((1 << length) - 1), length, size);
        Vlc::new(codes.iter().map(invert))
    };
    Codes {
        patterns_1: [codes(&shared::PATTERNS_I), codes(&shared::PATTERNS_P)],
        patterns_2: [codes(&PATTERNS_I_2), codes(&PATTERNS_P_2)],
        patterns_luma: codes(&shared::PATTERNS_LUMA),
        dc_sizes: [
            inverted(&shared::DC_SIZES_LUMA),
            inverted(&shared::DC_SIZES_CHROMA),
        ],
        vectors: codes(&shared::MOTION_CODES),
        patterns_i: Vlc::new(vc1::codes(&vc1::PATTERNS_I)),
        patterns_p: PATTERNS_P.each_ref().map(|list| Vlc::new(vc1::codes(list))),
        vector_pairs: MOTION.each_ref().map(|list| Vlc::new(vc1::codes(list))),
        directions: codes(&DIRECTIONS),
    }
});

/// What the next blocks need to know about one.
#[derive(Debug, Clone, Copy)]
struct Neighbor {
    /// Its first coefficient, with its final size.
    dc: i16,
    /// The quantised coefficients of the first column and of the first row. The first of
    /// each is not used.
    column: [i16; 8],
    row: [i16; 8],
    /// Whether it had any others.
    is_coded: bool,
}

impl Neighbor {
    /// What stands for blocks that are predicted from other pictures, or do not exist.
    const NONE: Neighbor = Neighbor {
        dc: 1024,
        column: [0; 8],
        row: [0; 8],
        is_coded: false,
    };
}

type Vector = [i32; 2];

/// What is known about the macroblocks of a picture so far.
#[derive(Debug, Clone, Default)]
pub struct Macroblocks {
    vectors: Vec<Vector>,
    neighbors: Vec<[Neighbor; 6]>,
    /// The quantiser of each one, or 0 if it is only a copy.
    pub quants: Vec<u8>,
}

/// Everything that is needed for one picture.
pub struct Reader<'a, 'b> {
    pub version: Version,
    pub config: Option<&'a Config>,
    pub header: &'a PictureHeader,
    pub size: [usize; 2],
    pub reference: Option<&'a Picture<u8>>,
    /// Has the samples of the last picture at the start, which are right for all
    /// macroblocks that are only copies.
    pub picture: &'a mut Picture<u8>,
    pub known: &'a mut Macroblocks,
    pub bits: &'a mut BitReader<'b>,
}

/// How to read a block, apart from where its values go.
#[derive(Clone, Copy)]
struct Way<'a> {
    table: &'a Table,
    /// The place of the first coefficient.
    first: usize,
    scan: &'a [u8],
    /// What is added to the zeros that belong to an escape code.
    more_zeros: usize,
    /// Each value is multiplied by the first number, and the other one added to its size.
    scale: [i32; 2],
}

/// The place of a macroblock.
#[derive(Clone, Copy)]
struct Place {
    column: usize,
    row: usize,
    index: usize,
    /// Whether nothing of the same slice is above.
    is_in_first_row: bool,
}

/// What blocks of intra macroblocks are predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Above,
}

impl Reader<'_, '_> {
    /// Reads all macroblocks. Returns how many there are before the first error.
    pub fn read(&mut self) -> (usize, Result<()>) {
        let [columns, rows] = self.size.map(|size| size.div_ceil(16));
        let count = columns * rows;
        self.known.vectors.clear();
        self.known.vectors.resize(count, [0; 2]);
        self.known.neighbors.clear();
        self.known.neighbors.resize(count, [Neighbor::NONE; 6]);
        self.known.quants.clear();
        self.known.quants.resize(count, 0);
        let mut state = SliceState {
            tables: self.header.tables.unwrap_or_default(),
            lengths: None,
            dc: [128; 3],
        };
        for index in 0..count {
            let (column, row) = (index % columns, index / columns);
            if column == 0 {
                state.dc = [128; 3];
            }
            let place = Place {
                column,
                row,
                index,
                is_in_first_row: row.is_multiple_of(self.header.rows_per_slice),
            };
            #[cfg(test)]
            super::random::start_macroblock(self.bits.position());
            let result = self.read_macroblock(place, &mut state);
            if let Err(error) = result.and_then(|()| self.bits.check()) {
                return (index, Err(error));
            }
        }
        (count, Ok(()))
    }

    fn read_macroblock(&mut self, place: Place, state: &mut SliceState) -> Result<()> {
        let is_copy = match self.header.copies.get(place.index) {
            Some(&is_copy) => is_copy,
            None => self.header.has_copies && self.bits.flag(),
        };
        if is_copy {
            return Ok(());
        }
        self.known.quants[place.index] = self.header.quant as u8;
        if self.version <= Version::V2 {
            return self.read_old_macroblock(place, state);
        }
        let mut blocks = if self.header.is_key {
            CODES.patterns_i.read(self.bits)?
        } else {
            CODES.patterns_p[self.header.patterns_table].read(self.bits)?
        };
        if blocks & PREDICTED != 0 {
            return self.read_predicted(place, blocks & 63, state);
        }
        if self.header.is_key {
            blocks = self.predict_pattern(place, blocks);
        }
        let predicts_all = self.bits.flag();
        let directions = match self.header.uses_samples {
            true => Some(CODES.directions.read(self.bits)?),
            false => None,
        };
        self.choose_tables(blocks, state);
        self.read_intra(place, blocks, predicts_all, directions, state)
    }

    /// Reads a macroblock of version 1 or 2.
    fn read_old_macroblock(&mut self, place: Place, state: &mut SliceState) -> Result<()> {
        let is_first = self.version == Version::V1;
        let set = match is_first {
            true => &CODES.patterns_1,
            false => &CODES.patterns_2,
        };
        let kind = set[usize::from(!self.header.is_key)].read(self.bits)?;
        // The codes are 0 to 3, and in P pictures more for intra macroblocks.
        let intra = if is_first { shared::INTRA } else { 4 };
        if kind & !(intra | 3) != 0 {
            return Err(Error::Invalid("there is no such kind of macroblock"));
        }
        let chroma = kind & 3;
        if self.header.is_key || kind & intra != 0 {
            let predicts_all = !is_first && self.bits.flag();
            let mut luma = CODES.patterns_luma.read(self.bits)?;
            if is_first && !self.header.is_key {
                luma ^= 15;
            }
            return self.read_intra(place, luma << 2 | chroma, predicts_all, None, state);
        }
        let mut luma = CODES.patterns_luma.read(self.bits)?;
        if is_first || chroma != 3 {
            luma ^= 15;
        }
        self.read_predicted(place, luma << 2 | chroma, state)
    }

    /// The bits for luma blocks tell whether something is different from the blocks next
    /// to it.
    fn predict_pattern(&mut self, place: Place, mut blocks: u16) -> u16 {
        for block in 0..4 {
            let near = |left, above| self.neighbor(place, block, left, above, 0).is_coded;
            let (left, corner, above) = (near(1, 0), near(1, 1), near(0, 1));
            let expected = if corner == above { left } else { above };
            blocks ^= u16::from(expected) << (5 - block);
            self.known.neighbors[place.index][block].is_coded = blocks >> (5 - block) & 1 != 0;
        }
        blocks
    }

    fn choose_tables(&mut self, blocks: u16, state: &mut SliceState) {
        if self.header.tables.is_none() && blocks != 0 {
            state.tables = [zero_to_two(self.bits); 2];
        }
    }

    /// The block that is this number of blocks to the left and above. Nothing above the
    /// row `top` of macroblocks is used.
    #[inline]
    fn neighbor(&self, at: Place, block: usize, left: usize, above: usize, top: usize) -> Neighbor {
        let columns = self.size[0].div_ceil(16);
        let find = || {
            if block >= 4 {
                let row = at.row.checked_sub(above).filter(|&row| row >= top)?;
                return Some((row * columns + at.column.checked_sub(left)?, block));
            }
            let x = (2 * at.column + (block & 1)).checked_sub(left)?;
            let y = (2 * at.row + (block >> 1)).checked_sub(above)?;
            let index = (y / 2 >= top).then_some(y / 2 * columns + x / 2)?;
            Some((index, 2 * (y & 1) + (x & 1)))
        };
        find().map_or(Neighbor::NONE, |(index, block)| {
            self.known.neighbors[index][block]
        })
    }

    fn scale_of_dc(&self, block: usize) -> i32 {
        let quant = self.header.quant as usize;
        match (self.version, block) {
            (Version::V1 | Version::V2, _) => 8,
            (_, 4..) => DC_SCALES_CHROMA[quant].into(),
            (Version::V3, _) => DC_SCALES_LUMA_3[quant].into(),
            _ => DC_SCALES_LUMA[quant].into(),
        }
    }

    /// Reads the difference for the first coefficient of a block.
    fn read_dc(&mut self, block: usize) -> Result<i32> {
        if self.version >= Version::V3 {
            let codes = coefficients::dc_codes(self.header.dc_table);
            let value = codes[usize::from(block >= 4)].read(self.bits)?;
            let size = match value == vc1::DC_ESCAPE.into() {
                true => self.bits.take(8) as i32,
                false if value == 0 => return Ok(0),
                false => value.into(),
            };
            return Ok(if self.bits.flag() { -size } else { size });
        }
        let size = CODES.dc_sizes[usize::from(block >= 4)]
            .read(self.bits)?
            .into();
        if size == 0 {
            return Ok(0);
        }
        let value = self.bits.take(size) as i32;
        if size > 8 {
            self.bits.marker()?;
        }
        // Without the highest bit it is negative.
        Ok(match value >> (size - 1) {
            0 => value + 1 - (1 << size),
            _ => value,
        })
    }

    /// Finds what the first coefficient of a block is like, and on which side.
    fn predict_dc(
        &self,
        at: Place,
        block: usize,
        scale: i32,
        directions: Option<u16>,
    ) -> (i32, Side) {
        let top = self.top(at);
        let near = |left, above| {
            let dc = i32::from(self.neighbor(at, block, left, above, top).dc);
            divide(dc + scale / 2, scale)
        };
        if let Some(directions) = directions {
            let side = match block {
                0 if directions & 1 != 0 => Side::Above,
                0 | 1 => Side::Left,
                2 => Side::Above,
                4.. if directions & 2 != 0 => Side::Above,
                4.. => Side::Left,
                _ => return self.choose_side(near(1, 0), near(1, 1), near(0, 1)),
            };
            let dc = match (block, side) {
                (1, _) => near(1, 0),
                (2, _) => near(0, 1),
                _ => self.mean_of_samples(at, block, side, scale),
            };
            return (dc, side);
        }
        self.choose_side(near(1, 0), near(1, 1), near(0, 1))
    }

    fn choose_side(&self, left: i32, corner: i32, above: i32) -> (i32, Side) {
        let (change, other) = ((left - corner).abs(), (corner - above).abs());
        // The first versions differ from the later ones and from MPEG-4 here.
        match change < other || change == other && self.version <= Version::V3 {
            true => (above, Side::Above),
            false => (left, Side::Left),
        }
    }

    /// Up to version 3, the first row of macroblocks that can be used here.
    fn top(&self, at: Place) -> usize {
        match self.version <= Version::V3 {
            true => at.row - at.row % self.header.rows_per_slice,
            false => 0,
        }
    }

    /// The mean of the block of samples on one side, like a first coefficient.
    fn mean_of_samples(&self, at: Place, block: usize, side: Side, scale: i32) -> i32 {
        let size = if block < 4 { 16 } else { 8 };
        let is_inside = match side {
            Side::Left => at.column > 0,
            Side::Above => at.row > 0,
        };
        if !is_inside {
            return (1024 + scale / 2) / scale;
        }
        let (x, y) = match side {
            Side::Left => (at.column * size - 8, at.row * size),
            Side::Above => (at.column * size, at.row * size - 8),
        };
        let plane = &self.picture.planes[block.saturating_sub(3)];
        let rows = plane.samples[y * plane.width..].chunks(plane.width).take(8);
        let samples = rows.flat_map(|row| &row[x..x + 8]);
        let sum: i32 = samples.map(|&sample| i32::from(sample)).sum();
        (sum + 4 * scale) / (8 * scale)
    }

    fn read_intra(
        &mut self,
        at: Place,
        blocks: u16,
        predicts_all: bool,
        directions: Option<u16>,
        state: &mut SliceState,
    ) -> Result<()> {
        for block in 0..6 {
            let scale = self.scale_of_dc(block);
            let mut dc = self.read_dc(block)?;
            let mut side = Side::Left;
            if self.version == Version::V1 {
                let last = &mut state.dc[block.saturating_sub(3)];
                *last = (*last + dc).clamp(-4096, 4095);
                dc = *last;
            } else {
                let expected;
                (expected, side) = self.predict_dc(at, block, scale, directions);
                dc += expected;
            }
            let mut own = Neighbor {
                dc: (dc * scale) as i16,
                is_coded: self.known.neighbors[at.index][block].is_coded,
                ..Neighbor::NONE
            };
            #[cfg(test)]
            super::random::check_dc(dc, scale)?;
            if directions.is_some() {
                dc = dc.max(0);
            }
            let mut values = [0; 64];
            if blocks >> (5 - block) & 1 != 0 {
                let scan = match (self.version <= Version::V3, predicts_all, side) {
                    (true, false, _) => &ZIGZAG,
                    (true, true, Side::Left) => &VERTICAL,
                    (true, true, Side::Above) => &HORIZONTAL,
                    (false, false, _) => &vc1::SCANS[1],
                    (false, true, Side::Left) => &vc1::SCANS[3],
                    (false, true, Side::Above) => &vc1::SCANS[2],
                };
                let set = usize::from(block >= 4);
                let way = Way {
                    table: coefficients::table(COEFFICIENTS[set][state.tables[set]]),
                    first: 1,
                    scan,
                    more_zeros: usize::from(self.version >= Version::Wmv1),
                    scale: [1, 0],
                };
                self.read_coefficients(way, state, &mut values)?;
            }
            if predicts_all {
                let top = self.top(at);
                for i in 1..8 {
                    let (at, value) = match side {
                        Side::Left => (8 * i, self.neighbor(at, block, 1, 0, top).column[i]),
                        Side::Above => (i, self.neighbor(at, block, 0, 1, top).row[i]),
                    };
                    values[at] = value.wrapping_add(values[at]);
                }
            }
            for i in 1..8 {
                own.column[i] = values[8 * i];
                own.row[i] = values[i];
            }
            self.known.neighbors[at.index][block] = own;
            let [factor, more] = self.scale();
            for value in values[1..].iter_mut().filter(|value| **value != 0) {
                let level = i32::from(*value);
                *value = (level * factor + level.signum() * more) as i16;
            }
            values[0] = (dc * scale) as i16;
            #[cfg(test)]
            super::random::check_block(&values, self.version)?;
            self.transform()(&mut values);
            let (samples, stride) = self.samples(at, block);
            idct::put(&values, samples, stride);
        }
        Ok(())
    }

    /// How values become coefficients.
    fn scale(&self) -> [i32; 2] {
        [2 * self.header.quant, (self.header.quant - 1) | 1]
    }

    fn transform(&self) -> idct::Transform {
        match self.version == Version::Wmv2 {
            true => transform::whole,
            false => idct::simple,
        }
    }

    /// The samples of the picture from a block on.
    fn samples(&mut self, at: Place, block: usize) -> (&mut [u8], usize) {
        let (x, y) = match block {
            0..4 => (
                16 * at.column + 8 * (block & 1),
                16 * at.row + 8 * (block >> 1),
            ),
            _ => (8 * at.column, 8 * at.row),
        };
        let plane = &mut self.picture.planes[block.saturating_sub(3)];
        (&mut plane.samples[y * plane.width + x..], plane.width)
    }

    /// Reads a macroblock that is predicted from the last picture.
    fn read_predicted(&mut self, at: Place, blocks: u16, state: &mut SliceState) -> Result<()> {
        let mut vector;
        let mut split = Some(Split::None);
        let mut has_quarter = false;
        if self.version == Version::Wmv2 {
            vector = self.predict_vector(at, true);
            self.choose_tables(blocks, state);
            split = self.header.split;
            if split.is_none() && blocks != 0 && !self.bits.flag() {
                split = Some(Split::read(self.bits));
            }
        } else {
            if self.version == Version::Wmv1 {
                self.choose_tables(blocks, state);
            }
            vector = self.predict_vector(at, false);
        }
        self.read_vector(&mut vector)?;
        if self.header.has_long_filter && (vector[0] | vector[1]) & 1 != 0 {
            has_quarter = self.bits.flag();
        }
        self.known.vectors[at.index] = vector;
        self.predict_samples(at, vector, has_quarter);

        let way = Way {
            table: coefficients::table(COEFFICIENTS[1][state.tables[1]]),
            first: 0,
            scan: match self.version <= Version::V3 {
                true => &ZIGZAG,
                false => &vc1::SCANS[0],
            },
            more_zeros: usize::from(self.version != Version::V2),
            scale: self.scale(),
        };
        for block in (0..6).filter(|block| blocks >> (5 - block) & 1 != 0) {
            let split = match split {
                Some(split) => split,
                None => Split::read(self.bits),
            };
            let mut values = [0; 64];
            if split == Split::None {
                self.read_coefficients(way, state, &mut values)?;
                #[cfg(test)]
                super::random::check_block(&values, self.version)?;
                self.transform()(&mut values);
            } else {
                self.read_halves(way, split, state, &mut values)?;
            }
            let (samples, stride) = self.samples(at, block);
            idct::add(&values, samples, stride);
        }
        Ok(())
    }

    /// Reads the halves of a block of WMV2, each with its own transform.
    fn read_halves(
        &mut self,
        way: Way,
        split: Split,
        state: &mut SliceState,
        values: &mut Block,
    ) -> Result<()> {
        let halves = [[false, true], [true, true], [true, false]][zero_to_two(self.bits)];
        for (half, _) in halves.iter().enumerate().filter(|(_, is_coded)| **is_coded) {
            let mut part = [0; 64];
            let (scan, (width, height), start) = match split {
                Split::Rows => (&vc1::SCAN_ROWS_MAIN, (8, 4), 32 * half),
                _ => (&vc1::SCAN_COLUMNS_MAIN, (4, 8), 4 * half),
            };
            self.read_coefficients(Way { scan, ..way }, state, &mut part)?;
            #[cfg(test)]
            super::random::check_block(&part, Version::V1)?;
            crate::vc1::transform::early(&mut part, width, height);
            for y in 0..height {
                values[start + 8 * y..][..width].copy_from_slice(&part[8 * y..][..width]);
            }
        }
        Ok(())
    }

    fn predict_vector(&mut self, at: Place, can_choose: bool) -> Vector {
        let columns = self.size[0].div_ceil(16);
        let vectors = &self.known.vectors;
        let left = match at.column {
            0 => [0; 2],
            _ => vectors[at.index - 1],
        };
        if at.is_in_first_row {
            return left;
        }
        let above = vectors[at.index - columns];
        let corner = match at.column + 1 < columns {
            true => vectors[at.index - columns + 1],
            false => [0; 2],
        };
        let can_choose = can_choose
            && at.column > 0
            && !self.header.has_long_filter
            && self.config.is_some_and(|config| config.can_choose_vectors);
        if can_choose && [0, 1].iter().any(|&i| (left[i] - above[i]).abs() >= 8) {
            return if self.bits.flag() { above } else { left };
        }
        [0, 1].map(|i| {
            let [a, b, c] = [left[i], above[i], corner[i]];
            a.min(b).max(a.max(b).min(c))
        })
    }

    /// Reads how a vector differs from what is expected.
    fn read_vector(&mut self, vector: &mut Vector) -> Result<()> {
        let mut change = [0; 2];
        if self.version <= Version::V2 {
            for value in &mut change {
                let size = i32::from(CODES.vectors.read(self.bits)?);
                let is_negative = size > 0 && self.bits.flag();
                *value = if is_negative { -size } else { size };
            }
        } else {
            let mut pair = CODES.vector_pairs[self.header.motion_table].read(self.bits)?;
            if pair == ESCAPE_MOTION {
                pair = self.bits.take(12) as u16;
            }
            change = [i32::from(pair >> 6) - 32, i32::from(pair & 63) - 32];
        }
        for (value, change) in vector.iter_mut().zip(change) {
            // It stays between -63 and 63, but not every vector has only one way.
            *value += change;
            *value -= 64 * (i32::from(*value >= 64) - i32::from(*value <= -64));
        }
        Ok(())
    }

    fn predict_samples(&mut self, at: Place, vector: Vector, has_quarter: bool) {
        let Some(reference) = self.reference else {
            return;
        };
        let mode = match self.header.rounds_down {
            true => Mode::PutDown,
            false => Mode::Put,
        };
        if self.header.has_long_filter {
            let source = Source {
                reference,
                size: self.size,
                column: at.column,
                row: at.row,
                vector,
                has_quarter,
            };
            let (samples, stride) = self.samples(at, 0);
            source.predict_luma(samples, stride);
            for plane in 1..3 {
                let (samples, stride) = self.samples(at, 3 + plane);
                source.predict_chroma(plane, samples, stride, mode);
            }
            return;
        }
        for (plane, size) in [16, 8, 8].into_iter().enumerate() {
            let vector = match plane {
                0 => vector,
                // Halves of a value between two are rounded to odd ones.
                _ => vector.map(|value| value >> 1 | value & 1),
            };
            let (samples, stride) = self.samples(at, if plane == 0 { 0 } else { 3 + plane });
            let target = Target {
                samples,
                stride,
                width: size,
                height: size,
            };
            let x = (2 * size * at.column) as i32 + vector[0];
            let y = (2 * size * at.row) as i32 + vector[1];
            let view = reference.planes[plane].view(Lines::All);
            motion::predict(target, view, x, y, mode);
        }
    }

    /// Reads coefficients up to the last one of a block.
    fn read_coefficients(
        &mut self,
        way: Way,
        state: &mut SliceState,
        values: &mut Block,
    ) -> Result<()> {
        let mut at = way.first;
        let [factor, more] = way.scale;
        loop {
            let (is_last, zeros, level, is_free) = match way.table.read(self.bits)? {
                Some((is_last, zeros, size)) => (is_last, zeros, self.with_sign(size), false),
                None => self.read_escaped(way, state)?,
            };
            at += zeros;
            let Some(&place) = way.scan.get(at) else {
                // Some encoders write a coefficient behind the last place.
                let is_known = is_last && at == 64 && level == -1;
                // FFmpeg warns about it.
                #[cfg(test)]
                let is_known = is_known && !super::random::is_strict();
                if is_known {
                    return Ok(());
                }
                return Err(Error::Invalid("a block has too many coefficients"));
            };
            // FFmpeg makes a small value of 0, which can only be there in one way.
            let sign = if is_free && level == 0 {
                -1
            } else {
                level.signum()
            };
            values[usize::from(place)] = (level * factor + sign * more) as i16;
            at += 1;
            if is_last {
                return Ok(());
            }
        }
    }

    fn with_sign(&mut self, size: usize) -> i32 {
        match self.bits.flag() {
            true => -(size as i32),
            false => size as i32,
        }
    }

    /// Reads a coefficient after an escape code. Tells also whether it was written without
    /// any other code.
    fn read_escaped(
        &mut self,
        way: Way,
        state: &mut SliceState,
    ) -> Result<(bool, usize, i32, bool)> {
        let kind = match self.version == Version::V1 {
            true => 2,
            false if self.bits.flag() => 0,
            false => 2 - self.bits.take(1),
        };
        if kind < 2 {
            let no_code = Error::Invalid("a coefficient has two escape codes");
            let (is_last, mut zeros, mut size) = way.table.read(self.bits)?.ok_or(no_code)?;
            match kind {
                0 => size += usize::from(way.table.largest[usize::from(is_last)][zeros]),
                _ => {
                    zeros += usize::from(way.table.longest[usize::from(is_last)][size]);
                    zeros += way.more_zeros;
                }
            }
            return Ok((is_last, zeros, self.with_sign(size), false));
        }
        let is_last = self.bits.flag();
        if self.version <= Version::V3 {
            let zeros = self.bits.take(6) as usize;
            return Ok((is_last, zeros, self.bits.take_signed(8), true));
        }
        // How many bits there are is told only once for a picture.
        let (for_zeros, for_size) = match state.lengths {
            Some(lengths) => lengths,
            None => {
                let for_size = if self.header.quant < 8 {
                    match self.bits.take(3) {
                        0 => 8 + self.bits.take(1),
                        length => length,
                    }
                } else {
                    2 + (0..6).take_while(|_| !self.bits.flag()).count() as u32
                };
                *state.lengths.insert((3 + self.bits.take(2), for_size))
            }
        };
        let zeros = self.bits.take(for_zeros) as usize;
        let is_negative = self.bits.flag();
        let size = self.bits.take(for_size) as i32;
        Ok((is_last, zeros, if is_negative { -size } else { size }, true))
    }
}

/// What changes from macroblock to macroblock.
struct SliceState {
    /// Which codes the coefficients have.
    tables: [usize; 2],
    /// How many bits there are for zeros and for values without a code, once it is known.
    lengths: Option<(u32, u32)>,
    /// In version 1, the first coefficients of the last block of each plane.
    dc: [i32; 3],
}

/// Not a real division: negative values are rounded down, and those that need no rounding
/// become one less, unless the scale is a power of two.
fn divide(value: i32, scale: i32) -> i32 {
    let inverse = i64::from(u32::MAX) / i64::from(scale) + 1;
    ((i64::from(value) * inverse) >> 32) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_of_negative_values() {
        assert_eq!([9, 10, 14].map(|value| divide(value, 10)), [0, 1, 1]);
        assert_eq!(
            [-1, -9, -10, -11].map(|value| divide(value, 10)),
            [-1, -1, -2, -2]
        );
        assert_eq!([-1, -8, -9].map(|value| divide(value, 8)), [-1, -1, -2]);
    }
}
