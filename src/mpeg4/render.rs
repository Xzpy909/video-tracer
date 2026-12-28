//! Works out the samples of macroblocks that were read before.

use super::headers::{QuarterChroma, Quirks};
use super::macroblocks::{Coefficient, Macroblock, Motion, Vector};
use super::quarter;
use super::warp::Warp;
use crate::error::Result;
use crate::idct::{self, Transform};
use crate::motion::{self, Mode, Target};
use crate::parallel;
use crate::picture::{Lines, Picture, View};

/// What all rows of a picture need.
pub(crate) struct Context<'a> {
    /// The size of the video.
    pub width: usize,
    pub height: usize,
    pub has_quarter_pixels: bool,
    /// Whether halves between samples are rounded down.
    pub rounds_down: bool,
    /// The motion of the whole picture.
    pub warp: Option<&'a Warp>,
    pub quirks: Quirks,
    /// The pictures before and after this one.
    pub references: [Option<&'a Picture<u8>>; 2],
    pub coefficients: &'a [Coefficient],
}

/// A row of macroblocks, for one thread.
pub(crate) struct Row<'a> {
    pub number: usize,
    pub planes: [&'a mut [u8]; 3],
    pub macroblocks: &'a [Macroblock],
}

/// Does something for every row of macroblocks of a picture, on several threads if it is
/// large enough.
pub(crate) fn for_each_row(
    picture: &mut Picture<u8>,
    macroblocks: &[Macroblock],
    threads: usize,
    work: impl Fn(&mut Row) + Sync,
) {
    let [y, cb, cr] = &mut picture.planes[..] else {
        unreachable!("there are three planes");
    };
    let (width, height) = (y.width, y.height);
    let luma = y.samples.chunks_mut(16 * width);
    let chroma = cb.samples.chunks_mut(4 * width);
    let chroma = chroma.zip(cr.samples.chunks_mut(4 * width));
    let macroblocks = macroblocks.chunks(width / 16);
    let rows = luma.zip(chroma).zip(macroblocks).enumerate();
    let rows: Vec<Row> = rows
        .map(|(number, ((y, (cb, cr)), macroblocks))| Row {
            number,
            planes: [y, cb, cr],
            macroblocks,
        })
        .collect();
    // Threads take longer to start than small pictures to decode.
    let threads = if width * height < 100_000 { 1 } else { threads };
    parallel::for_each(threads, rows, |mut row| work(&mut row));
}

impl Context<'_> {
    /// A picture where nothing is known yet.
    pub fn new_picture(&self) -> Result<Picture<u8>> {
        let size = [self.width, self.height].map(|size| size.next_multiple_of(16));
        Picture::new(size[0], size[1], Default::default(), 3, 128)
    }

    pub fn render_picture(
        &self,
        macroblocks: &[Macroblock],
        threads: usize,
    ) -> Result<Picture<u8>> {
        let mut picture = self.new_picture()?;
        for_each_row(&mut picture, macroblocks, threads, |row| self.render(row));
        Ok(picture)
    }

    fn render(&self, row: &mut Row) {
        for column in 0..row.macroblocks.len() {
            let macroblock = &row.macroblocks[column];
            if !matches!(macroblock.motion, Motion::Intra) {
                self.predict(row, column, macroblock);
            }
            self.add_blocks(row, column, macroblock);
        }
    }

    pub fn add_blocks(&self, row: &mut Row, column: usize, macroblock: &Macroblock) {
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
            let width = self.width.next_multiple_of(16);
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

    pub fn predict(&self, row: &mut Row, column: usize, macroblock: &Macroblock) {
        let mut mode = match self.rounds_down {
            true => Mode::PutDown,
            false => Mode::Put,
        };
        for direction in (0..2).filter(|&direction| macroblock.directions[direction]) {
            let vectors = &macroblock.vectors[direction];
            let Some(mut place) = self.place(row, column, direction, mode) else {
                continue;
            };
            match macroblock.motion {
                Motion::Fields => {
                    place.predict_fields(vectors, macroblock.fields[direction]);
                }
                Motion::Quarters => place.predict_quarters(vectors),
                Motion::Global if self.warp.is_some() => place.predict_globally(),
                _ => place.predict_whole(vectors[0]),
            }
            mode = Mode::Average;
        }
    }

    /// Predicts only chroma for a macroblock with one vector for each quarter.
    pub fn predict_chroma(&self, row: &mut Row, column: usize, macroblock: &Macroblock) {
        let mode = match self.rounds_down {
            true => Mode::PutDown,
            false => Mode::Put,
        };
        if let Some(mut place) = self.place(row, column, 0, mode) {
            place.predict_chroma_of_quarters(&macroblock.vectors[0]);
        }
    }

    fn place<'a>(
        &'a self,
        row: &'a mut Row,
        column: usize,
        direction: usize,
        mode: Mode,
    ) -> Option<Place<'a>> {
        Some(Place {
            context: self,
            reference: self.references[direction]?,
            planes: row.planes.each_mut().map(|plane| &mut **plane),
            column,
            row: row.number,
            mode,
        })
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
        let (width, height) = (self.context.width, self.context.height);
        match (self.context.quirks.has_tight_edge, plane) {
            (false, _) => view,
            (true, 0) => view.limit(width, height),
            (true, _) => view.limit(width >> 1, height >> 1),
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
        let has_quarters = self.context.has_quarter_pixels;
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
        let has_quarters = self.context.has_quarter_pixels;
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
        let has_quarters = self.context.has_quarter_pixels;
        let lines = (Lines::All, None);
        let bits = if has_quarters { 2 } else { 1 };
        let at = [16 * self.column, 16 * self.row];
        let visible = [self.context.width, self.context.height];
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
        }
        self.predict_chroma_of_quarters(vectors);
    }

    fn predict_chroma_of_quarters(&mut self, vectors: &[Vector; 4]) {
        let context = self.context;
        let at = [8 * self.column, 8 * self.row];
        let visible = [context.width >> 1, context.height >> 1];
        let chroma = [0, 1].map(|axis| {
            let parts = vectors
                .iter()
                .map(|vector| match context.has_quarter_pixels {
                    true => i32::from(vector[axis]) / 2,
                    false => vector[axis].into(),
                });
            let sum: i32 = parts.sum();
            // An eighth of it, in halves of a sample.
            const ROUNDED: [i32; 16] = [0, 0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1];
            let vector = (sum >> 3) + ROUNDED[(sum & 15) as usize];
            limit(vector, at[axis] as i32, 1, 8, visible[axis] as i32)
        });
        self.predict_chroma((Lines::All, None), 8, chroma);
    }

    fn predict_globally(&mut self) {
        let context = self.context;
        let Some(warp) = context.warp else {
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
            let visible = (context.width >> shift, context.height >> shift);
            let source = self.view(plane, Lines::All);
            let rounds_down = context.rounds_down;
            warp.predict(target, source, plane > 0, at, visible, rounds_down);
            self.planes[plane] = samples;
        }
    }
}

/// Changes a vector so that a block is not more than `before` samples before the
/// picture, and not behind its end. Vectors have `bits` for parts of a sample.
pub(crate) fn limit(vector: i32, place: i32, bits: u32, before: i32, end: i32) -> i32 {
    let whole = place + (vector >> bits);
    let part = vector & ((1 << bits) - 1);
    if whole >= end {
        return (end - place) << bits;
    }
    ((whole.max(-before) - place) << bits) + part
}
