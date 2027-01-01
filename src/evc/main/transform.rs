//! The inverse transforms of the Main profile, for blocks with other shapes too.

use crate::evc::transform::{self as baseline, Block, pass_back};

/// How a block was transformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// As in the Baseline profile.
    Plain,
    /// With values that are rounded after the first direction.
    Rounded,
    /// With waves that start or end at a side. The flags tell if they end there, for the rows
    /// and for the columns.
    Sides([bool; 2]),
}

/// Sines from 0 up to half a turn for 4, 8, 16 and 32 values, without the falling part.
const SINES: [&[i32]; 4] = [
    &[0, 29, 55, 74, 84],
    &[0, 16, 32, 46, 59, 70, 79, 84, 87],
    &[
        0, 8, 17, 25, 33, 41, 48, 55, 62, 67, 73, 77, 81, 84, 87, 88, 89,
    ],
    &[
        0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 42, 46, 49, 53, 56, 60, 63, 66, 69, 71, 74, 76, 78,
        81, 82, 84, 85, 87, 88, 89, 89, 90, 90,
    ],
];

/// Turns coefficients into differences. Only the first `used` columns and rows can have
/// something in them.
pub fn inverse(
    block: &mut Block,
    logs: (u32, u32),
    used: (usize, usize),
    scale: i32,
    bits: u32,
    kind: Kind,
) {
    let (width, height) = (1usize << logs.0, 1usize << logs.1);
    let is_odd = !(logs.0 + logs.1).is_multiple_of(2);
    // The square root of 2.
    let (scale, more) = if is_odd { (scale * 181, 8) } else { (scale, 0) };
    let shift = bits + (logs.0 + logs.1) / 2 + more - 9;
    let half = (1i64 << shift) >> 1;
    for row in block.chunks_exact_mut(width).take(used.1) {
        for value in &mut row[..used.0] {
            let product = i64::from(*value) * i64::from(scale);
            *value = ((product + half) >> shift).clamp(-32768, 32767) as i16;
        }
    }
    let mut values = [0i32; 64 * 64];
    let mut widen = |block: &mut Block| {
        let block = &mut block[..width * height];
        for (value, other) in values.iter_mut().zip(block) {
            *value = std::mem::take(other).into();
        }
        values
    };
    let (size, turned) = ((width, height), (height, width));
    let last = 20 - bits;
    match kind {
        Kind::Plain => baseline::transform(block, size, used, bits),
        Kind::Rounded => {
            pass_back::<i32>(&widen(block), block, size, used, 7);
            pass_back::<i32>(&widen(block), block, turned, (height, used.0), last);
        }
        Kind::Sides([across, down]) => {
            pass_sides(&widen(block), block, size, used, down, 7);
            pass_sides(&widen(block), block, turned, (height, used.0), across, last);
        }
    }
}

/// Transforms the columns, and swaps them with the rows.
fn pass_sides(
    source: &[i32],
    target: &mut Block,
    (width, height): (usize, usize),
    used: (usize, usize),
    ends_there: bool,
    shift: u32,
) {
    let sines = SINES[height.ilog2() as usize - 2];
    let turn = 2 * height + 1;
    let sine = |angle: usize| {
        let angle = angle % (2 * turn);
        let (angle, is_negative) = match angle.checked_sub(turn) {
            Some(angle) => (angle, true),
            None => (angle, false),
        };
        let value = sines[angle.min(turn - angle)];
        if is_negative { -value } else { value }
    };
    let mut factors = [[0; 32]; 32];
    for (row, factors) in factors[..used.1].iter_mut().enumerate() {
        for (place, factor) in factors[..height].iter_mut().enumerate() {
            *factor = match ends_there {
                false => sine((2 * row + 1) * (place + 1)),
                // Half a turn minus the angle, where whole turns keep it above zero.
                true => sine((turn + 2 * turn * height - (2 * row + 1) * (2 * place + 1)) / 2),
            };
        }
    }
    for (column, target) in target.chunks_exact_mut(height).take(used.0).enumerate() {
        let mut sums = [1 << (shift - 1); 32];
        for (row, factors) in factors[..used.1].iter().enumerate() {
            let value = source[row * width + column];
            for (sum, factor) in sums[..height].iter_mut().zip(factors) {
                *sum += value * factor;
            }
        }
        for (target, sum) in target.iter_mut().zip(sums) {
            *target = (sum >> shift).clamp(-32768, 32767) as i16;
        }
    }
}
