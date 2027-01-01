//! Turns blocks into samples.

use crate::picture::{Lines, Plane};
use crate::theora::{filter_across, filter_down, transform};

use super::coefficients::Block;
use super::header::Filter;
use super::modes::Vector;
use super::tables::FILTERS;

/// Where a block is.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    pub x: usize,
    pub y: usize,
    /// The distance of its rows: 2 if it has only those of one field.
    pub step: usize,
    /// How many rows above it the smoothing of edges starts, which also decides where the
    /// edges are.
    pub above: usize,
}

/// How to predict from another picture.
pub struct Predictor {
    pub filter: Filter,
    pub filter_table: usize,
    /// How strong the filter for edges is, if there is one.
    pub edge_limit: Option<i32>,
}

/// The size of what a block can be predicted from: two more samples in front and after it.
const SIZE: usize = 12;

/// The most rows that are needed, if the smoothing starts two rows earlier.
const MOST_ROWS: usize = SIZE + 2;

/// The width of a block, also for its rows here.
type Samples = [u8; 64];

impl Predictor {
    /// Predicts a block of luma or chroma.
    pub fn predict(
        &self,
        plane: &Plane<u8>,
        place: Place,
        vector: Vector,
        is_luma: bool,
    ) -> Samples {
        let vector = vector.map(i32::from);
        let unit = if is_luma { 4 } else { 8 };
        // Towards zero, also in what decides about the filters.
        let whole = vector.map(|part| part / unit);
        // In eighths.
        let part = vector.map(|part| (part.rem_euclid(unit) * 8 / unit) as usize);
        let x = place.x as i32 + whole[0] - 2;
        let y = place.y as i32 + whole[1] - (place.above * place.step) as i32;
        let rows = place.above + SIZE - 2;
        let mut room = [0; 2 * SIZE * SIZE];
        // Beyond the picture, the rows of both fields are those of the last row there is.
        let view = plane.view(Lines::All);
        let (mut source, mut stride) = view.block(x, y, SIZE, rows * place.step, &mut room);
        stride *= place.step;

        let edges = whole.map(|part| part.rem_euclid(8) as usize);
        let mut smoothed = [0; MOST_ROWS * SIZE];
        if let (Some(limit), true) = (self.edge_limit, edges != [0; 2]) {
            let rows = smoothed.as_chunks_mut::<SIZE>().0.iter_mut();
            for (to, from) in rows.zip(source.chunks(stride)) {
                to.copy_from_slice(&from[..SIZE]);
            }
            // Edges are where blocks of that picture meet.
            if edges[0] > 0 {
                filter_across::<SIZE>(&mut smoothed, 10 - edges[0], SIZE, limit);
            }
            if edges[1] > 0 {
                filter_down::<SIZE>(&mut smoothed, (10 - edges[1]) * SIZE, SIZE, limit);
            }
            (source, stride) = (&smoothed, SIZE);
        }

        let start = place.above * stride + 2;
        let mut target = [0; 64];
        if part == [0; 2] {
            for (to, from) in target
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(source[start..].chunks(stride))
            {
                to.copy_from_slice(&from[..8]);
            }
            return target;
        }
        if self.filter == Filter::Mean {
            let [x, y] = [0, 1].map(|i| vector[i].signum() * i32::from(part[i] > 0));
            let other = (start as i32 + y * stride as i32 + x) as usize;
            let rows = source[start..]
                .chunks(stride)
                .zip(source[other..].chunks(stride));
            for (to, (a, b)) in target.as_chunks_mut::<8>().0.iter_mut().zip(rows) {
                let (a, b): (&[u8; 8], &[u8; 8]) =
                    (a.first_chunk().unwrap(), b.first_chunk().unwrap());
                *to = std::array::from_fn(|i| ((u16::from(a[i]) + u16::from(b[i])) >> 1) as u8);
            }
            return target;
        }
        let has_four = is_luma
            && match self.filter {
                Filter::Mean | Filter::Two => false,
                Filter::Four => true,
                Filter::Either { longest, flattest } => {
                    vector.iter().all(|part| part.unsigned_abs() <= longest)
                        && (flattest == 0 || variance(&source[start..], stride) >= flattest)
                }
            };
        let is_before = [0, 1].map(|i| usize::from(part[i] > 0 && vector[i] < 0));
        let start = start - is_before[0] - is_before[1] * stride;
        match has_four {
            true => {
                let weights = part.map(|part| &FILTERS[self.filter_table][part]);
                interpolate_four(
                    &source[start - stride - 1..],
                    stride,
                    part,
                    weights,
                    &mut target,
                );
            }
            false => interpolate_two(&source[start..], stride, part, &mut target),
        }
        target
    }
}

/// How much the samples of a block differ, from every second one in every second row.
fn variance(source: &[u8], stride: usize) -> i32 {
    let mut sum = 0;
    let mut squares = 0;
    for row in source.chunks(2 * stride).take(4) {
        for &sample in row[..8].iter().step_by(2) {
            sum += i32::from(sample);
            squares += i32::from(sample) * i32::from(sample);
        }
    }
    (16 * squares - sum * sum) >> 8
}

/// `source` starts at the first sample.
fn interpolate_two(source: &[u8], stride: usize, [x, y]: [usize; 2], target: &mut Samples) {
    let mix = |a: u8, b: u8, part: usize| {
        ((u16::from(a) * (8 - part as u16) + u16::from(b) * part as u16 + 4) >> 3) as u8
    };
    let mut rows = [[0; 8]; 9];
    // Without anything between rows, the last one is not needed.
    let count = 8 + usize::from(y > 0);
    for (row, source) in rows.iter_mut().zip(source.chunks(stride)).take(count) {
        let source: &[u8; 9] = source.first_chunk().unwrap();
        *row = std::array::from_fn(|i| mix(source[i], source[i + 1], x));
    }
    for (y_target, target) in target.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let (row, next) = (&rows[y_target], &rows[y_target + 1]);
        *target = std::array::from_fn(|i| mix(row[i], next[i], y));
    }
}

/// `source` starts one row above the first sample, and one sample to the left.
fn interpolate_four(
    source: &[u8],
    stride: usize,
    [x, y]: [usize; 2],
    [across, down]: [&[i16; 4]; 2],
    target: &mut Samples,
) {
    let mix = |samples: [u8; 4], weights: &[i16; 4]| {
        let products = samples.iter().zip(weights);
        let sum: i32 = products.map(|(&s, &w)| i32::from(s) * i32::from(w)).sum();
        ((sum + 64) >> 7).clamp(0, 255) as u8
    };
    let mut rows = [[0; 8]; 11];
    for (row, source) in rows.iter_mut().zip(source.chunks(stride)) {
        let source: &[u8; 11] = source.first_chunk().unwrap();
        *row = match x {
            0 => std::array::from_fn(|i| source[i + 1]),
            _ => std::array::from_fn(|i| {
                mix(
                    [source[i], source[i + 1], source[i + 2], source[i + 3]],
                    across,
                )
            }),
        };
    }
    for (target, rows) in target
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(rows.windows(4))
    {
        *target = match y {
            0 => rows[1],
            _ => {
                std::array::from_fn(|i| mix([rows[0][i], rows[1][i], rows[2][i], rows[3][i]], down))
            }
        };
    }
}

#[cfg(test)]
thread_local! {
    /// The largest sum of coefficients in a block so far.
    pub static LARGEST: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// Writes a block, which is the sum of the prediction and what its coefficients stand for.
/// `last` is the place in the zigzag of the last coefficient. Leaves the coefficients at 0.
pub fn write(
    block: &mut Block,
    last: u8,
    prediction: Option<&Samples>,
    plane: &mut Plane<u8>,
    place: Place,
) {
    let stride = plane.width * place.step;
    let target = &mut plane.samples[place.y * plane.width + place.x..];
    let base = prediction.unwrap_or(&[128; 64]);
    let rows = target.chunks_mut(stride).zip(base.as_chunks::<8>().0);
    let add = |sample: u8, value: i32| (i32::from(sample) + value).clamp(0, 255) as u8;
    let values = &mut block.values;
    #[cfg(test)]
    LARGEST.with(|largest| {
        let sum = values.iter().map(|value| i32::from(*value).abs()).sum();
        largest.set(largest.get().max(sum));
    });
    if last <= 1 && prediction.is_some() {
        let value = (i32::from(values[0]) + 15) >> 5;
        for (row, base) in rows {
            for (sample, &base) in row.iter_mut().zip(base) {
                *sample = add(base, value);
            }
        }
        *values = [0; 64];
        return;
    }
    if last <= 10 && !(last == 1 && prediction.is_none()) {
        // Everything else is left out, even if old videos have one more coefficient there.
        for (index, value) in values.iter_mut().enumerate() {
            if index % 8 >= 4 || index >= 32 {
                *value = 0;
            }
        }
    }
    if *values != [0; 64] {
        transform(values);
    }
    for ((row, base), values) in rows.zip(values.as_chunks::<8>().0) {
        for ((sample, &base), &value) in row.iter_mut().zip(base).zip(values) {
            *sample = add(base, (i32::from(value) + 8) >> 4);
        }
    }
    *values = [0; 64];
}
