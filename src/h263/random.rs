//! Writes streams of H.263 and Sorenson Spark with random contents.

use super::tables::*;
use crate::mpeg4::macroblocks::split;
use crate::mpeg4::tables as shared;
use crate::random::{
    BitWriter, Random, avi, compare, decode_avi, ffmpeg, for_each_seed, raw, real_packet,
};
use crate::{Codec, Decoder, Frame, packets};

const I: u32 = 0;
const P: u32 = 1;
const PAIR: u32 = 2;
const B: u32 = 3;

#[derive(Default, Clone, Copy)]
struct Features {
    reversible_vectors: bool,
    long_vectors: bool,
    overlaps: bool,
    predicts_intra: bool,
    has_filter: bool,
    has_slices: bool,
    has_alternative_codes: bool,
    has_modified_quant: bool,
    has_own_clock: bool,
    /// Only for Sorenson Spark.
    is_undivided: bool,
    has_sized_levels: bool,
    /// Only for RealVideo 1.
    has_plain_levels: bool,
}

/// The sizes that have a number in Sorenson Spark, from 2 on.
const SPARK_SIZES: [(u32, u32); 5] = [(352, 288), (176, 144), (128, 96), (320, 240), (160, 120)];

struct Writer {
    random: Random,
    bits: BitWriter,
    /// One of the usual sizes, or 6.
    format: u32,
    width: usize,
    height: usize,
    is_extended: bool,
    is_intel: bool,
    has_b_pictures: bool,
    features: Features,
    kind: u32,
    has_simple_pair: bool,
    quant: u32,
    /// The last first coefficients, and whether the next one comes first, for RealVideo 1.
    means: Option<[(u8, bool); 3]>,
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let is_extended = !random.one_in(4);
    let format = match is_extended && !random.one_in(5) {
        true => 6,
        false => 1 + random.below(2),
    };
    let (width, height) = match format {
        1 => (128, 96),
        2 => (176, 144),
        _ => (
            4 * (1 + random.below(30) as usize),
            4 * (1 + random.below(30) as usize),
        ),
    };
    let mut writer = Writer {
        bits: BitWriter::default(),
        format,
        width,
        height,
        is_extended,
        is_intel: false,
        has_b_pictures: is_extended && random.one_in(3),
        features: Features::default(),
        kind: I,
        has_simple_pair: false,
        quant: 1,
        means: None,
        random,
    };
    writer.stream();
    writer.bits.bytes
}

impl Writer {
    fn stream(&mut self) {
        self.choose_features();
        if self.has_b_pictures {
            // FFmpeg only knows from the first one that frames have to wait.
            self.picture(B, 1, true);
        }
        self.picture(I, 2, true);
        for number in 1..5 {
            // FFmpeg takes everything after one of these for the same, unless there are
            // only headers of the first version. It reads other vectors than the standard
            // has if they are not limited.
            let can_pair = !self.is_extended || number == 4;
            let kind = match self.random.below(8) {
                0 => I,
                1..5 if can_pair => PAIR,
                _ => P,
            };
            let is_new = kind == I || self.random.one_in(3);
            if is_new && self.random.one_in(2) {
                self.choose_features();
            }
            let features = self.features;
            let has_pair = kind == PAIR && !features.overlaps && !features.reversible_vectors;
            let kind = if has_pair || kind == I { kind } else { P };
            self.picture(kind, 2 + 3 * number, is_new);
            for before in (1..3).rev() {
                if self.has_b_pictures && !has_pair && self.random.one_in(2) {
                    self.picture(B, 2 + 3 * number - before, true);
                }
            }
        }
    }

    fn choose_features(&mut self) {
        // FFmpeg does not go back to the usual quantiser for chroma, and other times are only
        // confusing.
        let Features {
            has_modified_quant,
            has_own_clock,
            ..
        } = self.features;
        let random = &mut self.random;
        let mut flag = |n| random.one_in(n);
        self.features = match self.is_extended {
            false => Features {
                long_vectors: flag(2),
                overlaps: flag(3),
                ..Features::default()
            },
            true => Features {
                reversible_vectors: flag(3),
                long_vectors: false,
                overlaps: flag(4),
                predicts_intra: flag(3),
                has_filter: flag(3),
                has_slices: flag(3),
                has_alternative_codes: flag(3),
                has_modified_quant: flag(3) || has_modified_quant,
                has_own_clock: flag(4) || has_own_clock,
                ..Features::default()
            },
        };
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    fn macroblocks(&self) -> usize {
        self.columns() * self.height.div_ceil(16)
    }

    fn largest_quant(&self) -> u32 {
        // Sums of predicted coefficients should not become too large.
        if self.features.predicts_intra { 8 } else { 31 }
    }

    fn picture(&mut self, kind: u32, time: u32, is_new: bool) {
        self.kind = kind;
        self.quant = 1 + self.random.below(self.largest_quant());
        self.bits.align();
        self.bits.put(0x20, 22);
        self.bits.put(time, 8);
        self.bits.put(0b10, 2);
        let screen = self.random.below(8);
        self.bits.put(screen, 3);
        let features = self.features;
        if self.is_extended {
            self.extended_header(is_new);
        } else {
            self.bits.put(self.format, 3);
            self.bits.flag(kind != I);
            self.bits.flag(features.long_vectors);
            self.bits.flag(false);
            self.bits.flag(features.overlaps);
            self.bits.flag(kind == PAIR);
            self.has_simple_pair = true;
            self.bits.put(self.quant, 5);
            self.bits.flag(false);
        }
        if kind == PAIR {
            let size = if features.has_own_clock { 7 } else { 5 };
            self.bits.put(self.random.below(1 << size), size);
        }
        for _ in 0..self.random.below(3) {
            let byte = self.random.below(255) + 1;
            self.bits.put(0x100 | byte, 9);
        }
        self.bits.flag(false);
        if features.has_slices {
            self.bits.flag(true);
            self.bits.put(0, self.address_bits());
            self.bits.flag(true);
        }
        self.contents();
    }

    /// Writes a picture of Sorenson Spark. `kind` is what the header has for it.
    fn spark_picture(&mut self, kind: u32) {
        self.kind = kind.min(P);
        self.quant = 1 + self.random.below(self.largest_quant());
        let has_sized_levels = !self.random.one_in(3);
        self.features = Features {
            is_undivided: true,
            has_sized_levels,
            ..Features::default()
        };
        self.bits.put(1, 17);
        self.bits.put(has_sized_levels.into(), 5);
        let time = self.random.below(256);
        self.bits.put(time, 8);
        let (width, height) = (self.width as u32, self.height as u32);
        let usual = SPARK_SIZES.iter().position(|&size| size == (width, height));
        match usual {
            Some(number) if !self.random.one_in(4) => self.bits.put(2 + number as u32, 3),
            _ if width.max(height) < 256 && self.random.one_in(2) => {
                self.bits.put(0, 3);
                self.bits.put(width, 8);
                self.bits.put(height, 8);
            }
            _ => {
                self.bits.put(1, 3);
                self.bits.put(width, 16);
                self.bits.put(height, 16);
            }
        }
        self.bits.put(kind, 2);
        let is_smoothed = self.random.one_in(2);
        self.bits.flag(is_smoothed);
        self.bits.put(self.quant, 5);
        for _ in 0..self.random.below(3) {
            let byte = self.random.below(256);
            self.bits.put(0x100 | byte, 9);
        }
        self.bits.flag(false);
        self.contents();
    }

    /// Writes a picture of Intel H.263.
    fn intel_picture(&mut self, kind: u32) {
        self.kind = kind;
        self.quant = 1 + self.random.below(31);
        let mut flag = |n| self.random.one_in(n);
        let features = Features {
            long_vectors: flag(2),
            overlaps: flag(3) && kind != PAIR,
            has_filter: flag(2) && self.is_extended,
            ..Features::default()
        };
        self.features = features;
        self.bits.put(0x20, 22);
        let time = self.random.below(256);
        self.bits.put(time, 8);
        self.bits.put(0b10000, 5);
        self.bits
            .put(if self.is_extended { 7 } else { self.format }, 3);
        self.bits.flag(kind != I);
        self.bits.flag(features.long_vectors);
        self.bits.flag(false);
        self.bits.flag(features.overlaps);
        // The other flag for it comes later.
        let is_first = kind == PAIR && (!self.is_extended || self.random.one_in(2));
        self.bits.flag(is_first);
        if self.is_extended {
            let format = [1, 2, 6, 6][self.random.below(4) as usize];
            self.bits.put(format, 3);
            self.bits.put(0, 2);
            self.bits.flag(features.has_filter);
            self.bits.flag(false);
            self.bits.flag(kind == PAIR);
            self.bits.put(1, 10);
            if format == 6 {
                let aspect = [1, 2, 3, 4, 5, 15][self.random.below(6) as usize];
                self.bits.put(aspect, 4);
                let size = [self.width, self.height].map(|size| size as u32 / 4);
                self.bits.put(size[0], 9);
                self.bits.flag(true);
                self.bits.put(1 + size[1], 9);
                if aspect == 15 {
                    self.bits.put(0x0c0b, 16);
                }
            }
        }
        self.bits.put(self.quant, 5);
        self.bits.flag(false);
        if kind == PAIR {
            self.bits.put(self.random.below(32), 5);
        }
        for _ in 0..self.random.below(3) {
            let byte = self.random.below(255) + 1;
            self.bits.put(0x100 | byte, 9);
        }
        self.bits.flag(false);
        self.contents();
    }

    fn address_bits(&self) -> u32 {
        match self.macroblocks() {
            ..=48 => 6,
            49..=99 => 7,
            _ => 9,
        }
    }

    fn extended_header(&mut self, is_new: bool) {
        let features = self.features;
        self.bits.put(7, 3);
        self.bits.put(is_new.into(), 3);
        if is_new {
            self.bits.put(self.format, 3);
            for flag in [
                features.has_own_clock,
                features.reversible_vectors,
                false,
                features.overlaps,
                features.predicts_intra,
                features.has_filter,
                features.has_slices,
                false,
                false,
                features.has_alternative_codes,
                features.has_modified_quant,
            ] {
                self.bits.flag(flag);
            }
            self.bits.put(0b1000, 4);
        }
        self.has_simple_pair = false;
        self.bits.put(self.kind, 3);
        self.bits.put(0, 2);
        let rounds_down = matches!(self.kind, P | PAIR) && self.random.one_in(2);
        self.bits.flag(rounds_down);
        self.bits.put(0b0010, 4);
        if is_new && self.format == 6 {
            let aspect = [1, 2, 3, 4, 5, 15][self.random.below(6) as usize];
            self.bits.put(aspect, 4);
            self.bits.put(self.width as u32 / 4 - 1, 9);
            self.bits.flag(true);
            self.bits.put(self.height as u32 / 4, 9);
            if aspect == 15 {
                self.bits.put(0x0c0b, 16);
            }
        }
        if features.has_own_clock {
            if is_new {
                self.bits.put(100, 8);
            }
            self.bits.put(0, 2);
        }
        if is_new && features.reversible_vectors {
            match self.random.one_in(2) {
                true => self.bits.flag(true),
                false => self.bits.put(1, 2),
            }
        }
        if is_new && features.has_slices {
            self.bits.put(0, 2);
        }
        if self.kind == B {
            self.bits.put(0x21, 8);
        }
        self.bits.put(self.quant, 5);
    }

    fn contents(&mut self) {
        let columns = self.columns();
        for index in 0..self.macroblocks() {
            let is_row = index % columns == 0;
            // FFmpeg would look for vectors in the header of the next slice if blocks
            // overlap. It can also change a vector before a slice, which B pictures use.
            let is_free = self.features.has_slices && !self.features.overlaps;
            let can_start = !self.features.is_undivided
                && match is_free && !self.has_b_pictures {
                    true => self.random.one_in(6),
                    false => is_row && self.random.one_in(2),
                };
            if index > 0 && can_start {
                self.slice(index);
            }
            match self.kind {
                B => self.b_macroblock(),
                _ => self.macroblock((index + 1) % columns == 0),
            }
        }
        self.bits.align();
    }

    fn slice(&mut self, index: usize) {
        if self.features.has_slices || self.random.one_in(2) {
            self.bits.align();
        }
        self.quant = 1 + self.random.below(self.largest_quant());
        self.bits.put(1, 17);
        if self.features.has_slices {
            self.bits.flag(true);
            self.bits.put(index as u32, self.address_bits());
            self.bits.put(self.quant, 5);
            self.bits.flag(true);
            self.bits.put(1, 2);
        } else {
            self.bits.put((index / self.columns()) as u32, 5);
            self.bits.put(1, 2);
            self.bits.put(self.quant, 5);
        }
    }

    fn change_quant(&mut self) {
        let most = self.largest_quant();
        if !self.features.has_modified_quant {
            let allowed = |change: i32| (1..=most as i32).contains(&(self.quant as i32 + change));
            let code = self.random.below(4);
            let code = (0..4)
                .map(|i| (code + i) % 4)
                .find(|&code| allowed([-1, -2, 1, 2][code as usize]));
            let code = code.expect("one of them works");
            self.quant = (self.quant as i32 + [-1, -2, 1, 2][code as usize]) as u32;
            self.bits.put(code, 2);
            return;
        }
        let up = self.random.below(2);
        let step = QUANT_STEPS[up as usize][self.quant as usize].into();
        if self.random.one_in(2) && step <= most {
            self.bits.put(0b10 | up, 2);
            self.quant = step;
        } else {
            self.quant = 1 + self.random.below(most);
            self.bits.put(self.quant, 6);
        }
    }

    fn macroblock(&mut self, is_last_of_row: bool) {
        while self.random.one_in(20) {
            if self.kind != I {
                self.bits.flag(false);
            }
            let codes: &[_] = match self.kind {
                I => &shared::PATTERNS_I,
                _ => &shared::PATTERNS_P,
            };
            self.bits.code(codes, shared::STUFFING);
        }
        let chroma = self.random.below(4) as u16;
        let has_quant = self.random.one_in(5);
        let quant = if has_quant { shared::QUANT } else { 0 };
        if self.kind == I {
            let pattern = shared::INTRA | quant | chroma;
            self.bits.code(&shared::PATTERNS_I, pattern);
            self.intra(chroma, has_quant);
            return;
        }
        // With overlapping blocks, FFmpeg looks at the vectors of the next macroblock too
        // early. It gets them right only after one with four vectors.
        let can_skip = !self.features.overlaps || is_last_of_row;
        let is_skipped = can_skip && self.random.one_in(4);
        self.bits.flag(is_skipped);
        if is_skipped {
            return;
        }
        if self.random.one_in(4) {
            let pattern = shared::INTRA | quant | chroma;
            self.bits.code(&shared::PATTERNS_P, pattern);
            self.intra(chroma, has_quant);
            return;
        }
        let has_four = !can_skip || self.random.one_in(3);
        let four = if has_four { shared::FOUR } else { 0 };
        self.bits.code(&shared::PATTERNS_P, four | quant | chroma);
        let (other_blocks, other_vectors) = self.pair();
        let blocks = self.blocks(chroma);
        if has_quant {
            self.change_quant();
        }
        for _ in 0..if has_four { 4 } else { 1 } {
            self.vector();
        }
        if other_vectors {
            self.vector();
        }
        self.inter_blocks(blocks);
        self.inter_blocks(other_blocks);
    }

    /// Says which blocks and vectors there are for the B picture that comes with this one.
    fn pair(&mut self) -> (u16, bool) {
        if self.kind != PAIR {
            return (0, false);
        }
        let (mut has_blocks, mut has_vectors) = (false, false);
        if self.has_simple_pair {
            has_vectors = self.random.one_in(2);
            self.bits.flag(has_vectors);
            if has_vectors {
                has_blocks = self.random.one_in(2);
                self.bits.flag(has_blocks);
            }
            if has_blocks && self.is_intel && self.is_extended {
                has_vectors = self.random.one_in(2);
                self.bits.flag(!has_vectors);
            }
        } else {
            let ones = self.random.below(6);
            self.bits.put((1 << ones) - 1, ones);
            if ones < 5 {
                self.bits.flag(false);
            }
            has_blocks |= !ones.is_multiple_of(2);
            has_vectors |= ones == 2 || ones == 3;
        }
        let mut blocks = 0;
        if has_blocks {
            blocks = self.random.below(64) as u16;
            self.bits.put(blocks.into(), 6);
        }
        (blocks, has_vectors)
    }

    fn blocks(&mut self, chroma: u16) -> u16 {
        let luma = self.random.below(16) as u16;
        let is_same = self.features.has_alternative_codes && chroma == 3;
        let code = if is_same { luma } else { luma ^ 15 };
        self.bits.code(&shared::PATTERNS_LUMA, code);
        luma << 2 | chroma
    }

    fn vector(&mut self) {
        if !self.features.reversible_vectors {
            for _ in 0..2 {
                let most = [2, 8, 33][self.random.below(3) as usize];
                let value = self.random.below(most) as u16;
                self.bits.code(&shared::MOTION_CODES, value);
                if value > 0 {
                    self.bits.put(self.random.below(2), 1);
                }
            }
            return;
        }
        let range = [2, 10, 60][self.random.below(3) as usize];
        let vector = [0; 2].map(|_| self.random.signed(range));
        for value in vector {
            self.bits.flag(value == 0);
            if value == 0 {
                continue;
            }
            let number = value.unsigned_abs() << 1 | u32::from(value < 0);
            for place in (0..number.ilog2()).rev() {
                self.bits.put(number >> place & 1, 1);
                self.bits.flag(place > 0);
            }
        }
        if vector == [1; 2] {
            self.bits.flag(true);
        }
    }

    fn intra(&mut self, chroma: u16, has_quant: bool) {
        if self.features.predicts_intra {
            let is_predicted = self.random.one_in(2);
            self.bits.flag(is_predicted);
            if is_predicted {
                self.bits.put(self.random.below(2), 1);
            }
        }
        let (other_blocks, other_vectors) = self.pair();
        let luma = self.random.below(16) as u16;
        self.bits.code(&shared::PATTERNS_LUMA, luma);
        if has_quant {
            self.change_quant();
        }
        if self.kind == PAIR {
            self.vector();
        }
        if other_vectors {
            self.vector();
        }
        let blocks = luma << 2 | chroma;
        for block in 0..6usize {
            let is_coded = blocks >> (5 - block) & 1 != 0;
            if self.features.predicts_intra {
                if is_coded {
                    self.coefficients(&COEFFICIENTS_INTRA, 0, 2);
                }
                continue;
            }
            if let Some(means) = &mut self.means {
                let (mean, is_first) = &mut means[block.saturating_sub(3)];
                if !std::mem::take(is_first) {
                    let range = [1, 9, 255][self.random.below(3) as usize];
                    let change = self.random.signed(range) as u8;
                    *mean = mean.wrapping_add(change);
                    let codes = mean_codes(block > 3);
                    let codes = codes.iter().filter(|code| code.2 == change.into());
                    let codes: Vec<_> = codes.collect();
                    let &(code, length, _) = codes[self.random.below(codes.len() as u32) as usize];
                    self.bits.put(code, length.into());
                }
            } else {
                let dc = loop {
                    let dc = self.random.below(255) + 1;
                    if dc != 128 {
                        break dc;
                    }
                };
                self.bits.put(dc, 8);
            }
            if is_coded {
                self.coefficients(&shared::COEFFICIENTS_INTER, 1, 2047);
            }
        }
        self.inter_blocks(other_blocks);
    }

    fn inter_blocks(&mut self, blocks: u16) {
        for _ in 0..blocks.count_ones() {
            // Both kinds have the same codes for other coefficients, but only these fit in
            // any case.
            let codes = match self.features.has_alternative_codes && self.random.one_in(2) {
                true => &COEFFICIENTS_INTRA,
                false => &shared::COEFFICIENTS_INTER,
            };
            self.coefficients(codes, 0, 2047);
        }
    }

    fn coefficients(&mut self, codes: &[(u32, u8, u16); 103], first: usize, most: i32) {
        let mut next = first;
        let quant = self.quant as i32;
        let most = most.min((2047 - quant) / (2 * quant));
        // Many large coefficients together would be too much for 16 bits.
        let mut room = 3000 / quant;
        loop {
            let event = codes[self.random.below(103) as usize].2;
            let (is_last, run, level) = split(event);
            if event == shared::ESCAPE {
                let is_last = self.random.one_in(4);
                let run = self.random.below(12) as usize;
                let level = self.random.signed(most);
                let is_sized = self.features.has_sized_levels;
                let is_plain = self.features.has_plain_levels;
                let has_zeros = !is_sized && !is_plain && level.abs() > 127 && level & 31 == 0;
                let end = if is_last { 64 } else { 63 };
                if next + run >= end || level == 0 || has_zeros || level.abs() > room {
                    continue;
                }
                self.bits.code(codes, event);
                let is_long = is_sized && (level.abs() > 63 || self.random.one_in(4));
                if is_sized {
                    self.bits.flag(is_long);
                }
                self.bits.flag(is_last);
                self.bits.put(run as u32, 6);
                if is_sized {
                    let size = if is_long { 11 } else { 7 };
                    self.bits.put(level as u32 & ((1 << size) - 1), size);
                } else if level.abs() < 128 {
                    self.bits.put(level as u32 & 0xff, 8);
                } else if is_plain {
                    self.bits.put(0x80, 8);
                    self.bits.put(level as u32 & 0xfff, 12);
                } else {
                    self.bits.put(0x80, 8);
                    self.bits.put(level as u32 & 31, 5);
                    self.bits.put(level as u32 >> 5 & 63, 6);
                }
                next += run + 1;
                room -= level.abs();
                if is_last {
                    return;
                }
                continue;
            }
            // One more has to fit in after this one, unless it is the last.
            let end = if is_last { 64 } else { 63 };
            if next + run >= end || i32::from(level) > most.min(room).max(1) {
                continue;
            }
            self.bits.code(codes, event);
            self.bits.put(self.random.below(2), 1);
            next += run + 1;
            room -= i32::from(level);
            if is_last {
                return;
            }
            if next > 60 {
                let event = shared::event(true, 0, 1);
                self.bits.code(codes, event);
                self.bits.flag(false);
                return;
            }
        }
    }

    fn b_macroblock(&mut self) {
        while self.random.one_in(20) {
            self.bits.code(&TYPES_B, STUFFING);
        }
        let kind = loop {
            let kind = TYPES_B[self.random.below(15) as usize].2;
            if kind != STUFFING {
                break kind;
            }
        };
        self.bits.code(&TYPES_B, kind);
        let mut blocks = 0;
        if kind & BLOCKS != 0 {
            let chroma = self.random.below(4) as u16;
            self.bits.code(&PATTERNS_CHROMA_B, chroma);
            if kind & INTRA != 0 {
                self.intra(chroma, kind & QUANT != 0);
                return;
            }
            blocks = self.blocks(chroma);
        }
        if kind & QUANT != 0 {
            self.change_quant();
        }
        for _ in 0..(kind & BOTH).count_ones() {
            self.vector();
        }
        self.inter_blocks(blocks);
    }
}

fn decode(stream: &[u8]) -> Vec<Frame> {
    let mut decoder = Decoder::new(Codec::H263);
    for (number, packet) in packets(Codec::H263, stream).enumerate() {
        // A B picture can come first, and then there is nothing to predict it from.
        if let Err(error) = decoder.decode(packet, None) {
            assert_eq!(number, 0, "packet {number}: {error}");
        }
    }
    decoder.flush();
    std::iter::from_fn(|| decoder.next_frame()).collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_h263_matches_ffmpeg() {
    let options = ["-cpuflags", "0", "-f", "h263", "-idct", "simple"];
    compare("h263", &options, write, decode);
}

/// The size and the packets of a video in Sorenson Spark.
fn write_spark(seed: u64) -> ((usize, usize), Vec<Vec<u8>>) {
    let mut random = Random::new(seed);
    let (width, height) = match random.one_in(4) {
        true => SPARK_SIZES[random.below(5) as usize],
        false => (1 + random.below(130), 1 + random.below(130)),
    };
    let size = (width as usize, height as usize);
    let mut writer = Writer {
        bits: BitWriter::default(),
        format: 0,
        width: size.0,
        height: size.1,
        is_extended: false,
        is_intel: false,
        has_b_pictures: false,
        features: Features::default(),
        kind: I,
        has_simple_pair: false,
        quant: 1,
        means: None,
        random,
    };
    let packets = (0..6).map(|number| {
        // Nothing is predicted from pictures of kind 2.
        let kind = match writer.random.below(8) {
            _ if number == 0 => 0,
            0 => 0,
            // FFmpeg leaves out a picture of kind 2 if it is the second one.
            6.. if number > 1 => 2,
            _ => 1,
        };
        writer.spark_picture(kind);
        std::mem::take(&mut writer.bits).bytes
    });
    let packets = packets.collect();
    (size, packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_spark_matches_ffmpeg() {
    for_each_seed("spark.avi", |seed, path| {
        let (size, packets) = write_spark(seed);
        let file = avi(*b"FLV1", size, &[], &packets);
        std::fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::SorensonSpark, &file);
        // With vector instructions, FFmpeg's transform can overflow.
        let options = ["-cpuflags", "0", "-idct", "simple"];
        (frames, ffmpeg(path, &options))
    });
}

/// The size and the packets of a video in Intel H.263.
fn write_intel(seed: u64) -> ((usize, usize), Vec<Vec<u8>>) {
    let mut random = Random::new(seed);
    let is_extended = random.one_in(2);
    let format = 1 + random.below(2);
    let size = match is_extended {
        true => [(); 2].map(|()| 1 + random.below(130) as usize).into(),
        false => [(128, 96), (176, 144)][format as usize - 1],
    };
    let mut writer = Writer {
        bits: BitWriter::default(),
        format,
        width: size.0,
        height: size.1,
        is_extended,
        is_intel: true,
        has_b_pictures: false,
        features: Features::default(),
        kind: I,
        has_simple_pair: true,
        quant: 1,
        means: None,
        random,
    };
    let mut packets = Vec::new();
    for number in 0..6 {
        if number > 0 && writer.random.one_in(6) {
            packets.push(vec![0; 8]);
        }
        let kind = match writer.random.below(8) {
            _ if number == 0 => I,
            0 => I,
            1..4 => PAIR,
            _ => P,
        };
        writer.intel_picture(kind);
        packets.push(std::mem::take(&mut writer.bits).bytes);
    }
    (size, packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_intel_matches_ffmpeg() {
    for_each_seed("intel.avi", |seed, path| {
        let (size, packets) = write_intel(seed);
        let file = avi(*b"I263", size, &[], &packets);
        std::fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::IntelH263, &file);
        // With vector instructions, FFmpeg's transform can overflow.
        let options = ["-cpuflags", "0", "-idct", "simple"];
        (frames, ffmpeg(path, &options))
    });
}

/// What all packets of a video in RealVideo have in common.
struct Real {
    is_first_version: bool,
    /// The second and the third part of the version.
    minor: u32,
    micro: u32,
    has_long_vectors: bool,
    size_bits: u32,
    size_number: u32,
}

impl Writer {
    /// Writes a packet of RealVideo.
    fn real_picture(&mut self, real: &Real, kind: u32, time: u32) -> Vec<u8> {
        self.kind = kind;
        self.features = match real.is_first_version {
            true => Features {
                long_vectors: real.has_long_vectors,
                overlaps: real.micro == 2,
                has_plain_levels: true,
                ..Features::default()
            },
            false => Features {
                long_vectors: real.has_long_vectors,
                predicts_intra: kind == I,
                has_filter: true,
                has_modified_quant: true,
                ..Features::default()
            },
        };
        let (columns, count) = (self.columns(), self.macroblocks());
        let rounds_down = self.random.one_in(2);
        // FFmpeg looks for vectors in the next slice too early if blocks overlap. It can also
        // change a vector before a slice, which B pictures use.
        let is_free = !self.features.overlaps && !self.has_b_pictures;
        let mut parts = Vec::new();
        let mut first = 0;
        while first < count {
            let end = (first + 1..count).find(|index| {
                (is_free || index % columns == 0)
                    && self.random.one_in(if is_free { 20 } else { 4 })
            });
            let end = end.unwrap_or(count);
            self.quant = 1 + self.random.below(self.largest_quant());
            match real.is_first_version {
                true => self.first_real_header(real, first, end),
                false => self.second_real_header(real, first, time, rounds_down),
            }
            let mut ends = Vec::new();
            for index in first..end {
                match kind {
                    B => self.b_macroblock(),
                    _ => self.macroblock((index + 1) % columns == 0),
                }
                ends.push(self.bits.len());
            }
            self.bits.align();
            let slice = std::mem::take(&mut self.bits).bytes;
            // Slices can be divided for the network too, but not where it looks like the end.
            let cut = self.random.below(slice.len() as u32) as usize;
            let last = ends.iter().rfind(|&&end| end <= 8 * cut);
            // FFmpeg does not see the end right after the macroblock that is in both parts.
            let before = ends.iter().rev().nth(1);
            let last = last.filter(|_| before.is_some_and(|&before| 8 * cut < before));
            let can_cut = last.is_some_and(|&last| {
                (last..8 * cut).any(|at| slice[at / 8] >> (7 - at % 8) & 1 != 0)
            });
            if can_cut && self.random.one_in(3) {
                parts.extend([slice[..cut].to_vec(), slice[cut..].to_vec()]);
            } else {
                parts.push(slice);
            }
            first = end;
        }
        real_packet(&parts)
    }

    fn first_real_header(&mut self, real: &Real, first: usize, end: usize) {
        self.bits.flag(true);
        self.bits.flag(self.kind == P);
        self.bits.flag(false);
        self.bits.put(self.quant, 5);
        self.means = None;
        if self.kind == I && real.micro > 0 {
            let means = [0; 3].map(|_| (self.random.below(256) as u8, true));
            for (mean, _) in means {
                self.bits.put(mean.into(), 8);
            }
            self.means = Some(means);
        }
        let has_place = first > 0 || self.random.one_in(2);
        if has_place {
            self.bits.put((first % self.columns()) as u32, 6);
            self.bits.put((first / self.columns()) as u32, 6);
            self.bits.put((end - first) as u32, 12);
        }
        let unknown = self.random.below(7) + 1;
        self.bits.put(unknown, 3);
    }

    fn second_real_header(&mut self, real: &Real, first: usize, time: u32, rounds_down: bool) {
        self.bits.put([1, 2, 0, 3][self.kind as usize], 2);
        self.bits.flag(false);
        self.bits.put(self.quant, 5);
        if real.minor >= 2 {
            let is_smoothed = self.random.one_in(2);
            self.bits.flag(is_smoothed);
            self.bits.put(time, 13);
        } else {
            self.bits.put(time & 0xff, 8);
        }
        self.bits.put(real.size_number, real.size_bits);
        self.bits.put(first as u32, self.address_bits());
        self.bits.flag(rounds_down);
    }
}

/// An AVI file with RealVideo 1 or 2, and whether FFmpeg never shows its last frame.
fn write_real(seed: u64, is_first_version: bool) -> (Vec<u8>, bool) {
    let mut random = Random::new(seed);
    let mut real = Real {
        is_first_version,
        minor: random.below(4),
        micro: [0, 2, 3][random.below(3) as usize],
        has_long_vectors: random.one_in(3),
        size_bits: 0,
        size_number: 0,
    };
    let mut size = [0; 2].map(|_| 1 + random.below(130));
    let mut config = vec![0, 0, 0, real.has_long_vectors.into()];
    let major = if is_first_version { 1 } else { 2 };
    config.extend((major << 28 | real.minor << 20 | real.micro << 12).to_be_bytes());
    let container = size.map(|size| size as usize);
    if !is_first_version && random.one_in(3) {
        let most = 1 + random.below(3);
        config[1] = most as u8;
        real.size_bits = most.ilog2() + 1;
        real.size_number = random.below(most + 1);
        for number in 1..=most {
            let other = [0; 2].map(|_| 1 + random.below(32));
            config.extend(other.map(|size| size as u8));
            if number == real.size_number {
                size = other.map(|size| 4 * size);
            }
        }
    }
    let has_late_pictures = !is_first_version && real.minor >= 2;
    let mut writer = Writer {
        bits: BitWriter::default(),
        format: 0,
        width: size[0] as usize,
        height: size[1] as usize,
        is_extended: false,
        is_intel: false,
        has_b_pictures: has_late_pictures && random.one_in(2),
        features: Features::default(),
        kind: I,
        has_simple_pair: false,
        quant: 1,
        means: None,
        random,
    };
    // The time starts again from 0 at some point.
    let mut time = writer.random.below(0x2000);
    let mut packets = Vec::new();
    for number in 0..5 {
        let step = 2 + writer.random.below(30);
        let last = time;
        time += step;
        let kind = if number == 0 || writer.random.one_in(5) {
            I
        } else {
            P
        };
        packets.push(writer.real_picture(&real, kind, time & 0x1fff));
        for part in 1..step.min(4) {
            if writer.has_b_pictures && number > 0 && writer.random.one_in(3) {
                packets.push(writer.real_picture(&real, B, (last + part) & 0x1fff));
            }
        }
    }
    let fourcc = if is_first_version { *b"RV10" } else { *b"RV20" };
    let file = avi(fourcc, (container[0], container[1]), &config, &packets);
    (file, has_late_pictures)
}

fn compare_real(extension: &str, codec: Codec) {
    for_each_seed(extension, |seed, path| {
        let (file, is_cut) = write_real(seed, codec == Codec::RealVideo1);
        std::fs::write(path, &file).unwrap();
        let frames = decode_avi(codec, &file);
        // FFmpeg does not know these names in AVI files.
        let name = if codec == Codec::RealVideo1 {
            "rv10"
        } else {
            "rv20"
        };
        let options = ["-cpuflags", "0", "-idct", "simple", "-c:v", name];
        let mut expected = ffmpeg(path, &options);
        if is_cut {
            expected.extend(raw(frames.last().unwrap()));
        }
        (frames, expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_real1_matches_ffmpeg() {
    compare_real("real1.avi", Codec::RealVideo1);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_real2_matches_ffmpeg() {
    compare_real("real2.avi", Codec::RealVideo2);
}
