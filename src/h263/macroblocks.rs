//! Reads the macroblocks of a picture. What they look like is worked out later.

use std::sync::LazyLock;

use super::headers::{Kind, Levels, Options, Pair, PictureHeader, SliceHeader, VectorCodes};
use super::tables::*;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::mpeg4::macroblocks::{
    Coefficient, Coefficients, Macroblock, Motion, Vector, scale_level, split,
};
use crate::mpeg4::tables as shared;
use crate::scan::{HORIZONTAL, VERTICAL, ZIGZAG};
use crate::vlc::Vlc;

struct Codes {
    /// `mcbpc` for I pictures and P pictures.
    patterns: [Vlc; 2],
    patterns_luma: Vlc,
    types_b: Vlc,
    patterns_chroma_b: Vlc,
    vectors: Vlc,
    inter: Coefficients,
    intra: Coefficients,
    /// How much the first coefficient of blocks changes in RealVideo 1, for Y, and for Cb and
    /// Cr.
    means: [Vlc; 2],
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    let codes = |codes: &[(u32, u8, u16)]| Vlc::new(codes.iter().copied());
    Codes {
        patterns: [codes(&shared::PATTERNS_I), codes(&shared::PATTERNS_P)],
        patterns_luma: codes(&shared::PATTERNS_LUMA),
        types_b: codes(&TYPES_B),
        patterns_chroma_b: codes(&PATTERNS_CHROMA_B),
        vectors: codes(&shared::MOTION_CODES),
        inter: Coefficients::new(&shared::COEFFICIENTS_INTER),
        intra: Coefficients::new(&COEFFICIENTS_INTRA),
        means: [false, true].map(|is_chroma| Vlc::new(mean_codes(is_chroma))),
    }
});

/// The first coefficient of a block that others cannot be predicted from.
const NO_DC: i16 = 1024;

/// What neighbors need to know about an intra block (Annex I).
#[derive(Debug, Clone, Copy)]
struct Neighbor {
    /// Its first coefficient, with its final size.
    dc: i16,
    /// The quantised coefficients of the first column and of the first row. The first of
    /// each is not used.
    column: [i16; 8],
    row: [i16; 8],
}

impl Neighbor {
    const NONE: Neighbor = Neighbor {
        dc: NO_DC,
        column: [0; 8],
        row: [0; 8],
    };
}

/// Which way the blocks of an intra macroblock are predicted (Annex I).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// Only the first coefficient, from both sides.
    Both,
    Left,
    Above,
}

/// All macroblocks of a picture, and memory for reading them.
#[derive(Debug, Default)]
pub struct Macroblocks {
    pub all: Vec<Macroblock>,
    pub coefficients: Vec<Coefficient>,
    /// The quantiser of each one, or 0 if it is only a copy.
    pub quants: Vec<u8>,
    /// The vectors that others are predicted from, for both directions.
    vectors: Vec<[[Vector; 4]; 2]>,
    neighbors: Vec<[Neighbor; 6]>,
}

impl Macroblocks {
    /// Reads a picture. Returns the first error. Macroblocks after it can still be there,
    /// because decoding goes on with the next slice.
    pub fn read(
        &mut self,
        bits: BitReader,
        options: &Options,
        header: &PictureHeader,
        next: Option<&[Macroblock]>,
    ) -> Result<()> {
        self.start(options);
        self.reader(bits, options, header, next).read_picture()
    }

    /// Forgets the last picture.
    pub fn start(&mut self, options: &Options) {
        let count = options.macroblocks();
        self.all.clear();
        self.all.resize(count, Macroblock::MISSING);
        self.coefficients.clear();
        self.quants.clear();
        self.quants.resize(count, 0);
        self.vectors.clear();
        self.vectors.resize(count, Default::default());
        self.neighbors.clear();
        if options.predicts_intra {
            self.neighbors.resize(count, [Neighbor::NONE; 6]);
        }
    }

    fn reader<'a>(
        &'a mut self,
        bits: BitReader<'a>,
        options: &'a Options,
        header: &'a PictureHeader,
        next: Option<&'a [Macroblock]>,
    ) -> Reader<'a> {
        Reader {
            codes: &CODES,
            options,
            header,
            next,
            columns: options.columns(),
            bits,
            out: self,
            first: header.first,
            quant: header.quant as i32,
            means: None,
        }
    }

    /// Reads a slice of RealVideo. Returns the number of the macroblock after it, and whether
    /// it went on into the next slice.
    pub fn read_real(
        &mut self,
        slice: &RealSlice,
        options: &Options,
        next: Option<&[Macroblock]>,
    ) -> Result<(usize, bool)> {
        let mut reader = self.reader(slice.bits.clone(), options, &slice.header, next);
        reader.means = slice.means.map(|means| means.map(|mean| (mean, true)));
        if !slice.is_apart {
            reader.first = 0;
        }
        reader.read_real_slice(slice)
    }
}

/// A slice of RealVideo, whose header has been read.
pub struct RealSlice<'a> {
    pub header: PictureHeader,
    /// The slice, and the next one too.
    pub bits: BitReader<'a>,
    /// Where the next one starts in them.
    pub end: usize,
    /// How many macroblocks there are at most.
    pub count: usize,
    /// Nothing is predicted from macroblocks in other slices.
    pub is_apart: bool,
    /// The first coefficients for Y, Cb and Cr. Each block only has the difference from the
    /// last one then.
    pub means: Option<[u8; 3]>,
}

struct Reader<'a> {
    codes: &'static Codes,
    options: &'a Options,
    header: &'a PictureHeader,
    /// For B pictures, the macroblocks of the next picture.
    next: Option<&'a [Macroblock]>,
    columns: usize,
    bits: BitReader<'a>,
    out: &'a mut Macroblocks,
    /// The number of the first macroblock of the slice.
    first: usize,
    quant: i32,
    /// See [`RealSlice::means`]. The flag tells that the next block is the first one.
    means: Option<[(u8, bool); 3]>,
}

/// How much `dquant` changes the quantiser.
const QUANT_CHANGES: [i32; 4] = [-1, -2, 1, 2];

impl Reader<'_> {
    fn read_picture(&mut self) -> Result<()> {
        let mut result = Ok(());
        loop {
            let start = self.bits.clone();
            let read = self.read_slice();
            if read == Ok(self.out.all.len()) {
                return result;
            }
            if self.options.is_undivided {
                return read.and(Err(Error::UnexpectedEnd));
            }
            let header = match SliceHeader::read(&mut self.bits, self.options) {
                Ok(header) if read.is_ok() => Some(header),
                // The next one can be anywhere after the start of this one.
                _ => {
                    self.bits = start;
                    result = result.and(read.map(drop));
                    self.find_slice()
                }
            };
            let Some(header) = header else {
                return result.and(Err(Error::UnexpectedEnd));
            };
            self.first = header.first;
            self.quant = header.quant as i32;
        }
    }

    fn find_slice(&mut self) -> Option<SliceHeader> {
        self.bits.align();
        while self.bits.left() > 27 {
            if self.bits.peek(16) == 0 {
                let mut bits = self.bits.clone();
                if let Ok(header) = SliceHeader::read(&mut bits, self.options) {
                    self.bits = bits;
                    return Some(header);
                }
            }
            self.bits.skip(8);
        }
        None
    }

    fn read_real_slice(&mut self, slice: &RealSlice) -> Result<(usize, bool)> {
        let first = slice.header.first;
        let (mut end, all) = (slice.end, self.bits.position() + self.bits.left());
        let mut is_longer = false;
        for index in first..first + slice.count {
            let macroblock = self.read_macroblock(index)?;
            self.bits.check()?;
            let position = self.bits.position();
            if position > end {
                // The data was only divided for the network.
                (end, is_longer) = (all, true);
            }
            let more = end.saturating_sub(position).min(16) as u32;
            let is_last = self.bits.peek(more) == 0;
            self.out.all[index] = macroblock;
            if is_last {
                return Ok((index + 1, is_longer));
            }
        }
        Ok((first + slice.count, is_longer))
    }

    fn read_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        match self.header.kind {
            Kind::I => self.read_i_macroblock(index),
            Kind::P => self.read_p_macroblock(index),
            Kind::B => self.read_b_macroblock(index),
        }
    }

    /// Reads macroblocks up to the end of the slice or of the picture. Returns the number of
    /// the next one.
    fn read_slice(&mut self) -> Result<usize> {
        for index in self.first..self.out.all.len() {
            let macroblock = self.read_macroblock(index);
            let macroblock = macroblock.and_then(|m| self.bits.check().map(|()| m));
            if macroblock.is_err() {
                self.out.vectors[index] = Default::default();
            }
            self.out.all[index] = macroblock?;
            // No code has so many zeros. Fewer can only be at the end of everything.
            if self.bits.peek(16) == 0 {
                return Ok(index + 1);
            }
        }
        Ok(self.out.all.len())
    }

    /// Whether there is no row of the same slice above this macroblock.
    fn is_in_first_row(&self, index: usize) -> bool {
        index < self.first + self.columns
    }

    fn change_quant(&mut self) {
        self.quant = if !self.options.has_modified_quant {
            self.quant + QUANT_CHANGES[self.bits.take(2) as usize]
        } else if self.bits.flag() {
            QUANT_STEPS[self.bits.take(1) as usize][self.quant as usize].into()
        } else {
            self.bits.take(5) as i32
        };
        self.quant = self.quant.clamp(1, 31);
    }

    fn quant_of(&self, block: usize) -> i32 {
        match block >= 4 && self.options.has_modified_quant {
            true => QUANTS_CHROMA[self.quant as usize].into(),
            false => self.quant,
        }
    }

    fn start_macroblock(&self, motion: Motion) -> Macroblock {
        Macroblock {
            first_coefficient: self.out.coefficients.len() as u32,
            ..Macroblock::predicted(motion, [0; 2])
        }
    }

    fn read_i_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        loop {
            let pattern = self.codes.patterns[0].read(&mut self.bits)?;
            if pattern != shared::STUFFING {
                return self.read_intra(index, pattern & 3, pattern & shared::QUANT != 0);
            }
            self.bits.check()?;
        }
    }

    /// Reads an intra macroblock after its type.
    fn read_intra(&mut self, index: usize, chroma: u16, has_quant: bool) -> Result<Macroblock> {
        let mut direction = Direction::Both;
        if self.options.predicts_intra && self.bits.flag() {
            direction = match self.bits.flag() {
                true => Direction::Left,
                false => Direction::Above,
            };
        }
        let (other_blocks, mut other_vectors) = self.read_pair()?;
        other_vectors += u32::from(self.header.pair != Pair::None);
        let blocks = self.codes.patterns_luma.read(&mut self.bits)? << 2 | chroma;
        if has_quant {
            self.change_quant();
        }
        self.out.quants[index] = self.quant as u8;
        self.skip_vectors(other_vectors)?;
        let mut macroblock = self.start_macroblock(Motion::Intra);
        for block in 0..6 {
            let is_coded = blocks >> (5 - block) & 1 != 0;
            macroblock.counts[block] = match self.options.predicts_intra {
                true => self.read_predicted_block(index, block, direction, is_coded)?,
                false => self.read_intra_block(block, is_coded)?,
            };
        }
        self.skip_blocks(other_blocks)?;
        Ok(macroblock)
    }

    /// Reads which blocks and how many vectors there are for a B picture that comes together
    /// with this one.
    fn read_pair(&mut self) -> Result<(u32, u32)> {
        let (has_blocks, has_vectors) = match self.header.pair {
            Pair::None => (false, false),
            Pair::Simple => {
                let has_vectors = self.bits.flag();
                (has_vectors && self.bits.flag(), has_vectors)
            }
            Pair::Intel if self.bits.flag() => {
                let has_blocks = self.bits.flag();
                (has_blocks, !has_blocks || !self.bits.flag())
            }
            Pair::Intel => (false, false),
            Pair::Improved => {
                let ones = (0..5).take_while(|_| self.bits.flag()).count();
                (ones % 2 > 0, matches!(ones, 2 | 3))
            }
        };
        let blocks = if has_blocks { self.bits.take(6) } else { 0 };
        Ok((blocks, has_vectors.into()))
    }

    fn skip_vectors(&mut self, count: u32) -> Result<()> {
        for _ in 0..count {
            self.read_vector([0; 2])?;
        }
        Ok(())
    }

    /// Reads blocks for a B picture that is not decoded.
    fn skip_blocks(&mut self, blocks: u32) -> Result<()> {
        let end = self.out.coefficients.len();
        for block in (0..6).filter(|block| blocks >> (5 - block) & 1 != 0) {
            self.read_inter_block(block)?;
        }
        self.out.coefficients.truncate(end);
        Ok(())
    }

    /// Reads a block in the usual way. Returns the number of coefficients.
    fn read_intra_block(&mut self, block: usize, is_coded: bool) -> Result<u8> {
        let start = self.out.coefficients.len();
        let dc = match &mut self.means {
            Some(means) => {
                let (mean, is_first) = &mut means[block.saturating_sub(3)];
                if !std::mem::take(is_first) {
                    let codes = &self.codes.means[usize::from(block > 3)];
                    *mean = mean.wrapping_add(codes.read(&mut self.bits)? as u8);
                }
                (*mean).into()
            }
            None => match self.bits.take(8) {
                255 => 128,
                dc => dc,
            },
        };
        let quant = self.quant_of(block);
        let out = &mut self.out.coefficients;
        out.push((0, 8 * dc as i16));
        if is_coded {
            let codes = &self.codes.inter;
            let levels = self.options.levels;
            read_coefficients(&mut self.bits, codes, levels, &ZIGZAG, 1, |at, level| {
                out.push((at, scaled(level, quant)));
            })?;
        }
        Ok((self.out.coefficients.len() - start) as u8)
    }

    /// Reads a block that is predicted from its neighbors, as in Annex I.
    fn read_predicted_block(
        &mut self,
        index: usize,
        block: usize,
        direction: Direction,
        is_coded: bool,
    ) -> Result<u8> {
        let mut levels = [0i16; 64];
        if is_coded {
            let scan = match direction {
                Direction::Both => &ZIGZAG,
                Direction::Left => &VERTICAL,
                Direction::Above => &HORIZONTAL,
            };
            let codes = &self.codes.intra;
            read_coefficients(
                &mut self.bits,
                codes,
                Levels::Usual,
                scan,
                0,
                |at, level| {
                    levels[usize::from(at)] = level as i16;
                },
            )?;
        }
        let [left, above] = self.neighbors(index, block);
        let dc = match direction {
            Direction::Both if left.dc == NO_DC => above.dc,
            Direction::Both if above.dc == NO_DC => left.dc,
            Direction::Both => (left.dc + above.dc) >> 1,
            Direction::Left => left.dc,
            Direction::Above => above.dc,
        };
        for i in 1..8 {
            let (at, value) = match direction {
                Direction::Both => break,
                Direction::Left => (8 * i, left.column[i]),
                Direction::Above => (i, above.row[i]),
            };
            levels[at] = (i32::from(levels[at]) + i32::from(value)).clamp(-2048, 2047) as i16;
        }
        let scale = 2 * self.quant_of(block);
        let dc = i32::from(levels[0]) * scale + i32::from(dc);
        // Always odd, so that the transform gives the same everywhere.
        let dc = (dc.clamp(0, 2046) | 1) as i16;
        let mut neighbor = Neighbor { dc, ..*left };
        for i in 1..8 {
            neighbor.column[i] = levels[8 * i];
            neighbor.row[i] = levels[i];
        }
        self.out.neighbors[index][block] = neighbor;

        let out = &mut self.out.coefficients;
        let start = out.len();
        out.push((0, dc));
        for (at, &level) in levels.iter().enumerate().skip(1) {
            if level != 0 {
                let value = i32::from(level) * scale;
                out.push((at as u8, value.clamp(-2048, 2047) as i16));
            }
        }
        Ok((out.len() - start) as u8)
    }

    /// The blocks to the left of a block and above it, if they are in the same slice.
    fn neighbors(&self, index: usize, block: usize) -> [&Neighbor; 2] {
        const NONE: &Neighbor = &Neighbor::NONE;
        let own = |block: usize| &self.out.neighbors[index][block];
        let left = |block: usize| {
            let is_inside = !index.is_multiple_of(self.columns) && index != self.first;
            match is_inside {
                true => &self.out.neighbors[index - 1][block],
                false => NONE,
            }
        };
        let above = |block: usize| match self.is_in_first_row(index) {
            true => NONE,
            false => &self.out.neighbors[index - self.columns][block],
        };
        match block {
            0 => [left(1), above(2)],
            1 => [own(0), above(3)],
            2 => [left(3), own(0)],
            3 => [own(2), own(1)],
            _ => [left(block), above(block)],
        }
    }

    /// Reads a block of a macroblock that is predicted from other pictures.
    fn read_inter_block(&mut self, block: usize) -> Result<u8> {
        let quant = self.quant_of(block);
        let start = self.out.coefficients.len();
        let position = self.bits.position();
        let out = &mut self.out.coefficients;
        let codes = &self.codes.inter;
        let levels = self.options.levels;
        let read = read_coefficients(&mut self.bits, codes, levels, &ZIGZAG, 0, |at, level| {
            out.push((at, scaled(level, quant)));
        });
        if read.is_err() && self.options.has_alternative_codes {
            // Too many coefficients are the sign of the other codes.
            out.truncate(start);
            self.bits.back_to(position);
            let codes = &self.codes.intra;
            read_coefficients(&mut self.bits, codes, levels, &ZIGZAG, 0, |at, level| {
                out.push((at, scaled(level, quant)));
            })?;
        } else {
            read?;
        }
        Ok((self.out.coefficients.len() - start) as u8)
    }

    fn read_inter_blocks(&mut self, macroblock: &mut Macroblock, blocks: u16) -> Result<()> {
        macroblock.first_coefficient = self.out.coefficients.len() as u32;
        for block in 0..6 {
            if blocks >> (5 - block) & 1 != 0 {
                macroblock.counts[block] = self.read_inter_block(block)?;
            }
        }
        Ok(())
    }

    /// Reads which blocks have coefficients if it is no intra macroblock.
    fn read_blocks(&mut self, chroma: u16) -> Result<u16> {
        let luma = self.codes.patterns_luma.read(&mut self.bits)?;
        let is_same = self.options.has_alternative_codes && chroma == 3;
        Ok(if is_same { luma } else { luma ^ 15 } << 2 | chroma)
    }

    fn read_p_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        let pattern = loop {
            if self.bits.flag() {
                return Ok(self.start_macroblock(Motion::Skipped));
            }
            let pattern = self.codes.patterns[1].read(&mut self.bits)?;
            if pattern != shared::STUFFING {
                break pattern;
            }
            self.bits.check()?;
        };
        let has_quant = pattern & shared::QUANT != 0;
        if pattern & shared::INTRA != 0 {
            return self.read_intra(index, pattern & 3, has_quant);
        }
        let (other_blocks, other_vectors) = self.read_pair()?;
        let blocks = self.read_blocks(pattern & 3)?;
        if has_quant {
            self.change_quant();
        }
        self.out.quants[index] = self.quant as u8;
        let mut macroblock;
        if pattern & shared::FOUR == 0 {
            let vector = self.read_vector(self.predict_vector(index, 0, 0))?;
            self.out.vectors[index][0] = [vector; 4];
            macroblock = Macroblock::predicted(Motion::Whole, vector);
        } else {
            for quarter in 0..4 {
                let vector = self.read_vector(self.predict_vector(index, 0, quarter))?;
                self.out.vectors[index][0][quarter] = vector;
            }
            macroblock = Macroblock::predicted(Motion::Quarters, [0; 2]);
            macroblock.vectors[0] = self.out.vectors[index][0];
        }
        self.skip_vectors(other_vectors)?;
        self.read_inter_blocks(&mut macroblock, blocks)?;
        self.skip_blocks(other_blocks)?;
        Ok(macroblock)
    }

    /// Predicts a vector from those to the left, above, and above to the right.
    fn predict_vector(&self, index: usize, direction: usize, quarter: usize) -> Vector {
        let own = |quarter: usize| self.out.vectors[index][direction][quarter];
        let is_first_column = index.is_multiple_of(self.columns);
        let left = |quarter: usize| match is_first_column || index == self.first {
            true => [0; 2],
            false => self.out.vectors[index - 1][direction][quarter],
        };
        let is_in_first_row = self.is_in_first_row(index);
        let is_last_column = (index + 1).is_multiple_of(self.columns);
        let above = |quarter: usize| self.out.vectors[index - self.columns][direction][quarter];
        let above_right = || match is_last_column {
            true => [0; 2],
            false => self.out.vectors[index + 1 - self.columns][direction][2],
        };
        let near = match quarter {
            // The left one counts alone.
            0 if is_in_first_row => return left(1),
            1 if is_in_first_row => return own(0),
            0 => [left(1), above(2), above_right()],
            1 => [own(0), above(3), above_right()],
            2 => [left(3), own(0), own(1)],
            _ => [own(2), own(0), own(1)],
        };
        [0, 1].map(|axis| {
            let [a, b, c] = near.map(|vector| vector[axis]);
            a.min(b).max(a.max(b).min(c))
        })
    }

    fn read_vector(&mut self, near: Vector) -> Result<Vector> {
        if self.options.vector_codes != VectorCodes::Reversible {
            return Ok([
                self.read_vector_part(near[0])?,
                self.read_vector_part(near[1])?,
            ]);
        }
        let mut vector = near;
        for part in &mut vector {
            *part = part.wrapping_add(self.read_reversible()?);
        }
        if [0, 1].map(|axis| vector[axis].wrapping_sub(near[axis])) == [1, 1] {
            // Otherwise there could be too many zeros.
            self.bits.skip(1);
        }
        Ok(vector)
    }

    fn read_vector_part(&mut self, near: i16) -> Result<i16> {
        let value = self.codes.vectors.read(&mut self.bits)? as i16;
        if value == 0 {
            return Ok(near);
        }
        let value = match self.bits.flag() {
            true => near - value,
            false => near + value,
        };
        // Too large values come out at the other end.
        Ok(match self.options.vector_codes {
            VectorCodes::Long if near < -31 && value < -63 => value + 64,
            VectorCodes::Long if near > 32 && value > 63 => value - 64,
            VectorCodes::Long => value,
            _ => value << 10 >> 10,
        })
    }

    /// Reads a number whose bits have others between them that tell whether more follow.
    fn read_reversible(&mut self) -> Result<i16> {
        if self.bits.flag() {
            return Ok(0);
        }
        let mut value = 2 | self.bits.take(1) as i32;
        while self.bits.flag() {
            value = value << 1 | self.bits.take(1) as i32;
            if value >= 1 << 15 {
                return Err(Error::Invalid("a vector is too large"));
            }
        }
        let size = (value >> 1) as i16;
        Ok(if value & 1 != 0 { -size } else { size })
    }

    fn read_b_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        let kind = loop {
            let kind = self.codes.types_b.read(&mut self.bits)?;
            if kind != STUFFING {
                break kind;
            }
            self.bits.check()?;
        };
        let mut blocks = 0;
        if kind & BLOCKS != 0 {
            let chroma = self.codes.patterns_chroma_b.read(&mut self.bits)?;
            if kind & INTRA != 0 {
                return self.read_intra(index, chroma, kind & QUANT != 0);
            }
            blocks = self.read_blocks(chroma)?;
        }
        if kind & QUANT != 0 {
            self.change_quant();
        }
        self.out.quants[index] = self.quant as u8;
        let mut macroblock = Macroblock::predicted(Motion::Whole, [0; 2]);
        if kind & DIRECT != 0 {
            macroblock = self.direct(index);
        } else {
            macroblock.directions = [kind & FORWARDS != 0, kind & BACKWARDS != 0];
            for direction in 0..2 {
                if macroblock.directions[direction] {
                    let near = self.predict_vector(index, direction, 0);
                    let vector = self.read_vector(near)?;
                    self.out.vectors[index][direction] = [vector; 4];
                }
            }
            macroblock.vectors = self.out.vectors[index];
        }
        self.read_inter_blocks(&mut macroblock, blocks)?;
        Ok(macroblock)
    }

    /// Takes the motion from the next picture.
    fn direct(&self, index: usize) -> Macroblock {
        let next = self.next.and_then(|next| next.get(index));
        let next = next.unwrap_or(&Macroblock::MISSING);
        let (this, whole) = self.header.distances;
        let scaled = |distance: i32| {
            let part = |value: i16| (i32::from(value) * distance / whole) as i16;
            next.vectors[0].map(|vector| vector.map(part))
        };
        Macroblock {
            directions: [true; 2],
            vectors: [scaled(this), scaled(this - whole)],
            ..Macroblock::predicted(Motion::Quarters, [0; 2])
        }
    }
}

fn scaled(level: i32, quant: i32) -> i16 {
    scale_level(level, quant).clamp(-2048, 2047) as i16
}

/// Reads coefficients up to the last one, from the given place on.
#[inline]
fn read_coefficients(
    bits: &mut BitReader,
    codes: &Coefficients,
    levels: Levels,
    scan: &[u8; 64],
    mut next: usize,
    mut add: impl FnMut(u8, i32),
) -> Result<()> {
    loop {
        let event = codes.codes.read(bits)?;
        let (is_last, run, level) = if event == shared::ESCAPE {
            let size = match levels {
                Levels::Sized if bits.flag() => 11,
                Levels::Sized => 7,
                _ => 8,
            };
            let is_last = bits.flag();
            let run = bits.take(6) as usize;
            let level = match (bits.take_signed(size), levels) {
                (-128, Levels::Plain) => bits.take_signed(12),
                // The lower bits come first, so that there are never too many zeros.
                (-128, Levels::Usual) => bits.take(5) as i32 | bits.take_signed(6) << 5,
                (level, _) => level,
            };
            (is_last, run, level)
        } else {
            let (is_last, run, level) = split(event);
            let level = i32::from(level);
            (is_last, run, if bits.flag() { -level } else { level })
        };
        let at = scan.get(next + run);
        add(*at.ok_or(Error::Invalid("too many coefficients"))?, level);
        next += run + 1;
        if is_last {
            return Ok(());
        }
    }
}
