//! Writes MPEG-2 and MPEG-1 streams with random contents.

use super::tables::*;
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};
use crate::scan::ZIGZAG;

type Vector = [i32; 2];

#[derive(Clone, Copy, PartialEq)]
enum Structure {
    Frame,
    Field(usize),
}

struct Writer {
    random: Random,
    bits: BitWriter,
    is_mpeg1: bool,
    /// Whether MPEG-1 has the first coefficients with all bits, as TMPGEnc can write them.
    has_finer_dc: bool,
    is_progressive: bool,
    /// 1 for 4:2:0, 2 for 4:2:2 and 3 for 4:4:4.
    chroma: u32,
    columns: usize,
    /// In a frame.
    rows: usize,

    // The current picture.
    /// 1 for I, 2 for P and 3 for B.
    kind: u32,
    structure: Structure,
    is_simple: bool,
    top_field_first: bool,
    has_concealment_vectors: bool,
    other_intra_codes: bool,
    /// The number of bits after the code of a vector, for all of them.
    vector_bits: u32,
    dc_precision: u32,
    /// Then there is nothing before it, and all fields have to be I pictures.
    is_first_frame: bool,

    // The current macroblock.
    column: usize,
    row: usize,
    scale: u32,
    dc: [i32; 3],
    predicted: [[Vector; 2]; 2],
    directions: u16,
}

pub(super) fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let is_mpeg1 = random.one_in(5);
    let is_progressive = is_mpeg1 || random.one_in(3);
    let columns = 2 + random.below(5) as usize;
    let rows = match is_progressive {
        true => 2 + random.below(4) as usize,
        false => 2 * (1 + random.below(3) as usize),
    };
    let chroma = if is_mpeg1 { 1 } else { 1 + random.below(3) };
    let mut writer = Writer {
        random,
        bits: BitWriter::default(),
        is_mpeg1,
        has_finer_dc: is_mpeg1 && seed % 4 == 3,
        is_progressive,
        chroma,
        columns,
        rows,
        kind: 1,
        structure: Structure::Frame,
        is_simple: true,
        top_field_first: true,
        has_concealment_vectors: false,
        other_intra_codes: false,
        vector_bits: 0,
        dc_precision: 0,
        is_first_frame: true,
        column: 0,
        row: 0,
        scale: 1,
        dc: [0; 3],
        predicted: Default::default(),
        directions: 0,
    };
    writer.stream();
    writer.bits.bytes
}

impl Writer {
    fn stream(&mut self) {
        self.sequence();
        self.frame(1);
        self.is_first_frame = false;
        for _ in 0..4 {
            let kind = 1 + self.random_kind();
            self.frame(kind);
            // Then there are two frames to predict from.
            for _ in 0..self.random.below(3) {
                self.frame(3);
            }
        }
        self.bits.start_code(0xb7);
    }

    fn random_kind(&mut self) -> u32 {
        u32::from(!self.random.one_in(5))
    }

    fn sequence(&mut self) {
        // The size does not have to be a multiple of 16.
        let width = (16 * self.columns) as u32 - 2 * self.random.below(8);
        let height = (16 * self.rows) as u32 - 2 * self.random.below(8);
        self.bits.start_code(super::SEQUENCE);
        self.bits.put(width, 12);
        self.bits.put(height, 12);
        self.bits.put(1, 4);
        self.bits.put(3, 4);
        self.bits.put(1000, 18);
        self.bits.put(1, 1);
        self.bits.put(100, 10);
        self.bits.put(0, 1);
        for _ in 0..2 {
            self.maybe_matrix();
        }
        if self.has_finer_dc {
            self.bits.start_code(super::USER_DATA);
            let note =
                b"\x01\xb7\x00TMPGEXS\x0000000028IDCPREC\x000000000800000003TMPGEXE\x0000000000";
            self.bits.bytes.extend(note);
        }
        if self.is_mpeg1 {
            return;
        }
        self.bits.start_code(super::EXTENSION);
        self.bits.put(1, 4);
        // High profile, which has everything.
        self.bits.put(0x14, 8);
        self.bits.flag(self.is_progressive);
        self.bits.put(self.chroma, 2);
        self.bits.put(0, 4 + 12);
        self.bits.put(1, 1);
        self.bits.put(0, 8 + 1 + 7);
    }

    fn maybe_matrix(&mut self) {
        let has_matrix = self.random.one_in(3);
        self.bits.flag(has_matrix);
        if has_matrix {
            for i in 0..64 {
                // The first one is not used for intra blocks.
                let value = if i == 0 { 8 } else { 8 + self.random.below(40) };
                self.bits.put(value, 8);
            }
        }
    }

    fn frame(&mut self, kind: u32) {
        self.kind = kind;
        if self.is_progressive || self.random.one_in(2) {
            self.structure = Structure::Frame;
            return self.picture();
        }
        let first = self.random.below(2) as usize;
        self.structure = Structure::Field(first);
        self.picture();
        self.structure = Structure::Field(1 - first);
        if kind == 1 && !self.is_first_frame && self.random.one_in(2) {
            self.kind = 2;
        }
        self.picture();
    }

    fn picture(&mut self) {
        let is_frame = self.structure == Structure::Frame;
        self.is_simple = is_frame && (self.is_progressive || self.random.one_in(3));
        self.top_field_first = is_frame && !self.is_progressive && self.random.one_in(2);
        self.vector_bits = self.random.below(4);
        self.dc_precision = if self.has_finer_dc { 3 } else { 0 };
        self.has_concealment_vectors = false;
        self.other_intra_codes = false;
        self.bits.start_code(super::PICTURE);
        self.bits.put(0, 10);
        self.bits.put(self.kind, 3);
        self.bits.put(0xffff, 16);
        for _ in 1..self.kind {
            self.bits.flag(false);
            let code = if self.is_mpeg1 {
                self.vector_bits + 1
            } else {
                7
            };
            self.bits.put(code, 3);
        }
        self.bits.put(0, 1);
        if !self.is_mpeg1 {
            self.dc_precision = self.random.below(4);
            self.has_concealment_vectors = self.random.one_in(4);
            self.other_intra_codes = self.random.one_in(2);
            let nonlinear = self.random.one_in(2);
            self.bits.start_code(super::EXTENSION);
            self.bits.put(8, 4);
            for _ in 0..4 {
                self.bits.put(self.vector_bits + 1, 4);
            }
            self.bits.put(self.dc_precision, 2);
            self.bits.put(
                match self.structure {
                    Structure::Field(parity) => 1 + parity as u32,
                    Structure::Frame => 3,
                },
                2,
            );
            self.bits.flag(self.top_field_first);
            self.bits.flag(self.is_simple);
            self.bits.flag(self.has_concealment_vectors);
            self.bits.flag(nonlinear);
            self.bits.flag(self.other_intra_codes);
            let alternate_scan = self.random.one_in(2);
            self.bits.flag(alternate_scan);
            self.bits.flag(false);
            self.bits.flag(self.is_progressive);
            self.bits.flag(self.is_progressive);
            self.bits.flag(false);
            if self.random.one_in(4) {
                self.bits.start_code(super::EXTENSION);
                self.bits.put(3, 4);
                for index in 0..4 {
                    match self.chroma > 1 || index < 2 {
                        true => self.maybe_matrix(),
                        false => self.bits.flag(false),
                    }
                }
            }
        }
        let rows = self.picture_rows();
        self.row = 0;
        while self.row < rows {
            // Several slices per row, or in MPEG-1 also several rows per slice.
            let mut end = self.columns;
            let mut start = 0;
            if self.is_mpeg1 {
                end *= 1 + self.random.below((rows - self.row) as u32) as usize;
            }
            while start < end {
                let next = match self.random.one_in(2) {
                    true => end,
                    false => start + 1 + self.random.below((end - start) as u32) as usize,
                };
                self.slice(start, next);
                start = next;
            }
            self.row += end / self.columns;
        }
    }

    fn picture_rows(&self) -> usize {
        match self.structure {
            Structure::Frame => self.rows,
            Structure::Field(_) => self.rows / 2,
        }
    }

    fn scale(&mut self) {
        self.scale = 1 + self.random.below(12);
        self.bits.put(self.scale, 5);
    }

    fn reset_dc(&mut self) {
        self.dc = [128 << self.dc_precision; 3];
    }

    fn slice(&mut self, start: usize, end: usize) {
        let row = self.row;
        self.bits
            .start_code(super::FIRST_SLICE + (row + start / self.columns) as u8);
        self.scale();
        self.bits.flag(false);
        self.reset_dc();
        self.predicted = Default::default();
        self.directions = 0;
        let mut before = start / self.columns * self.columns;
        for at in start..end {
            (self.row, self.column) = (row + at / self.columns, at % self.columns);
            // The first and the last macroblock are never skipped.
            let is_inside = at > start && at + 1 < end;
            if is_inside && self.random.one_in(4) && self.can_skip() {
                self.reset_dc();
                if self.kind == 2 {
                    self.predicted = Default::default();
                }
                continue;
            }
            let mut increment = at - before + 1;
            while increment > 33 {
                self.bits.code(&ADDRESS_INCREMENTS, 34);
                increment -= 33;
            }
            self.bits.code(&ADDRESS_INCREMENTS, increment as u16);
            before = at + 1;
            self.macroblock();
        }
        self.row = row;
    }

    fn can_skip(&self) -> bool {
        let same = match self.structure {
            Structure::Frame => None,
            Structure::Field(parity) => Some(parity),
        };
        match self.kind {
            1 => false,
            2 => true,
            _ => {
                self.directions != 0
                    && (0..2).all(|direction| {
                        let is_used = self.directions & [FORWARD, BACKWARD][direction] != 0;
                        !is_used || self.fits(self.predicted[0][direction], same, 0..16, false)
                    })
            }
        }
    }

    /// Whether a vector points inside of the picture. `field` is for vectors to
    /// fields, and `in_frame` for those in frame pictures.
    fn fits(
        &self,
        vector: Vector,
        field: Option<usize>,
        rows: std::ops::Range<usize>,
        in_frame: bool,
    ) -> bool {
        let mut height = 16 * self.rows;
        let mut y = 16 * self.row;
        if field.is_some() {
            height /= 2;
        }
        if in_frame {
            y /= 2;
        }
        let x = 32 * self.column as i32 + vector[0];
        let y = 2 * (y + rows.start) as i32 + vector[1];
        let last_x = 2 * (16 * self.columns - 16) as i32;
        let last_y = 2 * (height - rows.len()) as i32;
        (0..=last_x).contains(&x) && (0..=last_y).contains(&y)
    }

    fn macroblock(&mut self) {
        let types: Vec<u16> = match self.kind {
            1 => TYPES_I.iter().map(|code| code.2).collect(),
            2 => TYPES_P.iter().map(|code| code.2).collect(),
            _ => TYPES_B.iter().map(|code| code.2).collect(),
        };
        let mut kind = types[self.random.below(types.len() as u32) as usize];
        if kind & INTRA != 0 && self.random.one_in(2) {
            // Too many of them would make it boring.
            kind = types[self.random.below(types.len() as u32) as usize];
        }
        self.bits.code(
            match self.kind {
                1 => &TYPES_I,
                2 => &TYPES_P,
                _ => &TYPES_B,
            },
            kind,
        );
        let is_frame = self.structure == Structure::Frame;
        let mut motion_type = if is_frame { 2 } else { 1 };
        if kind & (FORWARD | BACKWARD) != 0 && !self.is_simple {
            motion_type = 1 + self.random.below(3);
            if motion_type == 3 && (self.kind != 2 || !self.can_be_dual()) {
                motion_type = 1;
            }
            self.bits.put(motion_type, 2);
        }
        if is_frame && !self.is_simple && kind & (INTRA | PATTERN) != 0 {
            let by_fields = self.random.one_in(2);
            self.bits.flag(by_fields);
        }
        if kind & QUANT != 0 {
            self.scale();
        }
        if kind & INTRA != 0 {
            if self.has_concealment_vectors {
                if !is_frame {
                    self.bits.flag(true);
                }
                let vector = [self.random.signed(12), self.random.signed(12)];
                self.vector(0, 0, false, vector, None);
                self.predicted[1][0] = self.predicted[0][0];
                self.bits.put(1, 1);
            } else {
                self.predicted = Default::default();
            }
            self.directions = 0;
        } else {
            self.reset_dc();
            self.directions = kind & (FORWARD | BACKWARD);
            if self.directions == 0 {
                self.predicted = Default::default();
            }
            for direction in 0..2 {
                if self.directions & [FORWARD, BACKWARD][direction] != 0 {
                    self.vectors(direction, motion_type);
                }
            }
        }
        let count = [6, 8, 12][self.chroma as usize - 1];
        let mut pattern = (1 << count) - 1;
        if kind & INTRA == 0 {
            pattern = 0;
            if kind & PATTERN != 0 {
                pattern = 1 + self.random.below((1 << count) - 1);
                // For other chroma formats the first 6 bits can be 0.
                let first = pattern >> (count - 6);
                self.bits.code(&PATTERNS, first as u16);
                self.bits.put(pattern & ((1 << (count - 6)) - 1), count - 6);
            }
        }
        for index in 0..count {
            if pattern >> (count - 1 - index) & 1 != 0 {
                let plane = if index < 4 { 0 } else { 1 + index as usize % 2 };
                self.block(plane, kind & INTRA != 0);
            }
        }
    }

    fn vectors(&mut self, direction: usize, motion_type: u32) {
        let is_frame = self.structure == Structure::Frame;
        match (motion_type, is_frame) {
            (2, true) => {
                let vector = self.random_vector(None, 0..16, false);
                self.vector(0, direction, false, vector, None);
                self.predicted[1][direction] = self.predicted[0][direction];
            }
            (1, false) => {
                let field = self.field();
                let vector = self.random_vector(Some(field), 0..16, false);
                self.vector(0, direction, false, vector, None);
                self.predicted[1][direction] = self.predicted[0][direction];
            }
            (1, true) => {
                for number in 0..2 {
                    let field = self.field();
                    let vector = self.random_vector(Some(field), 0..8, true);
                    self.vector(number, direction, true, vector, None);
                }
            }
            (2, false) => {
                for (number, rows) in [0..8, 8..16].into_iter().enumerate() {
                    let field = self.field();
                    let vector = self.random_vector(Some(field), rows, false);
                    self.vector(number, direction, false, vector, None);
                }
            }
            _ => {
                let (vector, difference) = loop {
                    let vector = [self.random.signed(20), self.random.signed(12)];
                    let difference = [0; 2].map(|_: i32| self.random.below(3) as i32 - 1);
                    if self.dual_fits(vector, difference) {
                        break (vector, difference);
                    }
                };
                self.vector(0, 0, is_frame, vector, Some(difference));
                self.predicted[1][0] = self.predicted[0][0];
            }
        }
    }

    fn field(&mut self) -> usize {
        let field = self.random.below(2) as usize;
        self.bits.put(field as u32, 1);
        field
    }

    fn random_vector(
        &mut self,
        field: Option<usize>,
        rows: std::ops::Range<usize>,
        in_frame: bool,
    ) -> Vector {
        let range = (16 << self.vector_bits) - 1;
        // Vectors for fields are kept as for frames, and have to fit then.
        let range_y = if in_frame { range / 2 } else { range };
        loop {
            let vector = [self.random.signed(range), self.random.signed(range_y)];
            if self.fits(vector, field, rows.clone(), in_frame) {
                return vector;
            }
        }
    }

    /// Whether dual prime prediction is possible for this macroblock.
    fn can_be_dual(&self) -> bool {
        self.dual_options().next().is_some()
    }

    fn dual_options(&self) -> impl Iterator<Item = (Vector, Vector)> {
        let near = |vector: Vector| {
            [-1, 0, 1]
                .into_iter()
                .map(move |difference| (vector, [0, difference]))
        };
        let vectors = (-4..=4).flat_map(|y| [[0, y], [1, y]]);
        vectors
            .flat_map(near)
            .filter(|&(vector, difference)| self.dual_fits(vector, difference))
    }

    fn dual_fits(&self, vector: Vector, difference: Vector) -> bool {
        let is_frame = self.structure == Structure::Frame;
        let rows = if is_frame { 0..8 } else { 0..16 };
        let range = (16 << self.vector_bits) - 1;
        let range_y = if is_frame { range / 2 } else { range };
        if vector[0].abs() > range || vector[1].abs() > range_y {
            return false;
        }
        let fields: &[(usize, i32)] = match self.structure {
            Structure::Frame if self.top_field_first => &[(0, 1), (1, 3)],
            Structure::Frame => &[(0, 3), (1, 1)],
            Structure::Field(0) => &[(0, 1)],
            Structure::Field(_) => &[(1, 1)],
        };
        fields.iter().all(|&(parity, distance)| {
            let scale = |value: i32| (value * distance + i32::from(value > 0)) >> 1;
            let shift = if parity == 0 { -1 } else { 1 };
            let other = [
                scale(vector[0]) + difference[0],
                scale(vector[1]) + difference[1] + shift,
            ];
            [vector, other]
                .iter()
                .all(|&vector| self.fits(vector, Some(0), rows.clone(), is_frame))
        })
    }

    fn vector(
        &mut self,
        number: usize,
        direction: usize,
        for_fields: bool,
        vector: Vector,
        difference: Option<Vector>,
    ) {
        for axis in 0..2 {
            let factor = if axis == 1 && for_fields { 2 } else { 1 };
            let predicted = self.predicted[number][direction][axis] >> (factor - 1);
            let mut change = vector[axis] - predicted;
            let range = 16 << self.vector_bits;
            // The shorter way around.
            if change >= range {
                change -= 2 * range;
            } else if change < -range {
                change += 2 * range;
            }
            let size = change.unsigned_abs();
            if size == 0 {
                self.bits.code(&MOTION_CODES, 0);
            } else {
                let code = ((size - 1) >> self.vector_bits) + 1;
                self.bits.code(&MOTION_CODES, code as u16);
                self.bits.flag(change < 0);
                let rest = (size - 1) & ((1 << self.vector_bits) - 1);
                self.bits.put(rest, self.vector_bits);
            }
            self.predicted[number][direction][axis] = factor * vector[axis];
            match difference.map(|difference| difference[axis]) {
                None => {}
                Some(0) => self.bits.flag(false),
                Some(value) => self.bits.put(if value > 0 { 2 } else { 3 }, 2),
            }
        }
    }

    fn block(&mut self, plane: usize, is_intra: bool) {
        let mut next = 0;
        let mut is_first = !is_intra;
        let mut codes = &COEFFICIENTS_0;
        if is_intra {
            let end = 256 << self.dc_precision;
            let dc = self.random.below(end) as i32;
            let change = dc - self.dc[plane];
            self.dc[plane] = dc;
            let size = 32 - change.unsigned_abs().leading_zeros();
            let sizes = if plane == 0 {
                &DC_SIZES_LUMA
            } else {
                &DC_SIZES_CHROMA
            };
            self.bits.code(sizes, size as u16);
            let value = if change < 0 {
                change + (1 << size) - 1
            } else {
                change
            };
            self.bits.put(value as u32, size);
            next = 1;
            if self.other_intra_codes {
                codes = &COEFFICIENTS_1;
            }
        }
        // Few and small ones, so that no sample leaves the range of the
        // transform.
        let count = match self.random.one_in(8) {
            true => 20,
            false => self.random.below(5),
        };
        for _ in 0..count.max(u32::from(is_first)) {
            let run = match self.random.one_in(4) {
                true => self.random.below(32) as usize,
                false => self.random.below(4) as usize,
            };
            if next + run >= ZIGZAG.len() {
                if is_first {
                    continue;
                }
                break;
            }
            next += run + 1;
            let largest = if count > 5 { 1 } else { 45 / self.scale + 1 };
            let level = 1 + match self.random.one_in(6) {
                true => self.random.below(largest),
                false => self.random.below(largest.min(3)),
            };
            let is_negative = self.random.one_in(2);
            if is_first && run == 0 && level == 1 {
                self.bits.put(1, 1);
                self.bits.flag(is_negative);
                is_first = false;
                continue;
            }
            is_first = false;
            let value = (run as u16) << 8 | level as u16;
            let has_code = codes.iter().any(|code| code.2 == value);
            if has_code && !self.random.one_in(8) {
                self.bits.code(codes, value);
                self.bits.flag(is_negative);
                continue;
            }
            self.bits.code(codes, ESCAPE);
            self.bits.put(run as u32, 6);
            let level = if is_negative {
                -(level as i32)
            } else {
                level as i32
            };
            let count = if self.is_mpeg1 { 8 } else { 12 };
            self.bits.put(level as u32 & ((1 << count) - 1), count);
        }
        self.bits.code(codes, END);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mpeg2_matches_ffmpeg() {
    compare_with_ffmpeg(Codec::Mpeg2, "m2v", &["-idct", "simple"], write);
}
