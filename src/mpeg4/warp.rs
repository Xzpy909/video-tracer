//! Global motion compensation, where the whole picture is moved, turned or
//! zoomed.

use super::headers::{Sprite, divide};
use crate::motion::Target;
use crate::picture::View;

/// How the current picture lies on the last one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Warp {
    accuracy: u32,
    is_divx_413: bool,
    motion: Motion,
}

/// Places are in steps of `1 / (2 << accuracy)` of a sample.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Motion {
    /// The same vector everywhere, for luma and for chroma.
    Shift([[i32; 2]; 2]),
    /// All with [`FRACTION`] more bits.
    Affine {
        /// Where the first sample is, for luma and for chroma.
        offset: [[i64; 2]; 2],
        /// How x and y change with each step to the right, and with each step
        /// down.
        step: [[i64; 2]; 2],
    },
}

/// More than pictures of the largest size need.
const FRACTION: u32 = 24;

impl Warp {
    /// The vectors tell how much the corners of the picture move: top left, and
    /// then top right and bottom left in relation to it.
    pub(super) fn new(
        width: usize,
        height: usize,
        sprite: Sprite,
        vectors: [[i32; 2]; 3],
        is_divx_413: bool,
    ) -> Warp {
        let accuracy = sprite.accuracy;
        let warp = |motion| Warp {
            accuracy,
            is_divx_413,
            motion,
        };
        // The steps in a sample, and what is missing to 1/16.
        let scale = 2i64 << accuracy;
        let rho = 3 - accuracy;
        let r = 16 / scale;
        let (width, height) = (width as i64, height as i64);
        let corners = [[0, 0], [width, 0], [0, height]];
        let [first, ..] = vectors;
        let moved: [[i64; 2]; 3] = std::array::from_fn(|point| {
            std::array::from_fn(|axis| {
                let mut vector = i64::from(first[axis]);
                if point > 0 {
                    vector += i64::from(vectors[point][axis]);
                }
                let corner = corners[point][axis] * scale;
                match is_divx_413 {
                    true => corner + vector,
                    false => corner + (scale >> 1) * vector,
                }
            })
        });
        let chroma = |value: i64| value >> 1 | value & 1;
        if sprite.points <= 1 {
            let [x, y] = match sprite.points {
                0 => [0, 0],
                _ => moved[0],
            };
            let vectors = [[x, y], [chroma(x), chroma(y)]];
            return warp(Motion::Shift(vectors.map(|v| v.map(|v| v as i32))));
        }
        // The size rounded up to a power of two, so that later there is only a
        // shift for each sample.
        let bits_for = |size: i64, least: u32| least.max(64 - (size - 1).leading_zeros());
        let (alpha, beta) = (bits_for(width, 1), bits_for(height, 0));
        let (wide, high) = (1i64 << alpha, 1i64 << beta);
        // How far the points at a distance of `wide` and `high` move.
        let virtual_point = |point: usize, size: i64, power: i64| {
            std::array::from_fn::<i64, 2, _>(|axis| {
                let from = r * moved[0][axis];
                let to = r * moved[point][axis] - 16 * corners[point][axis];
                let own = if axis == point - 1 { 16 * power } else { 0 };
                own + divide((size - power) * from + power * to, size)
            })
        };
        let right = virtual_point(1, width, wide);
        let slope = |target: [i64; 2]| [0, 1].map(|axis| target[axis] - r * moved[0][axis]);
        let [ax, ay] = slope(right);
        let (step, shift, unit) = if sprite.points == 2 {
            // Turned and zoomed, but not in one direction more than in another.
            ([[ax, ay], [-ay, ax]], alpha + rho, wide)
        } else {
            let least = alpha.min(beta);
            let (across, down) = (high >> least, wide >> least);
            let below = slope(virtual_point(2, height, high));
            let step = [
                [ax * across, ay * across],
                [below[0] * down, below[1] * down],
            ];
            (step, alpha + beta + rho - least, wide * across)
        };
        let luma = [0, 1].map(|axis| (moved[0][axis] << shift) + (1 << (shift - 1)));
        let chroma = [0, 1].map(|axis| {
            step[0][axis] + step[1][axis] + 2 * unit * r * moved[0][axis] - 16 * unit
                + (1 << (shift + 1))
        });
        let is_plain = step == [[scale << shift, 0], [0, scale << shift]];
        if is_plain {
            let luma = luma.map(|value| (value >> shift) as i32);
            let chroma = chroma.map(|value| (value >> (shift + 2)) as i32);
            return warp(Motion::Shift([luma, chroma]));
        }
        let more = FRACTION - shift;
        warp(Motion::Affine {
            offset: [
                luma.map(|value| value << more),
                chroma.map(|value| value << (more - 2)),
            ],
            step: step.map(|step| step.map(|value| value << more)),
        })
    }

    /// The mean vector of a macroblock, for the prediction of others. `quarter` is
    /// 1 if vectors have steps of a quarter of a sample. `limit` is how far they
    /// can go.
    pub fn mean_vector(&self, column: usize, row: usize, quarter: u32, limit: i32) -> [i16; 2] {
        let round = |value: i64, shift: u32| {
            let half = (1i64 << shift) >> 1;
            (value + half - i64::from(value <= 0)) >> shift
        };
        let accuracy = self.accuracy;
        let mean = |axis: usize| match &self.motion {
            Motion::Shift([luma, _]) => {
                let value = i64::from(luma[axis]);
                if self.is_divx_413 && accuracy >= quarter {
                    value / (1 << (accuracy - quarter))
                } else {
                    round(value << quarter, accuracy)
                }
            }
            Motion::Affine { offset, step } => {
                // Relative to where the sample is itself.
                let mut step = [step[0][axis], step[1][axis]];
                step[axis] -= 1 << (FRACTION + accuracy + 1);
                let start =
                    offset[0][axis] + step[0] * 16 * column as i64 + step[1] * 16 * row as i64;
                let mut sum = 0;
                for y in 0..16 {
                    for x in 0..16 {
                        sum += (start + step[0] * x + step[1] * y) >> FRACTION;
                    }
                }
                round(sum, accuracy + 8 - quarter)
            }
        };
        let limit = i64::from(limit);
        [0, 1].map(|axis| mean(axis).clamp(-limit, limit - 1) as i16)
    }

    /// Predicts a block, whose place in the picture is given in samples of the
    /// plane. `visible` is the size of the part of the plane that is shown.
    pub fn predict(
        &self,
        target: Target,
        source: View,
        is_chroma: bool,
        (x, y): (usize, usize),
        visible: (usize, usize),
        rounds_down: bool,
    ) {
        match &self.motion {
            Motion::Shift(vectors) => {
                let vector = vectors[usize::from(is_chroma)];
                self.shift(target, source, vector, (x, y), visible, rounds_down);
            }
            Motion::Affine { offset, step } => {
                let offset = offset[usize::from(is_chroma)];
                let start = [0, 1]
                    .map(|axis| offset[axis] + step[0][axis] * x as i64 + step[1][axis] * y as i64);
                self.transform(target, source, start, *step, rounds_down);
            }
        }
    }

    fn shift(
        &self,
        target: Target,
        source: View,
        vector: [i32; 2],
        at: (usize, usize),
        visible: (usize, usize),
        rounds_down: bool,
    ) {
        let place = |vector: i32, at: usize, size: usize, visible: usize| {
            let whole = at as i32 + (vector >> (self.accuracy + 1));
            let whole = whole.clamp(-(size as i32), visible as i32);
            let sixteenths = (vector << (3 - self.accuracy)) & 15;
            match whole == visible as i32 {
                true => (whole, 0),
                false => (whole, sixteenths),
            }
        };
        let size = target.width;
        let (x, right) = place(vector[0], at.0, size, visible.0);
        let (y, down) = place(vector[1], at.1, size, visible.1);
        let mut room = [0; 17 * 17];
        let (block, stride) = source.block(x, y, size + 1, size + 1, &mut room);
        let weights = [
            (16 - right) * (16 - down),
            right * (16 - down),
            (16 - right) * down,
            right * down,
        ];
        let rounding = 128 - i32::from(rounds_down);
        let rows = target.samples.chunks_mut(target.stride);
        for (row, line) in rows.take(target.height).enumerate() {
            let above = &block[row * stride..][..size + 1];
            let below = &block[(row + 1) * stride..][..size + 1];
            for (x, sample) in line[..size].iter_mut().enumerate() {
                let samples = [above[x], above[x + 1], below[x], below[x + 1]];
                let products = std::iter::zip(samples, weights);
                let sum: i32 = products.map(|(s, weight)| i32::from(s) * weight).sum();
                *sample = ((sum + rounding) >> 8) as u8;
            }
        }
    }

    fn transform(
        &self,
        target: Target,
        source: View,
        start: [i64; 2],
        step: [[i64; 2]; 2],
        rounds_down: bool,
    ) {
        let bits = self.accuracy + 1;
        let one = 1 << bits;
        let rounding = (1 << (2 * bits - 1)) - i32::from(rounds_down);
        let (last_x, last_y) = (source.width as i32 - 1, source.height as i32 - 1);
        let sample = |x: i32, y: i32| {
            let (x, y) = (x.clamp(0, last_x) as usize, y.clamp(0, last_y) as usize);
            i32::from(source.samples[y * source.stride + x])
        };
        let mut line_start = start;
        for line in target.samples.chunks_mut(target.stride).take(target.height) {
            let mut place = line_start;
            for target in &mut line[..target.width] {
                let [x, y] = place.map(|value| (value >> FRACTION) as i32);
                let (right, down) = (x & (one - 1), y & (one - 1));
                let (x, y) = (x >> bits, y >> bits);
                let above = sample(x, y) * (one - right) + sample(x + 1, y) * right;
                let below = sample(x, y + 1) * (one - right) + sample(x + 1, y + 1) * right;
                let sum = above * (one - down) + below * down;
                *target = ((sum + rounding) >> (2 * bits)) as u8;
                place = [0, 1].map(|axis| place[axis] + step[0][axis]);
            }
            line_start = [0, 1].map(|axis| line_start[axis] + step[1][axis]);
        }
    }
}
