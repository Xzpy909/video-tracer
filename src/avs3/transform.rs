//! The inverse transforms of AVS3: a DCT with up to 64 values, and two others for blocks that
//! are split in four. The second transform of intra blocks is the one of AVS2.

use crate::avs2::transform::{SECOND, SMALLEST, across_4, down_4};

/// Cosines from 0 up to a quarter of a turn, in 64 steps.
#[rustfmt::skip]
const COSINES: [i32; 64] = [
    45, 45, 45, 45, 45, 45, 45, 45, 44, 44, 44, 44, 43, 43, 43, 42, 42, 41, 41, 40, 40, 39, 39, 38,
    38, 37, 36, 36, 35, 34, 34, 33, 32, 31, 30, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18,
    17, 16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 4, 3, 2, 1,
];

/// The DCT with 64 values, by frequency and then by place.
static DCT: [[i32; 64]; 32] = {
    let mut table = [[32; 64]; 32];
    let mut frequency = 1;
    while frequency < 32 {
        let mut place = 0;
        while place < 64 {
            // In units of a 128th of a half turn.
            let angle = (2 * place + 1) * frequency % 256;
            let angle = if angle > 128 { 256 - angle } else { angle };
            table[frequency][place] = match angle {
                0..64 => COSINES[angle],
                64 => 0,
                _ => -COSINES[128 - angle],
            };
            place += 1;
        }
        frequency += 1;
    }
    table
};

/// Sines from 0 up to a quarter of a turn, for the transforms with 4, 8, 16 and 32 values.
const SINES_4: [i32; 5] = [0, 15, 27, 37, 42];
const SINES_8: [i32; 9] = [0, 8, 16, 23, 30, 35, 39, 42, 44];
const SINES_16: [i32; 17] = [
    0, 4, 8, 13, 17, 20, 24, 28, 31, 34, 36, 39, 41, 42, 43, 44, 45,
];
const SINES_32: [i32; 33] = [
    0, 2, 4, 6, 9, 11, 13, 15, 17, 19, 21, 23, 25, 26, 28, 30, 31, 33, 34, 36, 37, 38, 39, 40, 41,
    42, 43, 43, 44, 44, 45, 45, 45,
];

/// Which transform is used in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dct,
    /// The eighth kind of DCT, where the values get smaller towards the end.
    Falling,
    /// The seventh kind of DST, where they get larger.
    Rising,
}

/// A factor of a transform with `size` values.
fn factor(kind: Kind, size: usize, frequency: usize, place: usize) -> i32 {
    if kind == Kind::Dct {
        let step = 64 / size;
        // Short transforms have the same values at every few frequencies.
        return match frequency * step {
            frequency @ 0..32 => DCT[frequency][place],
            // These are not in the table.
            frequency => {
                let angle = (2 * place + 1) * frequency % 256;
                let angle = angle.min(256 - angle);
                match angle {
                    0..64 => COSINES[angle],
                    64 => 0,
                    _ => -COSINES[128 - angle],
                }
            }
        };
    }
    // In units of a half turn divided by this.
    let half = 2 * size as i32 + 1;
    let (k, n) = (frequency as i32, place as i32);
    let angle = match kind {
        Kind::Rising => (2 * k + 1) * (n + 1),
        _ => (half - (2 * k + 1) * (2 * n + 1)) / 2,
    };
    let angle = angle.rem_euclid(2 * half);
    let (angle, sign) = if angle > half {
        (angle - half, -1)
    } else {
        (angle, 1)
    };
    let angle = angle.min(half - angle) as usize;
    sign * match size {
        4 => SINES_4[angle],
        8 => SINES_8[angle],
        16 => SINES_16[angle],
        _ => SINES_32[angle],
    }
}

/// Room for the largest block.
pub type Block = [i32; 64 * 64];

/// What to do with a block.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub width: usize,
    pub height: usize,
    /// How many columns and rows can have coefficients that are not 0. At most 32 do.
    pub used: (usize, usize),
    /// The transforms of the rows and of the columns.
    pub kinds: [Kind; 2],
    pub second: Second,
}

/// The second transform, for the lowest frequencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Second {
    None,
    /// The smallest blocks have another transform instead of the DCT.
    Smallest,
    /// Whether it is done for rows and for columns.
    Lowest(bool, bool),
}

/// Turns coefficients into differences. They come without gaps between the rows, and so do the
/// results.
pub fn inverse(block: &mut Block, plan: Plan, bits: u32) {
    let Plan { width, height, .. } = plan;
    let mut used = plan.used;
    let limit = 1 << bits;
    match plan.second {
        Second::None => {}
        Second::Smallest => {
            down_4(block, 4, &SMALLEST, 5);
            across_4(block, 4, &SMALLEST, 22 - bits, limit);
            return;
        }
        Second::Lowest(rows, columns) => {
            if rows {
                across_4(block, width, &SECOND, 7, 1 << 15);
            }
            if columns {
                down_4(block, width, &SECOND, 7);
            }
            used = (used.0.max(4), used.1.max(4));
        }
    }
    let mut room = [0; 64 * 32];
    let [across, down] = plan.kinds;
    // Only the columns with something in them, which become rows.
    lines(
        block,
        (width, used.0),
        (height, used.1),
        down,
        &mut room,
        5,
        1 << 15,
    );
    lines(
        &room,
        (height, height),
        (width, used.0),
        across,
        block,
        20 - bits,
        limit,
    );
}

/// Does `count` transforms with `size` values side by side, where a row of the source has
/// `stride` values. The results have rows and columns swapped. Only the first `used`
/// frequencies can have something in them.
fn lines(
    source: &[i32],
    (stride, count): (usize, usize),
    (size, used): (usize, usize),
    kind: Kind,
    target: &mut [i32],
    shift: u32,
    limit: i32,
) {
    let half = 1 << (shift - 1);
    let round = |value: i32| ((value + half) >> shift).clamp(-limit, limit - 1);
    if kind == Kind::Dct {
        for place in 0..size / 2 {
            // Even and odd frequencies.
            let mut sums = [[0i32; 64]; 2];
            for (frequency, row) in source.chunks_exact(stride).take(used).enumerate() {
                let factor = factor(kind, size, frequency, place);
                for (sum, &value) in sums[frequency & 1][..count].iter_mut().zip(row) {
                    *sum += factor * value;
                }
            }
            let [even, odd] = &sums;
            for (line, (even, odd)) in even.iter().zip(odd).take(count).enumerate() {
                target[line * size + place] = round(even + odd);
                target[line * size + size - 1 - place] = round(even - odd);
            }
        }
        return;
    }
    for place in 0..size {
        let mut sums = [0i32; 64];
        for (frequency, row) in source.chunks_exact(stride).take(used).enumerate() {
            let factor = factor(kind, size, frequency, place);
            for (sum, &value) in sums[..count].iter_mut().zip(row) {
                *sum += factor * value;
            }
        }
        for (line, &sum) in sums[..count].iter().enumerate() {
            target[line * size + place] = round(sum);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    #[test]
    fn factors_are_right() {
        for size in [4usize, 8, 16, 32, 64] {
            let n = size as f64;
            for frequency in 0..size.min(32) {
                for place in 0..size {
                    let (k, x) = (frequency as f64, place as f64);
                    let scale = 32.0 * n.sqrt();
                    let first = if frequency == 0 { 0.5f64.sqrt() } else { 1.0 };
                    let dct = (PI * k * (x + 0.5) / n).cos() * first * (2.0 / n).sqrt();
                    let scale_odd = scale * (2.0 / (n + 0.5)).sqrt();
                    let falling = (PI * (k + 0.5) * (x + 0.5) / (n + 0.5)).cos();
                    let rising = (PI * (k + 0.5) * (x + 1.0) / (n + 0.5)).sin();
                    let compare = |kind, value: f64| {
                        let found = factor(kind, size, frequency, place);
                        assert_eq!(found, value.round() as i32, "{kind:?} {size}");
                    };
                    compare(Kind::Dct, scale * dct);
                    if size < 64 {
                        compare(Kind::Falling, scale_odd * falling);
                        compare(Kind::Rising, scale_odd * rising);
                    }
                }
            }
        }
    }
}
