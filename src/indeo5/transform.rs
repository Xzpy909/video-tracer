//! Transforms of blocks, and how four bands of a picture are put together.

use std::num::Wrapping;

use crate::picture::Plane;

type Number = Wrapping<i32>;

/// Which kind of steps a transform consists of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Steps {
    Haar,
    Slant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Transform {
    /// The coefficients are the samples.
    None,
    Both(Steps),
    Rows(Steps),
    Columns(Steps),
}

fn change(a: Number, b: Number) -> (Number, Number) {
    (a + b, a - b)
}

fn half_change(a: Number, b: Number) -> (Number, Number) {
    ((a + b) >> 1, (a - b) >> 1)
}

/// Turns and mirrors a pair of numbers.
fn reflect(a: Number, b: Number) -> (Number, Number) {
    let two = Wrapping(2);
    (
        ((a + b * two + two) >> 2) + a,
        ((a * two - b + two) >> 2) - b,
    )
}

fn slant_8(s: [Number; 8]) -> [Number; 8] {
    let four = Wrapping(4);
    let last = s[3] + ((s[1] * four - s[3] + four) >> 3);
    let first = s[1] + ((four - s[1] - s[3] * four) >> 3);
    let (t1, t5) = change(s[0], first);
    let (t2, t6) = change(s[4], s[5]);
    let (t7, t3) = change(s[7], s[6]);
    let (t4, t8) = change(last, s[2]);
    let (t1, t2) = change(t1, t2);
    let (t4, t3) = reflect(t4, t3);
    let (t5, t6) = change(t5, t6);
    let (t8, t7) = reflect(t8, t7);
    let (t1, t4) = change(t1, t4);
    let (t2, t3) = change(t2, t3);
    let (t5, t8) = change(t5, t8);
    let (t6, t7) = change(t6, t7);
    [t1, t2, t3, t4, t5, t6, t7, t8]
}

fn slant_4(s: [Number; 4]) -> [Number; 4] {
    let (t1, t2) = change(s[0], s[2]);
    let (t4, t3) = reflect(s[1], s[3]);
    let (t1, t4) = change(t1, t4);
    let (t2, t3) = change(t2, t3);
    [t1, t2, t3, t4]
}

fn haar_8(s: [Number; 8]) -> [Number; 8] {
    let (t1, t5) = half_change(s[0] * Wrapping(2), s[1] * Wrapping(2));
    let (t1, t3) = half_change(t1, s[2]);
    let (t5, t7) = half_change(t5, s[3]);
    let (t1, t2) = half_change(t1, s[4]);
    let (t3, t4) = half_change(t3, s[5]);
    let (t5, t6) = half_change(t5, s[6]);
    let (t7, t8) = half_change(t7, s[7]);
    [t1, t2, t3, t4, t5, t6, t7, t8]
}

fn haar_4(s: [Number; 4]) -> [Number; 4] {
    let (t1, t3) = half_change(s[0], s[1]);
    let (t1, t2) = half_change(t1, s[2]);
    let (t3, t4) = half_change(t3, s[3]);
    [t1, t2, t3, t4]
}

/// Transforms eight or four numbers that are `step` apart.
fn line(block: &mut [Number; 64], steps: Steps, size: usize, first: usize, step: usize) {
    fn apply<const N: usize>(
        block: &mut [Number; 64],
        first: usize,
        step: usize,
        transform: impl Fn([Number; N]) -> [Number; N],
    ) {
        let input: [_; N] = std::array::from_fn(|i| block[first + i * step]);
        if input.iter().any(|number| number.0 != 0) {
            for (i, number) in transform(input).into_iter().enumerate() {
                block[first + i * step] = number;
            }
        }
    }
    match (steps, size) {
        (Steps::Haar, 8) => apply(block, first, step, haar_8),
        (Steps::Haar, _) => apply(block, first, step, haar_4),
        (Steps::Slant, 8) => apply(block, first, step, slant_8),
        (Steps::Slant, _) => apply(block, first, step, slant_4),
    }
}

impl Transform {
    /// Turns coefficients into samples, row by row without gaps.
    pub fn apply(self, block: &mut [Number; 64], size: usize) {
        let count = size * size;
        if let Transform::Both(Steps::Haar) = self {
            // The coefficients for larger areas have half the precision.
            for number in 0..count {
                if number % size < size / 2 && number / size < size / 2 {
                    block[number] *= 2;
                }
            }
        }
        if let Transform::Both(steps) | Transform::Columns(steps) = self {
            (0..size).for_each(|x| line(block, steps, size, x, size));
        }
        if let Transform::Both(steps) | Transform::Rows(steps) = self {
            (0..size).for_each(|y| line(block, steps, size, y * size, 1));
        }
        if let Transform::Both(Steps::Slant)
        | Transform::Columns(Steps::Slant)
        | Transform::Rows(Steps::Slant) = self
        {
            let one = Wrapping(1);
            (block[..count].iter_mut()).for_each(|number| *number = (*number + one) >> 1);
        }
    }

    /// The same for a block with nothing but the first coefficient.
    pub fn apply_to_first(self, first: Number, block: &mut [Number; 64], size: usize) {
        let all = &mut block[..size * size];
        match self {
            Transform::None => {
                all.fill(Wrapping(0));
                all[0] = first;
            }
            Transform::Both(Steps::Haar)
            | Transform::Rows(Steps::Haar)
            | Transform::Columns(Steps::Haar) => all.fill(first >> 3),
            Transform::Both(Steps::Slant) => all.fill((first + Wrapping(1)) >> 1),
            Transform::Rows(Steps::Slant) => {
                all.fill(Wrapping(0));
                all[..size].fill((first + Wrapping(1)) >> 1);
            }
            Transform::Columns(Steps::Slant) => {
                all.fill(Wrapping(0));
                let column = all.iter_mut().step_by(size);
                column.for_each(|number| *number = (first + Wrapping(1)) >> 1);
            }
        }
    }
}

/// One of the four bands of a picture, with half as many columns and rows.
#[derive(Clone, Copy)]
pub(super) struct Quarter<'a> {
    pub samples: &'a [i16],
    pub stride: usize,
}

fn sample(value: i32) -> u8 {
    (value + 128).clamp(0, 255) as u8
}

/// Writes four samples, unless they are outside of the picture.
fn put(plane: &mut Plane<u8>, x: usize, y: usize, values: [i32; 4]) {
    for (index, value) in values.into_iter().enumerate() {
        let (x, y) = (2 * x + index % 2, 2 * y + index / 2);
        if x < plane.width && y < plane.height {
            plane.samples[y * plane.width + x] = sample(value);
        }
    }
}

/// Puts bands together as Indeo 4 does.
pub(super) fn join_haar(bands: [Quarter; 4], plane: &mut Plane<u8>) {
    let (width, height) = (plane.width.div_ceil(2), plane.height.div_ceil(2));
    for y in 0..height {
        for x in 0..width {
            let [a, b, c, d] = bands.map(|band| i32::from(band.samples[y * band.stride + x]));
            let values = [a + b + c + d, a + b - c - d, a - b + c - d, a - b - c + d];
            put(plane, x, y, values.map(|value| (value + 2) >> 2));
        }
    }
}

/// Puts bands together as Indeo 5 does, where each sample depends on its neighbors.
///
/// FFmpeg counts a part of the second band twice, which makes halos below edges.
pub(super) fn join_5_3(bands: [Quarter; 4], plane: &mut Plane<u8>) {
    let (width, height) = (plane.width.div_ceil(2), plane.height.div_ceil(2));
    for y in 0..height {
        let rows = [y.saturating_sub(1), y, (y + 1).min(height - 1)];
        let bands = bands.map(|band| rows.map(|y| &band.samples[y * band.stride..][..width]));
        for x in 0..width {
            let columns = [x.saturating_sub(1), x, (x + 1).min(width - 1)];
            let [a, b, c, d] = bands.map(|rows| rows.map(|row| columns.map(|x| i32::from(row[x]))));
            // How a sample differs from those around it.
            let high = |before: i32, this: i32, after: i32| before - 6 * this + after;
            let b_high = [1, 2].map(|x| high(b[0][x], b[1][x], b[2][x]));
            let c_high = [1, 2].map(|y| high(c[y][0], c[y][1], c[y][2]));
            let d_rows = d.map(|row| (row[0] + row[1], high(row[0], row[1], row[2])));
            let values = [
                16 * a[1][1]
                    + 8 * (b[0][1] + b[1][1])
                    + 8 * (c[1][0] + c[1][1])
                    + 4 * (d_rows[0].0 + d_rows[1].0),
                8 * (a[1][1] + a[1][2])
                    + 4 * (b[0][1] + b[1][1] + b[0][2] + b[1][2])
                    + 4 * c_high[0]
                    + 2 * (d_rows[0].1 + d_rows[1].1),
                8 * (a[1][1] + a[2][1])
                    + 4 * b_high[0]
                    + 4 * (c[1][0] + c[1][1] + c[2][0] + c[2][1])
                    + 2 * high(d_rows[0].0, d_rows[1].0, d_rows[2].0),
                4 * (a[1][1] + a[1][2] + a[2][1] + a[2][2])
                    + 2 * (b_high[0] + b_high[1])
                    + 2 * (c_high[0] + c_high[1])
                    + high(d_rows[0].1, d_rows[1].1, d_rows[2].1),
            ];
            put(plane, x, y, values.map(|value| value >> 6));
        }
    }
}
