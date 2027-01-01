//! Slices, and the macroblocks in them.

use std::sync::LazyLock;

use super::headers::{Kind, Matrices, PictureHeader, Sequence, Structure};
use super::tables::*;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::idct::{self, Block};
use crate::motion::{self, Mode, Target};
use crate::picture::{ChromaFormat, Lines, Picture, View};
use crate::scan::{VERTICAL, ZIGZAG};
use crate::vlc::Vlc;

pub(crate) struct Codes {
    increments: Vlc,
    /// For I, P and B pictures.
    types: [Vlc; 3],
    patterns: Vlc,
    vectors: Vlc,
    /// For luma and chroma.
    dc_sizes: [Vlc; 2],
    /// The usual ones, and others for intra blocks.
    pub coefficients: [Vlc; 2],
}

pub(crate) static CODES: LazyLock<Codes> = LazyLock::new(|| Codes {
    increments: Vlc::new(ADDRESS_INCREMENTS),
    types: [Vlc::new(TYPES_I), Vlc::new(TYPES_P), Vlc::new(TYPES_B)],
    patterns: Vlc::new(PATTERNS),
    vectors: Vlc::new(MOTION_CODES),
    dc_sizes: [Vlc::new(DC_SIZES_LUMA), Vlc::new(DC_SIZES_CHROMA)],
    coefficients: [Vlc::new(COEFFICIENTS_0), Vlc::new(COEFFICIENTS_1)],
});

const FORWARDS: usize = 0;
const BACKWARDS: usize = 1;

/// What all slices of a picture need.
pub(super) struct Context<'a> {
    pub sequence: &'a Sequence,
    pub header: &'a PictureHeader,
    pub matrices: &'a Matrices,
    /// The frames before and after this one.
    pub references: [Option<&'a Picture<u8>>; 2],
    /// For the second field of a frame that is not a B frame: a copy of the
    /// first one.
    pub first_field: Option<&'a Picture<u8>>,
}

/// Some rows of macroblocks, for one thread.
pub(super) struct Band<'a> {
    /// The rows of samples. For a field, those of the other one are in between.
    pub planes: [&'a mut [u8]; 3],
    /// Number of the first row of macroblocks in the picture.
    pub first_row: usize,
    /// For each macroblock, whether it was decoded.
    pub is_done: Vec<bool>,
    /// Each slice with the number of its row in the picture.
    pub slices: Vec<(usize, &'a [u8])>,
    pub error: Option<Error>,
}

type Vector = [i32; 2];

/// How a macroblock is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotionType {
    /// One vector for all of it, from a frame or a field.
    Whole,
    /// Two vectors: for the two fields in a frame, or for the upper and lower
    /// half in a field.
    Halves,
    DualPrime,
}

struct SliceDecoder<'a, 'b> {
    codes: &'static Codes,
    context: &'a Context<'a>,
    band: &'a mut Band<'b>,
    bits: BitReader<'a>,
    /// The macroblock, in the whole picture.
    column: usize,
    row: usize,
    scale: i32,
    dc: [i32; 3],
    /// Vectors that the next ones are relative to: first by number in the
    /// macroblock, then by direction.
    predicted: [[Vector; 2]; 2],
    /// `FORWARD` and `BACKWARD` as they were in the last macroblock.
    directions: u16,
}

impl Context<'_> {
    pub fn decode_band(&self, band: &mut Band) {
        for (row, data) in std::mem::take(&mut band.slices) {
            let decoder = SliceDecoder {
                codes: &CODES,
                context: self,
                band,
                bits: BitReader::new(data),
                column: 0,
                row,
                scale: 0,
                dc: [0; 3],
                predicted: Default::default(),
                directions: 0,
            };
            if let Err(error) = decoder.decode() {
                band.error.get_or_insert(error);
            }
        }
        self.fill_gaps(band);
    }

    /// The distance between two rows of samples in this picture.
    fn stride(&self, plane: usize) -> usize {
        let (shift, _) = self.sequence.chroma.shifts(plane);
        let width = (16 * self.sequence.columns()) >> shift;
        match self.header.structure {
            Structure::Frame => width,
            Structure::Field(_) => 2 * width,
        }
    }

    /// Copies macroblocks that were not decoded from another picture.
    fn fill_gaps(&self, band: &mut Band) {
        let [before, after] = self.references;
        let Some(reference) = before.or(after).or(self.first_field) else {
            return;
        };
        let columns = self.sequence.columns();
        for (index, _) in band.is_done.iter().enumerate().filter(|(_, done)| !**done) {
            let (row, column) = (index / columns, index % columns);
            for plane in 0..3 {
                let stride = self.stride(plane);
                let (x, y) = self.sequence.chroma.shifts(plane);
                let (width, height) = (16 >> x, 16 >> y);
                let source = &reference.planes[plane].samples;
                let source = &source[self.first_line(plane)..];
                for line in 0..height {
                    let at = line * stride + column * width;
                    let from = (band.first_row + row) * height * stride + at;
                    band.planes[plane][row * height * stride + at..][..width]
                        .copy_from_slice(&source[from..][..width]);
                }
            }
        }
    }

    /// Where the field starts in a plane.
    fn first_line(&self, plane: usize) -> usize {
        match self.header.structure {
            Structure::Field(1) => self.stride(plane) / 2,
            _ => 0,
        }
    }

    /// A plane to predict from.
    fn reference(&self, direction: usize, plane: usize, lines: Lines) -> Result<View<'_>> {
        let own = match (self.header.structure, lines) {
            (Structure::Field(own), Lines::Field(other)) if own != other => self.first_field,
            _ => None,
        };
        let picture = own.or(self.references[direction]);
        let picture = picture.ok_or(Error::Missing("a frame to predict from"))?;
        Ok(picture.planes[plane].view(lines))
    }
}

impl SliceDecoder<'_, '_> {
    fn decode(mut self) -> Result<()> {
        let sequence = self.context.sequence;
        if !sequence.is_mpeg1 && sequence.height > 2800 {
            self.row += (self.bits.take(3) as usize) << 7;
        }
        self.read_scale();
        // Some information that nobody uses.
        while self.bits.flag() {
            self.bits.skip(8);
        }
        self.bits.check()?;
        self.reset_dc();
        let columns = sequence.columns();
        let mut is_first = true;
        loop {
            let mut skipped = self.read_increment()? - 1;
            if is_first {
                // Where the slice starts.
                self.column = skipped;
                is_first = false;
            } else {
                self.column += 1;
                if skipped > 0 {
                    self.reset_dc();
                    if self.context.header.kind == Kind::P {
                        self.predicted = Default::default();
                    }
                }
                while skipped > 0 {
                    self.find_row()?;
                    self.skip_macroblock()?;
                    self.finish_macroblock();
                    self.column += 1;
                    skipped -= 1;
                }
            }
            if self.column >= columns && !sequence.is_mpeg1 {
                return Err(Error::Invalid("a slice is too long"));
            }
            self.find_row()?;
            self.decode_macroblock()?;
            self.bits.check()?;
            self.finish_macroblock();
            // The next start code.
            if self.bits.peek(23) == 0 {
                return Ok(());
            }
        }
    }

    /// Goes on to the next row if this one is full.
    fn find_row(&mut self) -> Result<()> {
        let columns = self.context.sequence.columns();
        self.row += self.column / columns;
        self.column %= columns;
        let row = self.row.checked_sub(self.band.first_row);
        match row.is_some_and(|row| row * columns < self.band.is_done.len()) {
            true => Ok(()),
            false => Err(Error::Invalid("a macroblock is outside of the picture")),
        }
    }

    fn finish_macroblock(&mut self) {
        let row = self.row - self.band.first_row;
        self.band.is_done[row * self.context.sequence.columns() + self.column] = true;
    }

    fn read_scale(&mut self) {
        let code = self.bits.take(5) as usize;
        self.scale = match self.context.header.nonlinear_scale {
            true => NONLINEAR_SCALE[code].into(),
            false => 2 * code as i32,
        };
    }

    fn reset_dc(&mut self) {
        self.dc = [128 << self.context.header.dc_precision; 3];
    }

    fn read_increment(&mut self) -> Result<usize> {
        let mut increment = 0;
        loop {
            match self.codes.increments.read(&mut self.bits)? {
                34 => increment += 33,
                35 => {}
                last => return Ok(increment + usize::from(last)),
            }
            self.bits.check()?;
        }
    }

    fn skip_macroblock(&mut self) -> Result<()> {
        let directions = match self.context.header.kind {
            Kind::I => return Err(Error::Invalid("an I picture skips a macroblock")),
            Kind::P => FORWARD,
            Kind::B if self.directions == 0 => {
                return Err(Error::Invalid("nothing to repeat for a macroblock"));
            }
            Kind::B => self.directions,
        };
        self.predict_like_picture(directions, self.predicted[0])
    }

    /// Predicts from whole frames for a frame, and from the same field for a
    /// field.
    fn predict_like_picture(&mut self, directions: u16, vectors: [Vector; 2]) -> Result<()> {
        let lines = match self.context.header.structure {
            Structure::Frame => Lines::All,
            Structure::Field(parity) => Lines::Field(parity),
        };
        let mut mode = Mode::Put;
        for direction in used(directions) {
            let vector = self.scaled(vectors[direction], direction);
            self.predict(direction, lines, None, 0..16, vector, mode)?;
            mode = Mode::Average;
        }
        Ok(())
    }

    fn scaled(&self, vector: Vector, direction: usize) -> Vector {
        match self.context.header.full_pixels[direction] {
            true => vector.map(|value| 2 * value),
            false => vector,
        }
    }

    fn decode_macroblock(&mut self) -> Result<()> {
        let header = self.context.header;
        let is_frame = header.structure == Structure::Frame;
        let kind = self.codes.types[header.kind as usize].read(&mut self.bits)?;
        let is_intra = kind & INTRA != 0;
        let mut motion_type = MotionType::Whole;
        if kind & (FORWARD | BACKWARD) != 0 && !header.is_simple {
            motion_type = match (self.bits.take(2), is_frame) {
                (1, true) | (2, false) => MotionType::Halves,
                (1, false) | (2, true) => MotionType::Whole,
                (3, _) => MotionType::DualPrime,
                _ => return Err(Error::Invalid("motion type")),
            };
        }
        let has_field_blocks =
            is_frame && !header.is_simple && kind & (INTRA | PATTERN) != 0 && self.bits.flag();
        if kind & QUANT != 0 {
            self.read_scale();
        }
        if is_intra {
            if header.has_concealment_vectors {
                if !is_frame {
                    self.bits.skip(1);
                }
                self.read_vector(0, FORWARDS, false)?;
                self.predicted[1][FORWARDS] = self.predicted[0][FORWARDS];
                self.bits.marker()?;
            } else {
                self.predicted = Default::default();
            }
            self.directions = 0;
        } else {
            self.reset_dc();
            if kind & (FORWARD | BACKWARD) == 0 {
                self.predicted = Default::default();
                self.directions = FORWARD;
                self.predict_like_picture(FORWARD, Default::default())?;
            } else {
                self.directions = kind & (FORWARD | BACKWARD);
                self.read_motion(motion_type)?;
            }
        }
        let count = match self.context.sequence.chroma {
            ChromaFormat::Yuv420 => 6,
            ChromaFormat::Yuv422 => 8,
            // There is nothing else in MPEG-2.
            _ => 12,
        };
        let mut pattern = 0;
        if is_intra {
            pattern = (1 << count) - 1;
        } else if kind & PATTERN != 0 {
            let first = u32::from(self.codes.patterns.read(&mut self.bits)?);
            pattern = first << (count - 6) | self.bits.take(count - 6);
        }
        for index in 0..count as usize {
            if pattern >> (count as usize - 1 - index) & 1 != 0 {
                self.decode_block(index, is_intra, has_field_blocks)?;
            }
        }
        Ok(())
    }

    /// Reads all vectors of a macroblock and predicts it.
    fn read_motion(&mut self, motion_type: MotionType) -> Result<()> {
        let structure = self.context.header.structure;
        let mut mode = Mode::Put;
        for direction in used(self.directions) {
            match (motion_type, structure) {
                (MotionType::Whole, Structure::Frame) => {
                    let (vector, _) = self.read_vector(0, direction, false)?;
                    self.predicted[1][direction] = self.predicted[0][direction];
                    let vector = self.scaled(vector, direction);
                    self.predict(direction, Lines::All, None, 0..16, vector, mode)?;
                }
                (MotionType::Whole, Structure::Field(_)) => {
                    let lines = Lines::Field(self.bits.take(1) as usize);
                    let (vector, _) = self.read_vector(0, direction, false)?;
                    self.predicted[1][direction] = vector;
                    self.predict(direction, lines, None, 0..16, vector, mode)?;
                }
                (MotionType::Halves, Structure::Frame) => {
                    for field in 0..2 {
                        let lines = Lines::Field(self.bits.take(1) as usize);
                        let (vector, _) = self.read_vector(field, direction, true)?;
                        self.predict(direction, lines, Some(field), 0..8, vector, mode)?;
                    }
                }
                (MotionType::Halves, Structure::Field(_)) => {
                    for (half, rows) in [0..8, 8..16].into_iter().enumerate() {
                        let lines = Lines::Field(self.bits.take(1) as usize);
                        let (vector, _) = self.read_vector(half, direction, false)?;
                        self.predict(direction, lines, None, rows, vector, mode)?;
                    }
                }
                (MotionType::DualPrime, _) => return self.predict_dual_prime(),
            }
            mode = Mode::Average;
        }
        Ok(())
    }

    /// Reads a vector, and in dual prime macroblocks also the difference to the
    /// one for the other field. `for_fields` is for vectors that point to fields
    /// in frame pictures.
    fn read_vector(
        &mut self,
        number: usize,
        direction: usize,
        for_fields: bool,
    ) -> Result<(Vector, Vector)> {
        self.read_vector_with(number, direction, for_fields, false)
    }

    fn read_vector_with(
        &mut self,
        number: usize,
        direction: usize,
        for_fields: bool,
        is_dual: bool,
    ) -> Result<(Vector, Vector)> {
        let mut vector = self.predicted[number][direction];
        let mut difference = [0; 2];
        for axis in 0..2 {
            // Vertical vectors are kept as for frames.
            let factor = if axis == 1 && for_fields { 2 } else { 1 };
            let predicted = vector[axis].div_euclid(factor);
            let extra = self.context.header.vector_bits[direction][axis];
            let mut value = i32::from(self.codes.vectors.read(&mut self.bits)?);
            if value != 0 {
                let is_negative = self.bits.flag();
                value = ((value - 1) << extra) + self.bits.take(extra) as i32 + 1;
                if is_negative {
                    value = -value;
                }
            }
            // It wraps around at the end of its range.
            let unused = 32 - (5 + extra);
            let value = (predicted + value) << unused >> unused;
            vector[axis] = value;
            self.predicted[number][direction][axis] = factor * value;
            if is_dual && self.bits.flag() {
                difference[axis] = if self.bits.flag() { -1 } else { 1 };
            }
        }
        Ok((vector, difference))
    }

    fn predict_dual_prime(&mut self) -> Result<()> {
        let header = self.context.header;
        if self.directions != FORWARD {
            return Err(Error::Invalid("dual prime prediction in a B picture"));
        }
        let is_frame = header.structure == Structure::Frame;
        let (vector, difference) = self.read_vector_with(0, FORWARDS, is_frame, true)?;
        self.predicted[1][FORWARDS] = self.predicted[0][FORWARDS];
        // The vector to the other field, which is as far away as `distance` says.
        let other = |distance: i32, parity: usize| {
            let scale = |value: i32| (value * distance + i32::from(value > 0)) >> 1;
            let shift = if parity == 0 { -1 } else { 1 };
            [
                scale(vector[0]) + difference[0],
                scale(vector[1]) + difference[1] + shift,
            ]
        };
        let mut both = |parity: usize, field, rows: std::ops::Range<usize>, distance| {
            let (same, opposite) = (Lines::Field(parity), Lines::Field(1 - parity));
            self.predict(FORWARDS, same, field, rows.clone(), vector, Mode::Put)?;
            let vector = other(distance, parity);
            self.predict(FORWARDS, opposite, field, rows, vector, Mode::Average)
        };
        match header.structure {
            Structure::Field(parity) => both(parity, None, 0..16, 1),
            Structure::Frame => {
                let distances = if header.top_field_first {
                    [1, 3]
                } else {
                    [3, 1]
                };
                both(0, Some(0), 0..8, distances[0])?;
                both(1, Some(1), 0..8, distances[1])
            }
        }
    }

    /// Predicts some rows of the macroblock, or of one of its fields. `lines`
    /// says what to predict from.
    fn predict(
        &mut self,
        direction: usize,
        lines: Lines,
        field: Option<usize>,
        rows: std::ops::Range<usize>,
        vector: Vector,
        mode: Mode,
    ) -> Result<()> {
        for plane in 0..3 {
            let source = self.context.reference(direction, plane, lines)?;
            let (shift_x, shift_y) = self.context.sequence.chroma.shifts(plane);
            // Vectors for smaller planes are rounded towards zero.
            let [x, y] = [vector[0] / (1 << shift_x), vector[1] / (1 << shift_y)];
            let (width, height) = (16 >> shift_x, rows.len() >> shift_y);
            let (start, mut stride) = self.place(plane);
            let mut start = start + (rows.start >> shift_y) * stride;
            let mut top = (16 >> shift_y) * self.row;
            if let Some(field) = field {
                start += field * stride;
                stride *= 2;
                top /= 2;
            }
            top += rows.start >> shift_y;
            let target = Target {
                samples: &mut self.band.planes[plane][start..],
                stride,
                width,
                height,
            };
            let x = 2 * (width * self.column) as i32 + x;
            motion::predict(target, source, x, 2 * top as i32 + y, mode);
        }
        Ok(())
    }

    /// Where the macroblock is in the samples of a plane, and how far apart its
    /// rows are.
    fn place(&self, plane: usize) -> (usize, usize) {
        let stride = self.context.stride(plane);
        let (x, y) = self.context.sequence.chroma.shifts(plane);
        let row = self.row - self.band.first_row;
        (row * (16 >> y) * stride + self.column * (16 >> x), stride)
    }

    fn decode_block(&mut self, index: usize, is_intra: bool, by_fields: bool) -> Result<()> {
        // Luma blocks are in rows, those of Cb and Cr alternate, in columns.
        let (plane, x, y) = match index {
            0..4 => (0, index % 2, index / 2),
            _ => (1 + index % 2, (index - 4) / 4, (index - 4) / 2 % 2),
        };
        let (_, shift_y) = self.context.sequence.chroma.shifts(plane);
        let (mut start, mut stride) = self.place(plane);
        start += 8 * x;
        // Chroma of 4:2:0 has only one row of blocks.
        if by_fields && shift_y == 0 {
            start += y * stride;
            stride *= 2;
        } else {
            start += 8 * y * stride;
        }
        let mut block = [0; 64];
        if is_intra {
            self.read_intra_block(plane, &mut block)?;
        } else {
            self.read_block(plane, &mut block)?;
        }
        idct::simple(&mut block);
        let samples = &mut self.band.planes[plane][start..];
        match is_intra {
            true => idct::put(&block, samples, stride),
            false => idct::add(&block, samples, stride),
        }
        Ok(())
    }

    fn read_intra_block(&mut self, plane: usize, block: &mut Block) -> Result<()> {
        let header = self.context.header;
        self.dc[plane] += read_dc(&mut self.bits, plane)?;
        // Damaged data can leave the range.
        let dc = (self.dc[plane] << (3 - header.dc_precision)).clamp(-2048, 2047);
        block[0] = dc as i16;
        let codes = &self.codes.coefficients[usize::from(header.other_intra_codes)];
        self.read_coefficients::<true>(codes, plane, block, 1, dc)
    }

    fn read_block(&mut self, plane: usize, block: &mut Block) -> Result<()> {
        let codes = &self.codes.coefficients[0];
        // The first coefficient has a shorter code for 1, as the block cannot
        // end before it.
        if self.bits.peek(1) == 0 {
            return self.read_coefficients::<false>(codes, plane, block, 0, 0);
        }
        self.bits.skip(1);
        let is_negative = self.bits.flag();
        let value = self.dequantize::<false>(1, is_negative, plane, 0);
        block[0] = value as i16;
        self.read_coefficients::<false>(codes, plane, block, 1, value)
    }

    #[inline(always)]
    fn dequantize<const INTRA: bool>(
        &self,
        level: i32,
        is_negative: bool,
        plane: usize,
        at: usize,
    ) -> i32 {
        let matrix = 2 * usize::from(plane > 0) + usize::from(!INTRA);
        let weight = self.scale * i32::from(self.context.matrices.0[matrix][at]);
        let mut value = match INTRA {
            true => (level * weight) >> 4,
            false => ((2 * level + 1) * weight) >> 5,
        };
        if self.context.sequence.is_mpeg1 && value > 0 {
            // Always odd.
            value = (value - 1) | 1;
        }
        match is_negative {
            true => (-value).max(-2048),
            false => value.min(2047),
        }
    }

    /// Reads coefficients until the end of the block. `sum` is that of the
    /// ones that are there already.
    #[inline(always)]
    fn read_coefficients<const INTRA: bool>(
        &mut self,
        codes: &Vlc,
        plane: usize,
        block: &mut Block,
        mut next: usize,
        mut sum: i32,
    ) -> Result<()> {
        let is_mpeg1 = self.context.sequence.is_mpeg1;
        let scan = match self.context.header.alternate_scan {
            true => &VERTICAL,
            false => &ZIGZAG,
        };
        loop {
            let (run, level, is_negative) = match codes.read(&mut self.bits)? {
                END => break,
                ESCAPE => {
                    let run = self.bits.take(6);
                    let level = match is_mpeg1 {
                        false => self.bits.take_signed(12),
                        true => match self.bits.take_signed(8) {
                            0 => self.bits.take(8) as i32,
                            -128 => self.bits.take(8) as i32 - 256,
                            level => level,
                        },
                    };
                    (run as usize, level.abs(), level < 0)
                }
                code => (
                    usize::from(code >> 8),
                    i32::from(code & 0xff),
                    self.bits.flag(),
                ),
            };
            next += run;
            let Some(&at) = scan.get(next) else {
                return Err(Error::Invalid("a block has too many coefficients"));
            };
            let at = usize::from(at);
            let value = self.dequantize::<INTRA>(level, is_negative, plane, at);
            block[at] = value as i16;
            sum += value;
            next += 1;
        }
        // The sum has to be odd, so that encoders and decoders with different
        // transforms do not drift apart.
        if !is_mpeg1 && sum & 1 == 0 {
            block[63] ^= 1;
        }
        Ok(())
    }
}

/// Reads how much the first coefficient of an intra block changes.
#[inline(always)]
pub(crate) fn read_dc(bits: &mut BitReader, plane: usize) -> Result<i32> {
    let size = CODES.dc_sizes[plane.min(1)].read(bits)?;
    if size == 0 {
        return Ok(0);
    }
    let value = bits.take(size.into()) as i32;
    let is_negative = value >> (size - 1) == 0;
    Ok(value - if is_negative { (1 << size) - 1 } else { 0 })
}

/// The numbers of the directions in `directions`.
fn used(directions: u16) -> impl Iterator<Item = usize> {
    let all = [(FORWARD, FORWARDS), (BACKWARD, BACKWARDS)];
    all.into_iter()
        .filter(move |(bit, _)| directions & bit != 0)
        .map(|(_, direction)| direction)
}
