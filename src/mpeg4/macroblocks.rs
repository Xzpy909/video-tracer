//! Reads the macroblocks of a picture. What they look like is worked out later.

use std::ops::Range;
use std::sync::LazyLock;

use super::headers::{
    Kind, Layer, PacketHeader, PictureHeader, Quirks, address_bits, divide, read_difference,
};
use super::tables::*;
use super::warp::Warp;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::scan::{HORIZONTAL, VERTICAL, ZIGZAG};
use crate::vlc::Vlc;

/// Codes for coefficients, and what is needed for those that have none.
pub(crate) struct Coefficients {
    pub codes: Vlc,
    /// The largest value with a code, by whether it is the last one and by the
    /// number of zeros before it.
    pub most_level: [[u8; 64]; 2],
    /// The largest number of zeros with a code, by whether it is the last one and
    /// by the value.
    pub most_run: [[u8; 64]; 2],
}

impl Coefficients {
    pub fn new(codes: &[(u32, u8, u16)]) -> Coefficients {
        let mut most_level = [[0; 64]; 2];
        let mut most_run = [[0; 64]; 2];
        for &(_, _, event) in codes.iter().filter(|code| code.2 != ESCAPE) {
            let (last, run, level) = split(event);
            let most = &mut most_level[usize::from(last)][run];
            *most = level.max(*most);
            let most = &mut most_run[usize::from(last)][usize::from(level)];
            *most = (run as u8).max(*most);
        }
        Coefficients {
            codes: Vlc::new(codes.iter().copied()),
            most_level,
            most_run,
        }
    }
}

/// The opposite of [`event`].
pub(crate) fn split(event: u16) -> (bool, usize, u8) {
    (event >> 14 != 0, usize::from(event >> 8 & 63), event as u8)
}

pub(super) struct Codes {
    /// `mcbpc` for I pictures and others.
    patterns: [Vlc; 2],
    patterns_luma: Vlc,
    vectors: Vlc,
    dc_sizes: [Vlc; 2],
    /// First usual codes and then reversible ones, for intra macroblocks and
    /// others.
    pub coefficients: [[Coefficients; 2]; 2],
}

pub(super) static CODES: LazyLock<Codes> = LazyLock::new(|| Codes {
    patterns: [Vlc::new(PATTERNS_I), Vlc::new(PATTERNS_P)],
    patterns_luma: Vlc::new(PATTERNS_LUMA),
    vectors: Vlc::new(MOTION_CODES),
    dc_sizes: [Vlc::new(DC_SIZES_LUMA), Vlc::new(DC_SIZES_CHROMA)],
    coefficients: [
        [
            Coefficients::new(&COEFFICIENTS_INTRA),
            Coefficients::new(&COEFFICIENTS_INTER),
        ],
        [
            Coefficients::new(&REVERSIBLE_INTRA),
            Coefficients::new(&REVERSIBLE_INTER),
        ],
    ],
});

pub(crate) type Vector = [i16; 2];

/// How a macroblock is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Motion {
    /// It was lost.
    Missing,
    /// It is not predicted from other pictures.
    Intra,
    /// It is the same as in the last picture, and B pictures do not even mention
    /// it.
    Skipped,
    /// With one vector.
    Whole,
    /// With one vector for each quarter.
    Quarters,
    /// With one vector for each field.
    Fields,
    /// With the motion of the whole picture.
    Global,
}

/// What is known about a macroblock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Macroblock {
    pub motion: Motion,
    pub has_field_blocks: bool,
    /// Whether it is predicted from the picture before and from the one after.
    pub directions: [bool; 2],
    /// Vectors for both directions. For fields, only the first two count.
    pub vectors: [[Vector; 4]; 2],
    /// Which field each field is predicted from, for both directions.
    pub fields: [[u8; 2]; 2],
    /// Where its coefficients start, and how many each block has.
    pub first_coefficient: u32,
    pub counts: [u8; 6],
}

impl Macroblock {
    pub const MISSING: Macroblock = Macroblock {
        motion: Motion::Missing,
        has_field_blocks: false,
        directions: [true, false],
        vectors: [[[0; 2]; 4]; 2],
        fields: [[0; 2]; 2],
        first_coefficient: 0,
        counts: [0; 6],
    };

    pub fn predicted(motion: Motion, vector: Vector) -> Macroblock {
        Macroblock {
            motion,
            vectors: [[vector; 4], [[0; 2]; 4]],
            ..Macroblock::MISSING
        }
    }

    pub fn intra() -> Macroblock {
        Macroblock::predicted(Motion::Intra, [0; 2])
    }

    /// The vectors for the four quarters that others are predicted from.
    fn quarters(&self) -> [Vector; 4] {
        match self.motion {
            Motion::Fields => {
                let [top, bottom] = [self.vectors[0][0], self.vectors[0][1]];
                let x = top[0] + bottom[0];
                [[x >> 1 | x & 1, top[1] + bottom[1]]; 4]
            }
            _ => self.vectors[0],
        }
    }
}

/// A coefficient that is not 0: its place by rows, and its value.
pub(crate) type Coefficient = (u8, i16);

/// What neighbors need to know about an intra block.
#[derive(Debug, Clone, Copy, Default)]
struct Neighbor {
    dc: i16,
    /// The quantised coefficients of the first column and of the first row. The
    /// first of each is not used.
    column: [i16; 8],
    row: [i16; 8],
}

impl Neighbor {
    const NONE: Neighbor = Neighbor {
        dc: 1024,
        column: [0; 8],
        row: [0; 8],
    };
}

/// All macroblocks of a picture, and memory for reading them.
#[derive(Debug, Default)]
pub(super) struct Macroblocks {
    pub all: Vec<Macroblock>,
    pub coefficients: Vec<Coefficient>,
    /// The number of the packet that each one was in, or 0 for none.
    packets: Vec<u32>,
    quants: Vec<u8>,
    neighbors: Vec<[Neighbor; 6]>,
}

impl Macroblocks {
    fn clear(&mut self, count: usize) {
        self.all.clear();
        self.all.resize(count, Macroblock::MISSING);
        self.coefficients.clear();
        self.packets.clear();
        self.packets.resize(count, 0);
        // These are only looked at after they were written.
        self.quants.resize(count, 0);
        self.neighbors.resize(count, [Neighbor::NONE; 6]);
    }

    /// Reads a picture. Returns the first error. Macroblocks after it can still be
    /// there, because decoding goes on with the next packet.
    pub fn read(
        &mut self,
        bits: BitReader,
        layer: &Layer,
        header: &PictureHeader,
        quirks: &Quirks,
        next: Option<&[Macroblock]>,
    ) -> Result<()> {
        let count = layer.columns() * layer.rows();
        self.clear(count);
        let scans = match header.has_vertical_scan {
            true => [&VERTICAL; 3],
            false => [&ZIGZAG, &VERTICAL, &HORIZONTAL],
        };
        let mut reader = Reader {
            codes: &CODES,
            layer,
            header,
            quirks,
            next,
            scans,
            columns: layer.columns(),
            bits,
            out: self,
            packet: 1,
            quant: header.quant as i32,
            warp: header.warp.clone(),
            predicted: Default::default(),
        };
        reader.read_picture()
    }
}

struct Reader<'a> {
    codes: &'static Codes,
    layer: &'a Layer,
    header: &'a PictureHeader,
    quirks: &'a Quirks,
    /// For B pictures, the macroblocks of the next picture.
    next: Option<&'a [Macroblock]>,
    /// The order of coefficients: usually, with predicted columns and with predicted
    /// rows.
    scans: [&'static [u8; 64]; 3],
    columns: usize,
    bits: BitReader<'a>,
    out: &'a mut Macroblocks,
    packet: u32,
    quant: i32,
    warp: Option<Warp>,
    /// In B pictures, the vectors that the next ones are relative to: by direction
    /// and then by field.
    predicted: [[Vector; 2]; 2],
}

/// What is known about a macroblock in a packet with data partitioning, before its
/// coefficients are read.
#[derive(Debug, Clone)]
struct Part {
    macroblock: Macroblock,
    /// `mcbpc`, or [`SKIPPED`].
    pattern: u16,
    /// Which blocks have coefficients.
    blocks: u16,
    quant: i32,
    is_predicted: bool,
    dc: [Option<(i32, bool)>; 6],
}

const SKIPPED: u16 = u16::MAX;

impl Part {
    fn new(macroblock: Macroblock, pattern: u16, quant: i32) -> Part {
        Part {
            macroblock,
            pattern,
            blocks: 0,
            quant,
            is_predicted: false,
            dc: [None; 6],
        }
    }
}

/// The marker between the first part of a packet and the second one: in I
/// pictures, and in others.
const PART_MARKERS: [(u32, u32); 2] = [(0x6b001, 19), (0x1f001, 17)];

/// How much `dquant` changes the quantiser.
const QUANT_CHANGES: [i32; 4] = [-1, -2, 1, 2];

impl Reader<'_> {
    fn read_picture(&mut self) -> Result<()> {
        let mut result = Ok(());
        let mut first = 0;
        loop {
            let start = self.bits.clone();
            let read = match self.layer.is_partitioned && self.header.kind != Kind::B {
                true => self.read_parts(first),
                false => self.read_packet(first),
            };
            if read.is_err() {
                // The next packet can be anywhere after the start of this one.
                self.bits = start;
                self.bits.skip(1);
                // Partitions can leave some without any contents.
                for (macroblock, &packet) in self.out.all.iter_mut().zip(&self.out.packets) {
                    if packet == self.packet
                        && macroblock.motion == Motion::Intra
                        && macroblock.counts == [0; 6]
                    {
                        *macroblock = Macroblock::MISSING;
                    }
                }
            }
            result = result.and(read.map(drop));
            if read == Ok(self.out.all.len()) || !self.layer.has_packets {
                return result.map(drop);
            }
            let Some(header) = self.find_packet() else {
                let end = Err(Error::UnexpectedEnd);
                return result.map(drop).and(end);
            };
            first = header.first;
            if header.quant > 0 {
                self.quant = header.quant as i32;
            }
            if header.warp.is_some() {
                self.warp = header.warp;
            }
            self.packet += 1;
            self.predicted = Default::default();
        }
    }

    /// Looks for the header of a packet, also after some damage.
    fn find_packet(&mut self) -> Option<PacketHeader> {
        self.bits.align();
        while self.bits.left() >= 32 {
            if self.bits.peek(16) == 0 {
                let mut bits = self.bits.clone();
                let header = PacketHeader::parse(&mut bits, self.layer, self.header, self.quirks);
                if let Ok(header) = header {
                    self.bits = bits;
                    return Some(header);
                }
            }
            self.bits.skip(8);
        }
        None
    }

    /// Whether the marker of a packet follows. If so, the bits before it are taken
    /// too. Returns the number of its first macroblock.
    fn end_of_packet(&mut self) -> Option<usize> {
        if !self.layer.has_packets {
            return None;
        }
        // Encoders can fill space with codes that mean nothing.
        let (stuffing, size) = match self.header.kind {
            Kind::I => (1, 9),
            Kind::P | Kind::S => (1, 10),
            Kind::B => (0, 0),
        };
        if size > 0 && !self.layer.is_partitioned {
            while self.bits.peek(size) == stuffing {
                self.bits.skip(size);
            }
        }
        // First a 0 and then ones up to the end of the byte.
        let padding = 8 - self.bits.position() as u32 % 8;
        let rest = 16 - padding;
        if self.bits.peek(16) != ((1 << (padding - 1)) - 1) << rest {
            return None;
        }
        let mut bits = self.bits.clone();
        bits.skip(padding);
        let zeros = self.header.marker_zeros();
        if bits.take(zeros + 1) != 1 {
            return None;
        }
        let first = bits.take(address_bits(self.out.all.len())) as usize;
        self.bits.skip(padding);
        Some(first)
    }

    /// Reads macroblocks up to the end of the packet or of the picture. Returns the
    /// number of the next one.
    fn read_packet(&mut self, first: usize) -> Result<usize> {
        let mut end = None;
        for index in first..self.out.all.len() {
            if self.header.kind == Kind::B && index % self.columns == 0 {
                self.predicted = Default::default();
            }
            let macroblock = match self.header.kind {
                Kind::I => self.read_intra_picture_macroblock(index)?,
                Kind::P | Kind::S => self.read_macroblock(index)?,
                Kind::B => self.read_b_macroblock(index)?,
            };
            self.bits.check()?;
            self.out.all[index] = macroblock;
            end = end.or_else(|| self.end_of_packet());
            if let Some(next) = end {
                // Those that are skipped in the next picture need no bits here, so
                // they can come after the last one that has some.
                if next <= index + 1 || !self.is_skipped_in_next(index + 1) {
                    return Ok(index + 1);
                }
            }
        }
        Ok(self.out.all.len())
    }

    fn is_skipped_in_next(&self, index: usize) -> bool {
        let next = self.next.and_then(|next| next.get(index));
        self.header.kind == Kind::B && next.is_some_and(|next| next.motion == Motion::Skipped)
    }

    /// Notes what the neighbors have to know before anything else is read.
    fn start_macroblock(&mut self, index: usize, motion: Motion) {
        self.out.packets[index] = self.packet;
        if motion != Motion::Intra {
            self.out.neighbors[index] = [Neighbor::NONE; 6];
        }
    }

    fn read_pattern(&mut self) -> Result<u16> {
        let codes = &self.codes.patterns[usize::from(self.header.kind != Kind::I)];
        codes.read(&mut self.bits)
    }

    fn change_quant(&mut self) {
        let change = QUANT_CHANGES[self.bits.take(2) as usize];
        self.add_quant(change);
    }

    fn add_quant(&mut self, change: i32) {
        self.quant = (self.quant + change).clamp(1, 31);
    }

    fn read_intra_picture_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        loop {
            let pattern = self.read_pattern()?;
            if pattern != STUFFING {
                return self.read_intra(index, pattern);
            }
            self.bits.check()?;
        }
    }

    /// Reads an intra macroblock after `mcbpc`.
    fn read_intra(&mut self, index: usize, pattern: u16) -> Result<Macroblock> {
        self.start_macroblock(index, Motion::Intra);
        let mut macroblock = Macroblock::intra();
        let is_predicted = self.bits.flag();
        let luma = self.codes.patterns_luma.read(&mut self.bits)?;
        let has_dc = (self.quant as u32) < self.header.dc_threshold;
        if pattern & QUANT != 0 {
            self.change_quant();
        }
        macroblock.has_field_blocks = self.layer.is_interlaced && self.bits.flag();
        self.out.quants[index] = self.quant as u8;
        self.start_blocks(&mut macroblock);
        for block in 0..6 {
            let dc = match has_dc {
                true => Some(self.read_dc(index, block)?),
                false => None,
            };
            let is_coded = (luma << 2 | pattern & 3) >> (5 - block) & 1 != 0;
            let count = self.read_intra_block(index, block, dc, is_predicted, is_coded, false)?;
            macroblock.counts[block] = count;
        }
        Ok(macroblock)
    }

    fn start_blocks(&self, macroblock: &mut Macroblock) {
        macroblock.first_coefficient = self.out.coefficients.len() as u32;
    }

    /// The neighbors of a block: to the left, above to the left, and above. They
    /// have to be in the same packet.
    fn neighbors(&self, index: usize, block: usize) -> [&Neighbor; 3] {
        const NONE: &Neighbor = &Neighbor::NONE;
        let own = |block: usize| &self.out.neighbors[index][block];
        let columns = self.columns;
        let has_left = !index.is_multiple_of(columns);
        let other = |is_inside: bool, distance: usize, block: usize| {
            let place = index.checked_sub(distance).filter(|_| is_inside);
            let place = place.filter(|&place| self.out.packets[place] == self.packet);
            place.map_or(NONE, |place| &self.out.neighbors[place][block])
        };
        let left = |block| other(has_left, 1, block);
        let above = |block| other(true, columns, block);
        let corner = |block| other(has_left, columns + 1, block);
        match block {
            0 => [left(1), corner(3), above(2)],
            1 => [own(0), above(2), above(3)],
            2 => [left(3), left(1), own(0)],
            3 => [own(2), own(0), own(1)],
            _ => [left(block), corner(block), above(block)],
        }
    }

    /// The prediction of the first coefficient, and whether it is from above.
    fn predict_dc(&self, index: usize, block: usize) -> (i32, bool) {
        let [left, corner, above] = self
            .neighbors(index, block)
            .map(|neighbor| i32::from(neighbor.dc));
        let is_above = (left - corner).abs() < (corner - above).abs();
        let scale = self.dc_scale(block);
        let value = if is_above { above } else { left };
        ((value + (scale >> 1)) / scale, is_above)
    }

    fn dc_scale(&self, block: usize) -> i32 {
        let scales = match block {
            0..4 => &DC_SCALES_LUMA,
            _ => &DC_SCALES_CHROMA,
        };
        scales[self.quant as usize].into()
    }

    /// Finishes the first coefficient: adds the prediction, and stores it for the
    /// neighbors. Returns the value to use and whether it is predicted from above.
    fn finish_dc(&mut self, index: usize, block: usize, difference: i32) -> (i32, bool) {
        let (predicted, is_above) = self.predict_dc(index, block);
        let value = predicted + difference;
        let most = match self.quirks.has_unlimited_dc {
            true => i32::from(i16::MAX),
            false => 2047,
        };
        self.out.neighbors[index][block].dc = (value * self.dc_scale(block)).clamp(0, most) as i16;
        (value, is_above)
    }

    /// Reads the first coefficient with its own code.
    fn read_dc(&mut self, index: usize, block: usize) -> Result<(i32, bool)> {
        let size = self.codes.dc_sizes[usize::from(block >= 4)].read(&mut self.bits)?;
        if size > 9 {
            return Err(Error::Invalid("the first coefficient is too large"));
        }
        let difference = read_difference(&mut self.bits, size.into());
        if size > 8 {
            self.bits.skip(1);
        }
        let dc = self.finish_dc(index, block, difference);
        match dc.0 < 0 {
            true => Err(Error::Invalid("the first coefficient is negative")),
            false => Ok(dc),
        }
    }

    /// Reads the other coefficients of an intra block, and the first one if it is
    /// not given. Returns how many there are.
    fn read_intra_block(
        &mut self,
        index: usize,
        block: usize,
        dc: Option<(i32, bool)>,
        is_predicted: bool,
        is_coded: bool,
        is_reversible: bool,
    ) -> Result<u8> {
        let mut levels = [0i16; 64];
        // Whether the prediction is from above has to be known before the
        // coefficients, but not the value.
        let is_above = dc.map_or_else(|| self.predict_dc(index, block).1, |dc| dc.1);
        if is_coded {
            let scan = match (is_predicted, is_above) {
                (false, _) => self.scans[0],
                (true, false) => self.scans[1],
                (true, true) => self.scans[2],
            };
            let codes = &self.codes.coefficients[usize::from(is_reversible)][0];
            let start = i32::from(dc.is_some()) - 1;
            let add = |at: u8, level: i32| levels[usize::from(at)] = level as i16;
            read_coefficients(&mut self.bits, codes, is_reversible, scan, start, add)?;
        }
        let dc = match dc {
            Some((value, _)) => value,
            None => self.finish_dc(index, block, levels[0].into()).0,
        };
        if is_predicted {
            self.add_prediction(index, block, is_above, &mut levels);
        }
        let neighbor = &mut self.out.neighbors[index][block];
        for i in 1..8 {
            neighbor.row[i] = levels[i];
            neighbor.column[i] = levels[8 * i];
        }
        levels[0] = 0;
        let start = self.out.coefficients.len();
        // The standard limits this one to 2047 too, but FFmpeg does not.
        let dc = (dc * self.dc_scale(block)).clamp(-2048, i16::MAX.into());
        let out = &mut self.out.coefficients;
        if dc != 0 {
            out.push((0, dc as i16));
        }
        let mut sum = dc;
        for (at, &level) in levels.iter().enumerate().filter(|(_, level)| **level != 0) {
            let value = match &self.layer.matrices {
                Some([matrix, _]) => {
                    let value = i32::from(level) * self.quant * i32::from(matrix[at]);
                    // Rounded to 0.
                    value / 8
                }
                None => scale_level(level.into(), self.quant),
            };
            let value = value.clamp(-2048, 2047);
            sum += value;
            out.push((at as u8, value as i16));
        }
        if self.layer.matrices.is_some() {
            make_odd(out, start, sum);
        }
        Ok((out.len() - start) as u8)
    }

    /// Adds the first row or the first column of a neighbor.
    fn add_prediction(&self, index: usize, block: usize, is_above: bool, levels: &mut [i16; 64]) {
        let [left, _, above] = self.neighbors(index, block);
        let (values, step, other) = match is_above {
            true => (&above.row, 1, index.wrapping_sub(self.columns)),
            false => (&left.column, 8, index.wrapping_sub(1)),
        };
        // They are quantised like their own macroblock.
        let is_own = matches!((block, is_above), (1 | 3, false) | (2 | 3, true));
        let quant = match self.out.quants.get(other) {
            Some(&quant) if !is_own => quant.into(),
            _ => self.quant,
        };
        for i in 1..8 {
            let mut value = i32::from(values[i]);
            if quant != self.quant {
                value = divide(i64::from(value * quant), self.quant.into()) as i32;
            }
            let level = &mut levels[i * step];
            *level = (i32::from(*level) + value).clamp(-2048, 2047) as i16;
        }
    }

    /// Reads a block of a macroblock that is predicted from other pictures.
    fn read_inter_block(&mut self, is_reversible: bool) -> Result<u8> {
        let codes = &self.codes.coefficients[usize::from(is_reversible)][1];
        let start = self.out.coefficients.len();
        let out = &mut self.out.coefficients;
        let quant = self.quant;
        let scan = self.scans[0];
        let Some([_, matrix]) = &self.layer.matrices else {
            read_coefficients(
                &mut self.bits,
                codes,
                is_reversible,
                scan,
                -1,
                |at, level| {
                    let value = scale_level(level, quant).clamp(-2048, 2047);
                    out.push((at, value as i16));
                },
            )?;
            return Ok((out.len() - start) as u8);
        };
        let mut sum = 0;
        read_coefficients(
            &mut self.bits,
            codes,
            is_reversible,
            scan,
            -1,
            |at, level| {
                let weight = quant * i32::from(matrix[usize::from(at)]);
                let value = (2 * level + level.signum()) * weight / 16;
                let value = value.clamp(-2048, 2047);
                sum += value;
                out.push((at, value as i16));
            },
        )?;
        make_odd(out, start, sum);
        Ok((out.len() - start) as u8)
    }

    fn read_inter_blocks(
        &mut self,
        macroblock: &mut Macroblock,
        pattern: u16,
        is_reversible: bool,
    ) -> Result<()> {
        self.start_blocks(macroblock);
        for block in 0..6 {
            if pattern >> (5 - block) & 1 != 0 {
                macroblock.counts[block] = self.read_inter_block(is_reversible)?;
            }
        }
        Ok(())
    }

    /// The mean vector of the global motion for a macroblock.
    fn global_vector(&self, index: usize) -> Vector {
        let quarter = u32::from(self.layer.has_quarter_pixels);
        let limit = 1 << (self.header.vector_codes[0] + 4);
        match &self.warp {
            Some(warp) => {
                let (column, row) = (index % self.columns, index / self.columns);
                warp.mean_vector(column, row, quarter, limit)
            }
            None => [0; 2],
        }
    }

    fn skipped(&self, index: usize) -> Macroblock {
        match self.warp {
            Some(_) => Macroblock::predicted(Motion::Global, self.global_vector(index)),
            None => Macroblock::predicted(Motion::Skipped, [0; 2]),
        }
    }

    /// Reads a macroblock of a P or S picture.
    fn read_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        let pattern = loop {
            if self.bits.flag() {
                self.start_macroblock(index, Motion::Skipped);
                return Ok(self.skipped(index));
            }
            let pattern = self.read_pattern()?;
            if pattern != STUFFING {
                break pattern;
            }
            self.bits.check()?;
        };
        if pattern & INTRA != 0 {
            return self.read_intra(index, pattern);
        }
        self.start_macroblock(index, Motion::Whole);
        let is_global = self.warp.is_some() && pattern & FOUR == 0 && self.bits.flag();
        let luma = self.codes.patterns_luma.read(&mut self.bits)? ^ 15;
        let blocks = luma << 2 | pattern & 3;
        if pattern & QUANT != 0 {
            self.change_quant();
        }
        let is_interlaced = self.layer.is_interlaced;
        let has_field_blocks = is_interlaced && blocks != 0 && self.bits.flag();
        let mut macroblock = if is_global {
            Macroblock::predicted(Motion::Global, self.global_vector(index))
        } else if pattern & FOUR != 0 {
            self.read_quarters(index)?
        } else if is_interlaced && self.bits.flag() {
            let mut macroblock = Macroblock::predicted(Motion::Fields, [0; 2]);
            macroblock.fields[0] = [0; 2].map(|_| self.bits.take(1) as u8);
            let mut near = self.predict_vector(index, 0);
            near[1] /= 2;
            for field in 0..2 {
                macroblock.vectors[0][field] = self.read_vector(near, 0)?;
            }
            macroblock
        } else {
            let vector = self.read_vector(self.predict_vector(index, 0), 0)?;
            Macroblock::predicted(Motion::Whole, vector)
        };
        macroblock.has_field_blocks = has_field_blocks;
        self.read_inter_blocks(&mut macroblock, blocks, false)?;
        Ok(macroblock)
    }

    /// Reads four vectors. Each depends on those before it.
    fn read_quarters(&mut self, index: usize) -> Result<Macroblock> {
        self.out.all[index] = Macroblock::predicted(Motion::Missing, [0; 2]);
        for quarter in 0..4 {
            let vector = self.read_vector(self.predict_vector(index, quarter), 0)?;
            self.out.all[index].vectors[0][quarter] = vector;
        }
        Ok(Macroblock {
            motion: Motion::Quarters,
            ..self.out.all[index]
        })
    }

    /// Predicts a vector from those to the left, above, and above to the right.
    fn predict_vector(&self, index: usize, quarter: usize) -> Vector {
        let columns = self.columns;
        let other = |is_inside: bool, distance: usize, quarter: usize| {
            let place = index.checked_sub(distance).filter(|_| is_inside)?;
            let is_near = self.out.packets[place] == self.packet;
            is_near.then(|| self.out.all[place].quarters()[quarter])
        };
        let own = |quarter: usize| Some(self.out.all[index].vectors[0][quarter]);
        let left = |quarter| other(!index.is_multiple_of(columns), 1, quarter);
        let above = |quarter| other(true, columns, quarter);
        let is_last = (index + 1).is_multiple_of(columns);
        let above_right = || other(!is_last, columns.wrapping_sub(1), 2);
        let near = match quarter {
            0 => [left(1), above(2), above_right()],
            1 => [own(0), above(3), above_right()],
            2 => [left(3), own(0), own(1)],
            _ => [own(2), own(0), own(1)],
        };
        let count = near.iter().flatten().count();
        if count <= 1 {
            // It counts alone.
            return near.into_iter().flatten().next().unwrap_or_default();
        }
        let near = near.map(Option::unwrap_or_default);
        [0, 1].map(|axis| {
            let [a, b, c] = near.map(|vector| vector[axis]);
            a.min(b).max(a.max(b).min(c))
        })
    }

    fn read_vector(&mut self, near: Vector, direction: usize) -> Result<Vector> {
        let code = self.header.vector_codes[direction];
        Ok([
            self.read_vector_part(near[0], code)?,
            self.read_vector_part(near[1], code)?,
        ])
    }

    fn read_vector_part(&mut self, near: i16, code: u32) -> Result<i16> {
        let value = i32::from(self.codes.vectors.read(&mut self.bits)?);
        if value == 0 {
            return Ok(near);
        }
        let is_negative = self.bits.flag();
        let more = code - 1;
        let size = ((value - 1) << more | self.bits.take(more) as i32) + 1;
        let value = i32::from(near) + if is_negative { -size } else { size };
        // Too large values come out at the other end.
        let unused = 32 - (5 + code);
        Ok((value << unused >> unused) as i16)
    }

    fn read_b_macroblock(&mut self, index: usize) -> Result<Macroblock> {
        self.out.packets[index] = self.packet;
        if self.is_skipped_in_next(index) {
            return Ok(Macroblock::predicted(Motion::Skipped, [0; 2]));
        }
        if self.bits.flag() {
            return Ok(self.direct(index, [0; 2]));
        }
        let has_blocks = !self.bits.flag();
        // Direct, both, backwards, forwards.
        let kind = (0..4).find(|_| self.bits.flag());
        let kind = kind.ok_or(Error::Invalid("the type of a macroblock"))?;
        let is_direct = kind == 0;
        let blocks = if has_blocks {
            self.bits.take(6) as u16
        } else {
            0
        };
        if !is_direct && blocks != 0 && self.bits.flag() {
            let change = if self.bits.flag() { 2 } else { -2 };
            self.add_quant(change);
        }
        let is_interlaced = self.layer.is_interlaced;
        let has_field_blocks = is_interlaced && blocks != 0 && self.bits.flag();
        let mut macroblock = if is_direct {
            let mut change = [0; 2];
            for value in &mut change {
                *value = self.read_vector_part(0, 1)?;
            }
            self.direct(index, change)
        } else {
            let has_fields = is_interlaced && self.bits.flag();
            let motion = match has_fields {
                true => Motion::Fields,
                false => Motion::Whole,
            };
            let mut macroblock = Macroblock::predicted(motion, [0; 2]);
            macroblock.directions = [kind != 2, kind != 3];
            let used = |direction: &usize| [kind != 2, kind != 3][*direction];
            if has_fields {
                for direction in (0..2).filter(used) {
                    macroblock.fields[direction] = [0; 2].map(|_| self.bits.take(1) as u8);
                }
            }
            for direction in (0..2).filter(used) {
                if has_fields {
                    for field in 0..2 {
                        let mut near = self.predicted[direction][field];
                        near[1] /= 2;
                        let vector = self.read_vector(near, direction)?;
                        self.predicted[direction][field] = [vector[0], 2 * vector[1]];
                        macroblock.vectors[direction][field] = vector;
                    }
                } else {
                    let near = self.predicted[direction][0];
                    let vector = self.read_vector(near, direction)?;
                    self.predicted[direction] = [vector; 2];
                    macroblock.vectors[direction] = [vector; 4];
                }
            }
            macroblock
        };
        macroblock.has_field_blocks = has_field_blocks;
        self.read_inter_blocks(&mut macroblock, blocks, false)?;
        Ok(macroblock)
    }

    /// Direct prediction: the motion is a part of that in the next picture.
    fn direct(&self, index: usize, change: Vector) -> Macroblock {
        let next = self.next.and_then(|next| next.get(index));
        let next = next.unwrap_or(&Macroblock::MISSING);
        let distances = &self.header.distances;
        // A part of a vector, and what is left of it in the other direction.
        let scale = |vector: Vector, this: i32, whole: i32| {
            let parts = [0, 1].map(|axis| {
                let value = i64::from(vector[axis]);
                let (this, whole) = (i64::from(this), i64::from(whole));
                let forwards = value * this / whole + i64::from(change[axis]);
                let backwards = match change[axis] {
                    0 => value * (this - whole) / whole,
                    _ => forwards - value,
                };
                [forwards as i16, backwards as i16]
            });
            let [x, y] = parts;
            [[x[0], y[0]], [x[1], y[1]]]
        };
        let mut macroblock = Macroblock::predicted(Motion::Whole, [0; 2]);
        macroblock.directions = [true; 2];
        let mut set = |part: usize, [forwards, backwards]: [Vector; 2]| {
            macroblock.vectors[0][part] = forwards;
            macroblock.vectors[1][part] = backwards;
        };
        if next.motion == Motion::Fields {
            for field in 0..2 {
                let source = i32::from(next.fields[0][field]);
                let mut change = source - field as i32;
                if self.header.top_field_first {
                    change = -change;
                }
                let whole = (distances.next_field + change).max(1);
                let this = distances.this_field + change;
                set(field, scale(next.vectors[0][field], this, whole));
            }
            macroblock.motion = Motion::Fields;
            macroblock.fields = [next.fields[0], [0, 1]];
            return macroblock;
        }
        let whole = distances.next.max(1);
        for part in 0..4 {
            set(part, scale(next.vectors[0][part], distances.this, whole));
        }
        // With quarters of a sample, the size of the blocks makes a difference.
        if next.motion == Motion::Quarters || self.layer.has_quarter_pixels {
            macroblock.motion = Motion::Quarters;
        }
        macroblock
    }

    /// Reads a packet with data partitioning: first all vectors, then all
    /// patterns, and then all coefficients.
    fn read_parts(&mut self, first: usize) -> Result<usize> {
        let quant = self.quant;
        let mut parts = Vec::new();
        let is_intra_picture = self.header.kind == Kind::I;
        let (marker, size) = PART_MARKERS[usize::from(!is_intra_picture)];
        let last = self.out.all.len();
        loop {
            if self.bits.peek(size) == marker {
                self.bits.skip(size);
                break;
            }
            if first + parts.len() == last {
                // Stuffing can come before the marker.
                let read = match is_intra_picture {
                    true => self.read_pattern()?,
                    false => {
                        self.bits.skip(1);
                        self.read_pattern()?
                    }
                };
                if read != STUFFING {
                    return Err(Error::Invalid("the marker inside of a packet is missing"));
                }
                self.bits.check()?;
                continue;
            }
            let index = first + parts.len();
            if let Some(part) = self.read_first_part(index)? {
                self.out.all[index] = part.macroblock;
                parts.push(part);
            }
            self.bits.check()?;
        }
        let range = first..first + parts.len();
        self.quant = quant;
        self.read_other_parts(range.clone(), &mut parts)?;
        Ok(range.end)
    }

    fn read_other_parts(&mut self, range: Range<usize>, parts: &mut [Part]) -> Result<()> {
        for (index, part) in range.clone().zip(&mut *parts) {
            self.read_second_part(index, part)?;
            self.bits.check()?;
        }
        for (index, part) in range.zip(parts) {
            self.quant = part.quant;
            let mut macroblock = part.macroblock;
            let is_reversible = self.layer.has_reversible_codes;
            if macroblock.motion == Motion::Intra {
                self.start_blocks(&mut macroblock);
                for block in 0..6 {
                    let is_coded = part.blocks >> (5 - block) & 1 != 0;
                    macroblock.counts[block] = self.read_intra_block(
                        index,
                        block,
                        part.dc[block],
                        part.is_predicted,
                        is_coded,
                        is_reversible,
                    )?;
                }
            } else {
                self.read_inter_blocks(&mut macroblock, part.blocks, is_reversible)?;
            }
            self.bits.check()?;
            self.out.all[index] = macroblock;
        }
        self.end_of_packet();
        Ok(())
    }

    /// Reads what comes before the marker for a macroblock. There is nothing after
    /// stuffing.
    fn read_first_part(&mut self, index: usize) -> Result<Option<Part>> {
        let is_intra_picture = self.header.kind == Kind::I;
        if !is_intra_picture && self.bits.flag() {
            self.start_macroblock(index, Motion::Skipped);
            return Ok(Some(Part::new(self.skipped(index), SKIPPED, self.quant)));
        }
        let pattern = self.read_pattern()?;
        if pattern == STUFFING {
            return Ok(None);
        }
        if pattern & INTRA != 0 {
            self.start_macroblock(index, Motion::Intra);
            let mut part = Part::new(Macroblock::intra(), pattern, self.quant);
            if is_intra_picture {
                self.read_quant_and_dc(index, &mut part)?;
            }
            return Ok(Some(part));
        }
        self.start_macroblock(index, Motion::Whole);
        let is_global = self.warp.is_some() && pattern & FOUR == 0 && self.bits.flag();
        let macroblock = if is_global {
            Macroblock::predicted(Motion::Global, self.global_vector(index))
        } else if pattern & FOUR != 0 {
            self.read_quarters(index)?
        } else {
            let vector = self.read_vector(self.predict_vector(index, 0), 0)?;
            Macroblock::predicted(Motion::Whole, vector)
        };
        Ok(Some(Part::new(macroblock, pattern, self.quant)))
    }

    fn read_quant_and_dc(&mut self, index: usize, part: &mut Part) -> Result<()> {
        let has_dc = (self.quant as u32) < self.header.dc_threshold;
        if part.pattern & QUANT != 0 {
            self.change_quant();
        }
        part.quant = self.quant;
        self.out.quants[index] = self.quant as u8;
        if has_dc {
            for block in 0..6 {
                part.dc[block] = Some(self.read_dc(index, block)?);
            }
        }
        Ok(())
    }

    /// Reads what is between the marker and the coefficients.
    fn read_second_part(&mut self, index: usize, part: &mut Part) -> Result<()> {
        let is_intra = part.macroblock.motion == Motion::Intra;
        if part.pattern == SKIPPED {
            part.quant = self.quant;
            return Ok(());
        }
        if is_intra {
            part.is_predicted = self.bits.flag();
        }
        let mut luma = self.codes.patterns_luma.read(&mut self.bits)?;
        if !is_intra {
            luma ^= 15;
        }
        part.blocks = luma << 2 | part.pattern & 3;
        if self.header.kind == Kind::I {
            return Ok(());
        }
        if is_intra {
            return self.read_quant_and_dc(index, part);
        }
        if part.pattern & QUANT != 0 {
            self.change_quant();
        }
        part.quant = self.quant;
        Ok(())
    }
}

/// Scales a coefficient as in H.263.
#[inline(always)]
pub(crate) fn scale_level(level: i32, quant: i32) -> i32 {
    2 * quant * level + ((quant - 1) | 1) * level.signum()
}

/// Changes the last coefficient by one if the sum of all is even. Then encoders
/// and decoders round in the same way more often.
fn make_odd(coefficients: &mut Vec<Coefficient>, start: usize, sum: i32) {
    if sum & 1 != 0 {
        return;
    }
    match coefficients[start..].last_mut() {
        Some((63, value)) => *value ^= 1,
        _ => coefficients.push((63, 1)),
    }
}

/// Reads coefficients up to the last one. `last` is the number of the one before
/// the first.
#[inline]
fn read_coefficients(
    bits: &mut BitReader,
    codes: &Coefficients,
    is_reversible: bool,
    scan: &[u8; 64],
    mut last: i32,
    mut add: impl FnMut(u8, i32),
) -> Result<()> {
    loop {
        let event = codes.codes.read(bits)?;
        let (is_last, run, level) = match event {
            ESCAPE => read_escape(bits, codes, is_reversible)?,
            _ => {
                let (is_last, run, level) = split(event);
                let level = i32::from(level);
                (is_last, run, if bits.flag() { -level } else { level })
            }
        };
        last += run as i32 + 1;
        let at = scan.get(last as usize);
        add(*at.ok_or(Error::Invalid("too many coefficients"))?, level);
        if is_last {
            return Ok(());
        }
    }
}

/// Reads a coefficient that has no code of its own.
fn read_escape(
    bits: &mut BitReader,
    codes: &Coefficients,
    is_reversible: bool,
) -> Result<(bool, usize, i32)> {
    if is_reversible {
        bits.marker()?;
        let is_last = bits.flag();
        let run = bits.take(6) as usize;
        bits.marker()?;
        let level = bits.take(11) as i32;
        // The same escape code from the other side.
        if bits.take(5) != 16 {
            return Err(Error::Invalid("the end of a coefficient"));
        }
        return Ok((is_last, run, if bits.flag() { -level } else { level }));
    }
    let has_larger_level = !bits.flag();
    if !has_larger_level && bits.flag() {
        let is_last = bits.flag();
        let run = bits.take(6) as usize;
        bits.marker()?;
        let level = bits.take_signed(12);
        bits.marker()?;
        return match level {
            0 => Err(Error::Invalid("a coefficient is 0")),
            _ => Ok((is_last, run, level)),
        };
    }
    // The code of another one that is as far from it as possible.
    let event = codes.codes.read(bits)?;
    if event == ESCAPE {
        return Err(Error::Invalid("two escape codes"));
    }
    let (is_last, mut run, mut level) = split(event);
    if has_larger_level {
        level += codes.most_level[usize::from(is_last)][run];
    } else {
        run += usize::from(codes.most_run[usize::from(is_last)][usize::from(level)]) + 1;
    }
    let level = i32::from(level);
    Ok((is_last, run, if bits.flag() { -level } else { level }))
}
