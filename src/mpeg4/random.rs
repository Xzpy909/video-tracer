//! Writes MPEG-4 streams with random contents.

use super::headers::address_bits;
use super::macroblocks::{CODES, split};
use super::tables::*;
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

const I: u32 = 0;
const P: u32 = 1;
const B: u32 = 2;
const S: u32 = 3;

/// What encoders say about themselves. Decoders follow the bugs of some.
const XVID: [&str; 4] = ["XviD0001", "XviD0012", "XviD0032", "XviD0064"];
const OTHERS: [&str; 11] = [
    "",
    "DivX400b100",
    "DivX500b413",
    "DivX501b481",
    "DivX503b1393",
    "DivX503b1900",
    "Lavc52.20.0",
    "FFmpeg0.4.6b4600",
    "FFmpeg0.4.8b4653",
    "FFmpeg0.4.8b4660",
    "FFmpeg0.4.9b4700",
];

struct Writer {
    random: Random,
    bits: BitWriter,

    // The stream.
    columns: usize,
    rows: usize,
    increment_bits: u32,
    is_interlaced: bool,
    /// The number of points for global motion.
    sprite: Option<u32>,
    encoder: &'static str,
    has_matrices: bool,
    has_packets: bool,
    is_partitioned: bool,
    has_reversible_codes: bool,

    // The current picture.
    kind: u32,
    increment: u32,
    vector_codes: [u32; 2],
    dc_threshold: u32,
    /// Which macroblocks are skipped in the last picture that is not a B picture.
    skipped: Vec<bool>,

    /// The first macroblock of the packet.
    first: usize,
    quant: u32,
    /// How often the first coefficient became much larger in this picture.
    jumps: u32,
}

/// A macroblock in a packet with data partitioning.
struct Part {
    pattern: u16,
    luma: u16,
}

fn write(encoders: &[&'static str], seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let is_partitioned = random.one_in(4);
    let sprite = match !is_partitioned && random.one_in(3) {
        true => Some(random.below(4)),
        false => None,
    };
    let encoder = encoders[random.below(encoders.len() as u32) as usize];
    let mut writer = Writer {
        encoder,
        bits: BitWriter::default(),
        columns: 2 + random.below(5) as usize,
        rows: 1 + random.below(5) as usize,
        increment_bits: 5,
        is_interlaced: !is_partitioned && random.one_in(3),
        sprite,
        has_matrices: random.one_in(2),
        has_packets: is_partitioned || random.one_in(3),
        is_partitioned,
        has_reversible_codes: is_partitioned && random.one_in(2),
        kind: I,
        increment: 0,
        vector_codes: [1; 2],
        dc_threshold: 0,
        skipped: Vec::new(),
        quant: 1,
        first: 0,
        jumps: 0,
        random,
    };
    writer.stream();
    writer.bits.bytes
}

impl Writer {
    fn stream(&mut self) {
        self.layer();
        self.bits.start_code(super::USER_DATA);
        self.bits.bytes.extend(self.encoder.bytes());
        self.picture(I, 0);
        for number in 1..6 {
            let kind = match self.random.below(6) {
                0 => I,
                1..=3 if self.sprite.is_some() => S,
                _ => P,
            };
            self.picture(kind, 3 * number);
            for before in (1..3).rev() {
                // The first one tells how long a frame is, which counts for fields.
                let is_needed = self.is_interlaced && before == 2;
                if is_needed || self.random.one_in(2) {
                    self.picture(B, 3 * number - before);
                }
            }
        }
    }

    fn layer(&mut self) {
        self.bits.start_code(super::FIRST_LAYER);
        self.bits.flag(true);
        self.bits.put(17, 8);
        self.bits.flag(true);
        self.bits.put(2, 4);
        self.bits.put(1, 3);
        self.bits.put(1, 4);
        // 4:2:0, and there can be B pictures.
        self.bits.flag(true);
        self.bits.put(1, 2);
        self.bits.flag(false);
        self.bits.flag(false);
        self.bits.put(0, 2);
        self.bits.flag(true);
        // The number of units in a second.
        self.bits.put(30, 16);
        self.bits.flag(true);
        self.bits.flag(false);
        self.bits.flag(true);
        // The size does not have to be a multiple of 16.
        let width = (16 * self.columns) as u32 - 2 * self.random.below(8);
        // With fields, chroma has two of them too.
        let step = if self.is_interlaced { 4 } else { 2 };
        let height = (16 * self.rows) as u32 - step * self.random.below(16 / step);
        for size in [width, height] {
            self.bits.put(size, 13);
            self.bits.flag(true);
        }
        self.bits.flag(self.is_interlaced);
        self.bits.flag(true);
        self.bits.put(if self.sprite.is_some() { 2 } else { 0 }, 2);
        if let Some(points) = self.sprite {
            self.bits.put(points, 6);
            // With the transform of Xvid, FFmpeg has to use its fast ways, and
            // those are only right for this one.
            let accuracy = match XVID.contains(&self.encoder) {
                true => 3,
                false => self.random.below(4),
            };
            self.bits.put(accuracy, 2);
            self.bits.flag(false);
        }
        self.bits.flag(false);
        self.bits.flag(self.has_matrices);
        if self.has_matrices {
            for _ in 0..2 {
                self.maybe_matrix();
            }
        }
        let has_quarter_pixels = self.random.one_in(2);
        self.bits.flag(has_quarter_pixels);
        self.bits.flag(true);
        self.bits.flag(!self.has_packets);
        self.bits.flag(self.is_partitioned);
        if self.is_partitioned {
            self.bits.flag(self.has_reversible_codes);
        }
        self.bits.put(0, 3);
        self.end_section();
    }

    fn maybe_matrix(&mut self) {
        let has_matrix = self.random.one_in(2);
        self.bits.flag(has_matrix);
        if !has_matrix {
            return;
        }
        let count = 1 + self.random.below(64);
        for i in 0..count {
            // The first one is not used for intra blocks.
            let value = if i == 0 { 8 } else { 8 + self.random.below(40) };
            self.bits.put(value, 8);
        }
        if count < 64 {
            self.bits.put(0, 8);
        }
    }

    /// Fills the last byte with a 0 and then ones, or adds a whole one.
    fn end_section(&mut self) {
        self.bits.flag(false);
        while !self.bits.is_aligned() {
            self.bits.flag(true);
        }
    }

    fn picture(&mut self, kind: u32, increment: u32) {
        self.jumps = 0;
        self.kind = kind;
        self.increment = increment;
        self.bits.start_code(super::PICTURE);
        self.bits.put(kind, 2);
        self.bits.flag(false);
        self.bits.flag(true);
        self.bits.put(increment, self.increment_bits);
        self.bits.flag(true);
        self.bits.flag(true);
        if matches!(kind, P | S) {
            let rounds_down = self.random.one_in(2);
            self.bits.flag(rounds_down);
        }
        let threshold = match self.is_partitioned {
            true => 0,
            false => self.random.below(8),
        };
        self.dc_threshold = DC_THRESHOLDS[threshold as usize].into();
        self.bits.put(threshold, 3);
        if self.is_interlaced {
            // Which field is first, and the scan.
            let value = self.random.below(4);
            self.bits.put(value, 2);
        }
        if kind == S {
            self.warp();
        }
        self.random_quant();
        self.vector_codes = [1; 2];
        let directions = [0, 1, 2, 1][kind as usize];
        for direction in 0..directions {
            let code = 1 + self.random.below(3);
            self.vector_codes[direction] = code;
            self.bits.put(code, 3);
        }
        if kind != B {
            self.skipped = vec![false; self.columns * self.rows];
        }
        self.packets();
        self.end_section();
    }

    fn random_quant(&mut self) {
        self.quant = match self.random.one_in(4) {
            true => 1 + self.random.below(31),
            false => 1 + self.random.below(12),
        };
        self.bits.put(self.quant, 5);
    }

    /// How far the corners of the picture move.
    fn warp(&mut self) {
        for _ in 0..self.sprite.unwrap_or(0) {
            for axis in 0..2 {
                let value = self.random.signed(40);
                let size = 32 - value.unsigned_abs().leading_zeros();
                self.bits.code(&WARPING_SIZES, size as u16);
                self.difference(value, size);
                if axis == 1 || self.encoder != "DivX500b413" {
                    self.bits.flag(true);
                }
            }
        }
    }

    /// Writes a number whose size is known.
    fn difference(&mut self, value: i32, size: u32) {
        let value = match value < 0 {
            true => value + (1 << size) - 1,
            false => value,
        };
        self.bits.put(value as u32, size);
    }

    fn packets(&mut self) {
        let count = self.columns * self.rows;
        let mut start = 0;
        while start < count {
            self.first = start;
            if start > 0 {
                self.packet_header(start);
            }
            let mut end = count;
            if self.has_packets {
                end = start + 1 + self.random.below((count - start) as u32) as usize;
                if self.kind == B {
                    // Vectors of fields are not predicted in the same way by all
                    // decoders if a packet starts inside of a row. It cannot start
                    // with something that is not there either.
                    end = end.next_multiple_of(self.columns);
                    while end < count && self.skipped[end] {
                        end += self.columns;
                    }
                    end = end.min(count);
                }
            }
            match self.is_partitioned && self.kind != B {
                true => self.parts(start..end),
                false => (start..end).for_each(|index| self.macroblock(index)),
            }
            start = end;
        }
    }

    fn packet_header(&mut self, first: usize) {
        self.end_section();
        let zeros = match self.kind {
            I => 16,
            B => 15 + self.vector_codes[0].max(self.vector_codes[1]).max(2),
            _ => 15 + self.vector_codes[0],
        };
        self.bits.put(1, zeros + 1);
        let size = address_bits(self.columns * self.rows);
        self.bits.put(first as u32, size);
        self.random_quant();
        // FFmpeg complains about global motion here.
        let has_header = self.kind != S && self.random.one_in(3);
        self.bits.flag(has_header);
        if has_header {
            self.bits.flag(false);
            self.bits.flag(true);
            self.bits.put(self.increment, self.increment_bits);
            self.bits.flag(true);
            self.bits.put(self.kind, 2);
            self.bits.put(0, 3);
            for direction in 0..self.kind as usize {
                self.bits.put(self.vector_codes[direction], 3);
            }
        }
    }

    fn macroblock(&mut self, index: usize) {
        if self.kind == B {
            return self.b_macroblock(index);
        }
        let Some(pattern) = self.pattern(index) else {
            return;
        };
        let luma = self.random.below(16) as u16;
        if pattern & INTRA != 0 {
            let is_predicted = self.random.one_in(2);
            self.bits.flag(is_predicted);
            self.bits.code(&PATTERNS_LUMA, luma);
            let has_dc = self.quant < self.dc_threshold;
            self.maybe_quant(pattern);
            if self.is_interlaced {
                self.random_flag();
            }
            for block in 0..6 {
                if has_dc {
                    self.dc(block);
                }
                if (luma << 2 | pattern & 3) >> (5 - block) & 1 != 0 {
                    self.block(0, usize::from(has_dc));
                }
            }
            return;
        }
        let is_global = self.maybe_global(pattern);
        self.bits.code(&PATTERNS_LUMA, luma ^ 15);
        self.maybe_quant(pattern);
        let blocks = luma << 2 | pattern & 3;
        if self.is_interlaced && blocks != 0 {
            self.random_flag();
        }
        if pattern & FOUR != 0 {
            self.vectors(4, 0);
        } else if !is_global {
            let has_fields = self.is_interlaced && self.random_flag();
            if has_fields {
                self.random_flag();
                self.random_flag();
            }
            self.vectors(1 + usize::from(has_fields), 0);
        }
        self.inter_blocks(blocks);
    }

    fn random_flag(&mut self) -> bool {
        let value = self.random.one_in(2);
        self.bits.flag(value);
        value
    }

    /// Writes `mcbpc`, if the macroblock is not skipped.
    fn pattern(&mut self, index: usize) -> Option<u16> {
        let codes = match self.kind {
            I => &PATTERNS_I[..],
            _ => &PATTERNS_P[..],
        };
        while self.random.one_in(12) {
            if self.kind != I {
                self.bits.flag(false);
            }
            self.bits.code(codes, STUFFING);
        }
        if self.kind != I {
            let is_skipped = self.random.one_in(4);
            self.bits.flag(is_skipped);
            if is_skipped {
                // With global motion it is not the same as before.
                self.skipped[index] = self.kind == P;
                return None;
            }
        }
        let pattern = loop {
            let pattern = codes[self.random.below(codes.len() as u32) as usize].2;
            let is_boring = self.kind != I && pattern & INTRA != 0;
            // Here FFmpeg damages the vectors of the one before it.
            let is_first = index == self.first && !index.is_multiple_of(self.columns);
            if is_first && pattern & FOUR != 0 {
                continue;
            }
            if pattern != STUFFING && !(is_boring && self.random.one_in(2)) {
                break pattern;
            }
        };
        self.bits.code(codes, pattern);
        Some(pattern)
    }

    fn maybe_global(&mut self, pattern: u16) -> bool {
        self.kind == S && pattern & FOUR == 0 && self.random_flag()
    }

    fn maybe_quant(&mut self, pattern: u16) {
        if pattern & QUANT != 0 {
            let change = self.random.below(4);
            self.bits.put(change, 2);
            self.add_quant([-1, -2, 1, 2][change as usize]);
        }
    }

    fn add_quant(&mut self, change: i32) {
        self.quant = (self.quant as i32 + change).clamp(1, 31) as u32;
    }

    fn vectors(&mut self, count: usize, direction: usize) {
        for _ in 0..2 * count {
            self.vector_part(self.vector_codes[direction]);
        }
    }

    /// Writes how much a vector differs from the prediction. Any one is possible.
    fn vector_part(&mut self, code: u32) {
        let value = match self.random.one_in(10) {
            true => self.random.below(33),
            false => self.random.below(6),
        };
        self.bits.code(&MOTION_CODES, value as u16);
        if value > 0 {
            self.random_flag();
            let rest = self.random.below(1 << (code - 1));
            self.bits.put(rest, code - 1);
        }
    }

    fn b_macroblock(&mut self, index: usize) {
        if self.skipped[index] {
            return;
        }
        if self.random.one_in(5) {
            // Direct, and nothing else.
            return self.bits.flag(true);
        }
        self.bits.flag(false);
        let has_blocks = self.random.one_in(2);
        self.bits.flag(!has_blocks);
        // Direct, both, backwards, forwards.
        let kind = self.random.below(4);
        self.bits.put(1, kind + 1);
        let mut blocks = 0;
        if has_blocks {
            blocks = self.random.below(64) as u16;
            self.bits.put(blocks.into(), 6);
        }
        if kind != 0 && blocks != 0 && self.random_flag() {
            let change = if self.random_flag() { 2 } else { -2 };
            self.add_quant(change);
        }
        if self.is_interlaced && blocks != 0 {
            self.random_flag();
        }
        if kind == 0 {
            self.vector_part(1);
            self.vector_part(1);
        } else {
            let has_fields = self.is_interlaced && self.random_flag();
            let directions = (0..2).filter(|direction| kind != [2, 3][*direction]);
            if has_fields {
                for _ in 0..2 * directions.clone().count() {
                    self.random_flag();
                }
            }
            for direction in directions {
                self.vectors(1 + usize::from(has_fields), direction);
            }
        }
        self.inter_blocks(blocks);
    }

    /// A packet with data partitioning.
    fn parts(&mut self, range: std::ops::Range<usize>) {
        let quant = self.quant;
        let mut parts = Vec::new();
        for index in range {
            let Some(pattern) = self.pattern(index) else {
                parts.push(None);
                continue;
            };
            if self.kind == I {
                self.quant_and_dc(pattern);
            } else if pattern & INTRA == 0 {
                self.vectors(if pattern & FOUR != 0 { 4 } else { 1 }, 0);
            }
            let luma = self.random.below(16) as u16;
            parts.push(Some(Part { pattern, luma }));
        }
        match self.kind {
            I => self.bits.put(0x6b001, 19),
            _ => self.bits.put(0x1f001, 17),
        }
        let mut quants = Vec::new();
        if self.kind != I {
            self.quant = quant;
        }
        for part in parts.iter().flatten() {
            if part.pattern & INTRA != 0 {
                self.random_flag();
                self.bits.code(&PATTERNS_LUMA, part.luma);
                if self.kind != I {
                    self.quant_and_dc(part.pattern);
                }
            } else {
                self.bits.code(&PATTERNS_LUMA, part.luma ^ 15);
                self.maybe_quant(part.pattern);
            }
            quants.push(self.quant);
        }
        for (part, quant) in parts.iter().flatten().zip(quants) {
            // Only for how large coefficients can be.
            self.quant = quant;
            let blocks = part.luma << 2 | part.pattern & 3;
            for block in 0..6 {
                if blocks >> (5 - block) & 1 != 0 {
                    let is_intra = part.pattern & INTRA != 0;
                    self.block(usize::from(!is_intra), usize::from(is_intra));
                }
            }
        }
    }

    fn quant_and_dc(&mut self, pattern: u16) {
        self.maybe_quant(pattern);
        for block in 0..6 {
            self.dc(block);
        }
    }

    /// Writes how much the first coefficient differs from the prediction. It
    /// must never become negative or much too large, so most steps are small.
    fn dc(&mut self, block: usize) {
        let value = match self.random.below(12) {
            0 if self.jumps < 2 => {
                self.jumps += 1;
                let end = match (self.is_partitioned, self.quant < 9) {
                    // In this case FFmpeg limits the result.
                    (true, _) => 10,
                    (false, true) => 100,
                    (false, false) => 20,
                };
                self.random.below(end) as i32
            }
            1..=5 => -1,
            _ => self.random.below(2) as i32,
        };
        let size = 32 - value.unsigned_abs().leading_zeros();
        let codes = match block {
            0..4 => &DC_SIZES_LUMA,
            _ => &DC_SIZES_CHROMA,
        };
        self.bits.code(codes, size as u16);
        self.difference(value, size);
        if size > 8 {
            self.bits.flag(true);
        }
    }

    fn inter_blocks(&mut self, blocks: u16) {
        for block in 0..6 {
            if blocks >> (5 - block) & 1 != 0 {
                self.block(1, 0);
            }
        }
    }

    /// Writes coefficients from number `next` on, for intra blocks if `class` is
    /// 0 and for others if it is 1.
    fn block(&mut self, class: usize, mut next: usize) {
        let is_reversible = self.has_reversible_codes && self.kind != B;
        let codes = match (is_reversible, class) {
            (false, 0) => &COEFFICIENTS_INTRA[..],
            (false, _) => &COEFFICIENTS_INTER[..],
            (true, 0) => &REVERSIBLE_INTRA[..],
            (true, _) => &REVERSIBLE_INTER[..],
        };
        let known = &CODES.coefficients[usize::from(is_reversible)][class];
        // Small enough that no sample leaves the range of the transform.
        let limit = 60 / self.quant as usize + 1;
        loop {
            let left = 63 - next;
            let &(_, _, event) = &codes[self.random.below(codes.len() as u32) as usize];
            let (mut is_last, mut run, level) = split(event);
            let mut level = usize::from(level);
            // The same code with an escape before it stands for something else.
            let how = if is_reversible {
                0
            } else {
                self.random.below(8)
            };
            match how {
                1 => level += usize::from(known.most_level[usize::from(is_last)][run]),
                2 => run += usize::from(known.most_run[usize::from(is_last)][level]) + 1,
                _ => {}
            }
            let is_own = event == ESCAPE || self.random.one_in(10);
            if is_own {
                is_last = self.random.one_in(3);
                run = self.random.below(left as u32 + 1) as usize;
                level = 1 + self.random.below(limit as u32) as usize;
            }
            // After the last place there can be nothing else.
            if run > left || level > limit || (run == left && !is_last) {
                continue;
            }
            let is_negative = self.random.one_in(2);
            if !is_own {
                if how == 1 || how == 2 {
                    self.bits.code(codes, ESCAPE);
                    self.bits.put([0, 2][how as usize - 1], how);
                }
                self.bits.code(codes, event);
                self.bits.flag(is_negative);
            } else {
                self.escape(codes, is_reversible, (is_last, run, level), is_negative);
            }
            if is_last {
                return;
            }
            next += run + 1;
        }
    }

    fn escape(
        &mut self,
        codes: &[(u32, u8, u16)],
        is_reversible: bool,
        (is_last, run, level): (bool, usize, usize),
        is_negative: bool,
    ) {
        self.bits.code(codes, ESCAPE);
        if is_reversible {
            self.bits.flag(true);
        } else {
            self.bits.put(3, 2);
        }
        self.bits.flag(is_last);
        self.bits.put(run as u32, 6);
        self.bits.flag(true);
        if is_reversible {
            self.bits.put(level as u32, 11);
            self.bits.put(16, 5);
            self.bits.flag(is_negative);
            return;
        }
        let level = level as i32;
        let level = if is_negative { -level } else { level };
        self.bits.put(level as u32 & 0xfff, 12);
        self.bits.flag(true);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mpeg4_matches_ffmpeg() {
    // Its faster ways are not exact for global motion.
    let options = ["-cpuflags", "0", "-f", "m4v"];
    compare_with_ffmpeg(Codec::Mpeg4, "m4v", &options, |seed| write(&OTHERS, seed));
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_xvid_matches_ffmpeg() {
    let options = ["-f", "m4v"];
    compare_with_ffmpeg(Codec::Mpeg4, "xvid", &options, |seed| write(&XVID, seed));
}
