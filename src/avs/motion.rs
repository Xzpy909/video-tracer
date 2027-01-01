//! Vectors, and prediction from other pictures.

use super::Distances;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::{Lines, Picture};

/// There is no block, or it cannot be used.
pub const MISSING: i8 = -1;
/// The block is not predicted from other pictures.
pub const INTRA: i8 = -2;
/// The block is not predicted in this direction.
pub const UNUSED: i8 = -3;

/// Where a block comes from, in quarters of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vector {
    pub x: i16,
    pub y: i16,
    /// The reference picture: 0 for the last one, 1 for the one before. Or one of the values
    /// above.
    pub source: i8,
}

impl Vector {
    pub const fn none(source: i8) -> Vector {
        Vector { x: 0, y: 0, source }
    }
}

/// Which vector is taken if it points to the same picture. Otherwise it is the middle of all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guess {
    Middle,
    Left,
    Top,
    Corner,
}

/// The vectors around a macroblock and in it, for one direction. Every block has its left
/// neighbour before it, and the one above 4 places before.
#[derive(Debug, Clone, Copy)]
pub struct Around(pub [Vector; 12]);

/// Where the blocks of the macroblock are there.
pub const BLOCKS: [usize; 4] = [5, 6, 9, 10];

impl Around {
    /// The vectors that are not known yet do not belong to this macroblock.
    pub fn new() -> Around {
        let mut vectors = [Vector::none(MISSING); 12];
        for at in BLOCKS {
            vectors[at].source = UNUSED;
        }
        Around(vectors)
    }

    pub fn blocks(&self) -> [Vector; 4] {
        BLOCKS.map(|at| self.0[at])
    }

    /// The blocks around one: left, above, and above to the right. `is_wide` tells that it is as
    /// wide as the macroblock.
    fn neighbours(&self, block: usize, is_wide: bool) -> [Vector; 3] {
        let at = BLOCKS[block];
        let right = match (block, is_wide) {
            (0, true) => Some(3),
            (2, true) => Some(4),
            (3, _) => None,
            _ => Some(at - 3),
        };
        let corner = right.map(|at| self.0[at]).filter(|v| v.source != MISSING);
        [
            self.0[at - 1],
            self.0[at - 4],
            // If there is none, it is the one to the left.
            corner.unwrap_or(self.0[at - 5]),
        ]
    }

    /// Guesses the vector of a block.
    pub fn guess(
        &self,
        block: usize,
        is_wide: bool,
        guess: Guess,
        source: i8,
        distances: &Distances,
    ) -> Vector {
        let around = self.neighbours(block, is_wide);
        let mut usable = around.iter().filter(|vector| vector.source >= 0);
        let found = match (usable.next(), usable.next(), guess) {
            (Some(only), None, _) => Some(only),
            (_, _, Guess::Left) => around[..1].iter().find(|v| v.source == source),
            (_, _, Guess::Top) => around[1..2].iter().find(|v| v.source == source),
            (_, _, Guess::Corner) => around[2..].iter().find(|v| v.source == source),
            _ => None,
        };
        let (x, y) = match found {
            Some(vector) => (vector.x, vector.y),
            None => middle(around.map(|vector| distances.scale(vector, source))),
        };
        Vector { x, y, source }
    }

    /// Guesses the vector of a macroblock that only says that it is skipped.
    pub fn guess_skipped(&self, distances: &Distances) -> Vector {
        let [left, top, _] = self.neighbours(0, true);
        let stands = |vector: Vector| {
            vector.source == MISSING || (vector.x, vector.y, vector.source) == (0, 0, 0)
        };
        match stands(left) || stands(top) {
            true => Vector::none(0),
            false => self.guess(0, true, Guess::Middle, 0, distances),
        }
    }
}

/// The vector between the two that are closest to each other.
fn middle(vectors: [(i32, i32); 3]) -> (i16, i16) {
    let [a, b, c] = vectors;
    let distance = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() + (a.1 - b.1).abs();
    let distances = [distance(a, b), distance(b, c), distance(c, a)];
    let mut sorted = distances;
    sorted.sort_unstable();
    let (x, y) = match distances.iter().position(|&d| d == sorted[1]) {
        Some(0) => c,
        Some(1) => a,
        _ => b,
    };
    (x as i16, y as i16)
}

/// Reads how far a vector is from the guess.
pub fn read_vector(bits: &mut BitReader, vector: &mut Vector) -> Result<()> {
    let x = i32::from(vector.x) + super::residue::read_signed(bits)?;
    let y = i32::from(vector.y) + super::residue::read_signed(bits)?;
    let (Ok(x), Ok(y)) = (x.try_into(), y.try_into()) else {
        return Err(Error::Invalid("a vector is too long"));
    };
    (vector.x, vector.y) = (x, y);
    Ok(())
}

/// A macroblock for Y, Cb and Cr. Each row has 16 samples, and for Cb and Cr only the first
/// eight count.
pub type Prediction = [[u8; 256]; 3];

const WHOLE: [i32; 6] = [0, 0, 1, 0, 0, 0];
const HALF: [i32; 6] = [0, -1, 5, 5, -1, 0];
const QUARTER: [i32; 6] = [-1, -2, 96, 42, -7, 0];
const THREE_QUARTERS: [i32; 6] = [0, -7, 42, 96, -2, -1];

/// What the samples from two before on are multiplied with by the quarter, and the shift.
const FILTERS: [([i32; 6], u32); 4] = [(WHOLE, 0), (QUARTER, 7), (HALF, 3), (THREE_QUARTERS, 7)];

/// Predicts a part of a macroblock with 8x8 or 16x16 samples. `x` and `y` are its place in the
/// picture, and `at` is its place in the macroblock.
pub fn predict(
    target: &mut Prediction,
    source: &Picture<u8>,
    (x, y): (usize, usize),
    at: (usize, usize),
    is_whole: bool,
    vector: Vector,
) {
    match is_whole {
        true => predict_part::<16, 8>(target, source, (x, y), at, vector),
        false => predict_part::<8, 4>(target, source, (x, y), at, vector),
    }
}

fn predict_part<const W: usize, const C: usize>(
    target: &mut Prediction,
    source: &Picture<u8>,
    (x, y): (usize, usize),
    at: (usize, usize),
    vector: Vector,
) {
    let left = 4 * (x + at.0) as i32 + i32::from(vector.x);
    let top = 4 * (y + at.1) as i32 + i32::from(vector.y);
    let mut room = [0; 21 * 21];
    let view = source.planes[0].view(Lines::All);
    let (block, stride) = view.block((left >> 2) - 2, (top >> 2) - 2, W + 5, W + 5, &mut room);
    let quarters = ((left & 3) as usize, (top & 3) as usize);
    predict_luma::<W>(&mut target[0][16 * at.1 + at.0..], block, stride, quarters);
    let [right, down] = [left & 7, top & 7].map(|value| value as u32);
    let factors = [
        (8 - right) * (8 - down),
        right * (8 - down),
        (8 - right) * down,
        right * down,
    ];
    for (target, plane) in target[1..].iter_mut().zip(&source.planes[1..]) {
        let mut room = [0; 9 * 9];
        let view = plane.view(Lines::All);
        let (block, stride) = view.block(left >> 3, top >> 3, C + 1, C + 1, &mut room);
        let rows = target[8 * at.1 + at.0 / 2..].chunks_mut(16).take(C);
        for (row, above) in rows.zip(block.chunks(stride).zip(block[stride..].chunks(stride))) {
            let (above, below) = (&above.0[..C + 1], &above.1[..C + 1]);
            for (x, sample) in row[..C].iter_mut().enumerate() {
                let sum = factors[0] * u32::from(above[x])
                    + factors[1] * u32::from(above[x + 1])
                    + factors[2] * u32::from(below[x])
                    + factors[3] * u32::from(below[x + 1]);
                *sample = ((sum + 32) >> 6) as u8;
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Set by sums that do not fit into 16 bits. FFmpeg gets these wrong.
    pub(super) static HAS_LARGE_SUMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The block starts two rows above the place, and two samples to the left.
fn predict_luma<const W: usize>(
    target: &mut [u8],
    block: &[u8],
    stride: usize,
    (right, down): (usize, usize),
) {
    if (right, down) == (0, 0) {
        let rows = target
            .chunks_mut(16)
            .zip(block[2 * stride..].chunks(stride));
        rows.take(W)
            .for_each(|(row, block)| row[..W].copy_from_slice(&block[2..][..W]));
        return;
    }
    // Between four samples it is the mean of the middle and the closest one.
    let is_diagonal = right % 2 == 1 && down % 2 == 1;
    let filter = |quarter: usize| match is_diagonal {
        true => FILTERS[2],
        false => FILTERS[quarter],
    };
    let ((across, first_shift), (along, second_shift)) = (filter(right), filter(down));
    let mut sums = [[0i32; W]; 21];
    for (sums, row) in sums[..W + 5].iter_mut().zip(block.chunks(stride)) {
        let row = &row[..W + 5];
        if right == 0 {
            for (sum, &sample) in sums.iter_mut().zip(&row[2..]) {
                *sum = sample.into();
            }
            continue;
        }
        for (x, sum) in sums.iter_mut().enumerate() {
            let samples: [u8; 6] = std::array::from_fn(|i| row[x + i]);
            *sum = (0..6).map(|i| across[i] * i32::from(samples[i])).sum();
        }
        #[cfg(test)]
        if down != 0 && sums.iter().any(|&sum| i16::try_from(sum).is_err()) {
            HAS_LARGE_SUMS.set(true);
        }
    }
    let shift = first_shift + second_shift + u32::from(is_diagonal);
    let round = 1 << shift >> 1;
    let closest = &block[(2 + usize::from(down == 3)) * stride + 2 + usize::from(right == 3)..];
    for (y, row) in target.chunks_mut(16).take(W).enumerate() {
        let rows: &[[i32; W]; 6] = sums[y..][..6].try_into().unwrap();
        let mut total = [0; W];
        if down == 0 {
            total = rows[2];
        } else {
            for (factor, row) in along.into_iter().zip(rows) {
                for (total, sum) in total.iter_mut().zip(row) {
                    *total += factor * sum;
                }
            }
        }
        if is_diagonal {
            for (total, &sample) in total.iter_mut().zip(&closest[y * stride..]) {
                *total += 64 * i32::from(sample);
            }
        }
        for (sample, total) in row[..W].iter_mut().zip(total) {
            *sample = ((total + round) >> shift).clamp(0, 255) as u8;
        }
    }
}

/// Takes the mean of two predictions.
pub fn average(a: &mut Prediction, b: &Prediction, at: (usize, usize), is_whole: bool) {
    for (plane, (a, b)) in a.iter_mut().zip(b).enumerate() {
        let (size, shift) = (if is_whole { 16 } else { 8 }, usize::from(plane > 0));
        let first = 16 * (at.1 >> shift) + (at.0 >> shift);
        let rows = a[first..].chunks_mut(16).zip(b[first..].chunks(16));
        for (a, b) in rows.take(size >> shift) {
            for (a, b) in a.iter_mut().zip(b).take(size >> shift) {
                *a = ((u16::from(*a) + u16::from(*b) + 1) >> 1) as u8;
            }
        }
    }
}
