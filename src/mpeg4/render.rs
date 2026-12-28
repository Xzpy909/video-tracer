//! Works out the samples of macroblocks that were read before.

use super::headers::{Layer, PictureHeader, QuarterChroma, Quirks};
use super::macroblocks::{Coefficient, Macroblock, Motion, Vector};
use super::quarter;
use crate::idct::{self, Transform};
use crate::motion::{self, Mode, Target};
use crate::picture::{Lines, Picture, View};

/// What all rows of a picture need.
pub(super) struct Context<'a> {
    pub layer: &'a Layer,
    pub header: &'a PictureHeader,
    pub quirks: &'a Quirks,
    /// The pictures before and after this one.
    pub references: [Option<&'a Picture<u8>>; 2],
    pub coefficients: &'a [Coefficient],
}

/// A row of macroblocks, for one thread.
pub(super) struct Row<'a> {
    pub number: usize,
    pub planes: [&'a mut [u8]; 3],
    pub macroblocks: &'a [Macroblock],
}

impl Context<'_> {
    pub fn render(&self, row: &mut Row) {
        for column in 0..row.macroblocks.len() {
            let macroblock = &row.macroblocks[column];
            if !matches!(macroblock.motion, Motion::Intra) {
                self.predict(row, column, macroblock);
            }
            self.add_blocks(row, column, macroblock);
        }
    }

    fn add_blocks(&self, row: &mut Row, column: usize, macroblock: &Macroblock) {
        let transform: Transform = match self.quirks.has_xvid_transform {
            true => idct::xvid,
            false => idct::simple,
        };
        let is_intra = macroblock.motion == Motion::Intra;
        let mut first = macroblock.first_coefficient as usize;
        for (block, &count) in macroblock.counts.iter().enumerate() {
            if count == 0 && !is_intra {
                continue;
            }
            let mut values = [0; 64];
            for &(at, value) in &self.coefficients[first..first + usize::from(count)] {
                values[usize::from(at)] = value;
            }
            first += usize::from(count);
            transform(&mut values);
            let plane = block.saturating_sub(3);
            let width = 16 * self.layer.columns();
            let (start, stride) = match (block, macroblock.has_field_blocks) {
                (0..4, false) => (
                    8 * (block >> 1) * width + 16 * column + 8 * (block & 1),
                    width,
                ),
                (0..4, true) => (
                    (block >> 1) * width + 16 * column + 8 * (block & 1),
                    2 * width,
                ),
                _ => (8 * column, width / 2),
            };
            let samples = &mut row.planes[plane][start..];
            match is_intra {
                true => idct::put(&values, samples, stride),
                false => idct::add(&values, samples, stride),
            }
        }
    }

    fn predict(&self, row: &mut Row, column: usize, macroblock: &Macroblock) {
        let mut mode = match self.header.rounds_down {
            true => Mode::PutDown,
            false => Mode::Put,
        };
        for direction in (0..2).filter(|&direction| macroblock.directions[direction]) {
            let Some(reference) = self.references[direction] else {
                continue;
            };
            let vectors = &macroblock.vectors[direction];
            let mut place = Place {
                context: self,
                reference,
                planes: row.planes.each_mut().map(|plane| &mut **plane),
                column,
                row: row.number,
                mode,
            };
            match macroblock.motion {
                Motion::Fields => {
                    place.predict_fields(vectors, macroblock.fields[direction]);
                }
                Motion::Quarters => place.predict_quarters(vectors),
                Motion::Global if self.header.warp.is_some() => place.predict_globally(),
                _ => place.predict_whole(vectors[0]),
            }
            mode = Mode::Average;
        }
    }
}

/// A macroblock with one of the pictures that it is predicted from.
struct Place<'a> {
    context: &'a Context<'a>,
    reference: &'a Picture<u8>,
    /// The rows of samples of this row of macroblocks.
    planes: [&'a mut [u8]; 3],
    column: usize,
    row: usize,
    mode: Mode,
}

/// Halves of a value between two are rounded to odd ones, so that they stay
/// halves.
fn half_to_odd(value: i32) -> i32 {
    value >> 1 | value & 1
}

impl Place<'_> {
    fn view(&self, plane: usize, lines: Lines) -> View<'_> {
        let view = self.reference.planes[plane].view(lines);
        let layer = self.context.layer;
        match (self.context.quirks.has_tight_edge, plane) {
            (false, _) => view,
            (true, 0) => view.limit(layer.width, layer.height),
            (true, _) => view.limit((layer.width >> 1).max(1), (layer.height >> 1).max(1)),
        }
    }

    /// Predicts a part of the macroblock. The vector is in halves of a sample, or
    /// in quarters.
    fn predict_part(
        &mut self,
        plane: usize,
        lines: (Lines, Option<usize>),
        (left, top): (usize, usize),
        (width, height): (usize, usize),
        vector: [i32; 2],
        has_quarters: bool,
    ) {
        let context = self.context;
        let size = if plane == 0 { 16 } else { 8 };
        let stride = self.reference.planes[plane].width;
        let (lines, field) = lines;
        let mut start = top * stride + self.column * size + left;
        let (mut step, mut y) = (stride, (self.row * size + top) as i32);
        if let Some(field) = field {
            start = field * stride + self.column * size + left;
            step = 2 * stride;
            y = (self.row * size / 2) as i32;
        }
        let x = (self.column * size + left) as i32;
        let mode = self.mode;
        let planes = &mut self.planes;
        let samples = std::mem::take(&mut planes[plane]);
        let target = Target {
            samples: &mut samples[start..],
            stride: step,
            width,
            height,
        };
        let source = self.view(plane, lines);
        let [right, down] = vector;
        if has_quarters {
            let is_old = context.quirks.has_old_quarters;
            quarter::predict(target, source, 4 * x + right, 4 * y + down, mode, is_old);
        } else {
            motion::predict(target, source, 2 * x + right, 2 * y + down, mode);
        }
        self.planes[plane] = samples;
    }

    fn predict_chroma(&mut self, lines: (Lines, Option<usize>), height: usize, vector: [i32; 2]) {
        for plane in 1..3 {
            self.predict_part(plane, lines, (0, 0), (8, height), vector, false);
        }
    }

    fn predict_whole(&mut self, vector: Vector) {
        let vector = vector.map(i32::from);
        let has_quarters = self.context.layer.has_quarter_pixels;
        let lines = (Lines::All, None);
        self.predict_part(0, lines, (0, 0), (16, 16), vector, has_quarters);
        let chroma = vector.map(|value| {
            let value = match (has_quarters, self.context.quirks.quarter_chroma) {
                (false, _) => value,
                (true, QuarterChroma::Standard) => value / 2,
                (true, QuarterChroma::Odd) => half_to_odd(value),
                (true, QuarterChroma::Table) => {
                    (value >> 1) + [0, 0, 1, 1, 0, 0, 0, 1][(value & 7) as usize]
                }
            };
            half_to_odd(value)
        });
        self.predict_chroma(lines, 8, chroma);
    }

    fn predict_fields(&mut self, vectors: &[Vector; 4], fields: [u8; 2]) {
        let has_quarters = self.context.layer.has_quarter_pixels;
        for (target, (&vector, source)) in vectors.iter().zip(fields).enumerate() {
            let [x, y] = vector.map(i32::from);
            let lines = (Lines::FieldInFrame(source.into()), Some(target));
            if has_quarters {
                for left in [0, 8] {
                    self.predict_part(0, lines, (left, 0), (8, 8), [x, y], true);
                }
                let chroma = [half_to_odd(x / 2), half_to_odd(y >> 1)];
                self.predict_chroma(lines, 4, chroma);
            } else {
                self.predict_part(0, lines, (0, 0), (16, 8), [x, y], false);
                let y = match self.context.quirks.has_plain_field_chroma {
                    true => y >> 1,
                    false => half_to_odd(y),
                };
                self.predict_chroma(lines, 4, [half_to_odd(x), y]);
            }
        }
    }

    fn predict_quarters(&mut self, vectors: &[Vector; 4]) {
        let layer = self.context.layer;
        let has_quarters = layer.has_quarter_pixels;
        let lines = (Lines::All, None);
        let bits = if has_quarters { 2 } else { 1 };
        let at = [16 * self.column, 16 * self.row];
        let visible = [layer.width, layer.height];
        let mut sum = [0; 2];
        for (part, vector) in vectors.iter().enumerate() {
            let vector = vector.map(i32::from);
            let corner = [8 * (part & 1), 8 * (part >> 1)];
            // Blocks can be outside of the picture only as far as necessary.
            let limited = [0, 1].map(|axis| {
                let place = (at[axis] + corner[axis]) as i32;
                limit(vector[axis], place, bits, 16, visible[axis] as i32)
            });
            let corner = (corner[0], corner[1]);
            self.predict_part(0, lines, corner, (8, 8), limited, has_quarters);
            for axis in 0..2 {
                sum[axis] += match has_quarters {
                    true => vector[axis] / 2,
                    false => vector[axis],
                };
            }
        }
        let chroma = [0, 1].map(|axis| {
            // An eighth of the sum, in halves of a sample.
            const ROUNDED: [i32; 16] = [0, 0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1];
            let vector = (sum[axis] >> 3) + ROUNDED[(sum[axis] & 15) as usize];
            limit(vector, at[axis] as i32 / 2, 1, 8, visible[axis] as i32 >> 1)
        });
        self.predict_chroma(lines, 8, chroma);
    }

    fn predict_globally(&mut self) {
        let context = self.context;
        let Some(warp) = &context.header.warp else {
            return;
        };
        for plane in 0..3 {
            let size = if plane == 0 { 16 } else { 8 };
            let shift = usize::from(plane > 0);
            let samples = std::mem::take(&mut self.planes[plane]);
            let at = (self.column * size, self.row * size);
            let stride = self.reference.planes[plane].width;
            let target = Target {
                samples: &mut samples[at.0..],
                stride,
                width: size,
                height: size,
            };
            let visible = (context.layer.width >> shift, context.layer.height >> shift);
            let source = self.view(plane, Lines::All);
            let rounds_down = context.header.rounds_down;
            warp.predict(target, source, plane > 0, at, visible, rounds_down);
            self.planes[plane] = samples;
        }
    }
}

/// Changes a vector so that a block is not more than `before` samples before the
/// picture, and not behind its end. Vectors have `bits` for parts of a sample.
fn limit(vector: i32, place: i32, bits: u32, before: i32, end: i32) -> i32 {
    let whole = place + (vector >> bits);
    let part = vector & ((1 << bits) - 1);
    if whole >= end {
        return (end - place) << bits;
    }
    ((whole.max(-before) - place) << bits) + part
}
