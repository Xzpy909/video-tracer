//! Prediction with vectors in steps of a quarter of a sample.

use crate::motion::{Mode, Target};
use crate::picture::View;

/// Blocks do not look at samples outside of the 9x9 or 17x17 that they need at
/// least. They repeat those at the edge in reverse order instead.
const MOST: usize = 17;

/// Predicts a block of 8x8 or 16x16 samples. `x` and `y` are its place in the
/// reference picture, in quarters of a sample. `is_old` selects the way of an early
/// encoder.
pub(super) fn predict(target: Target, source: View, x: i32, y: i32, mode: Mode, is_old: bool) {
    match target.width {
        16 => with_width::<16>(target, source, x, y, mode, is_old),
        8 => with_width::<8>(target, source, x, y, mode, is_old),
        width => unreachable!("no block is {width} samples wide"),
    }
}

type Rows<const W: usize> = [[u8; W]; MOST];

/// Finds the values halfway between 8 samples or groups of samples, from
/// those at the same place.
#[inline(always)]
fn halfway(samples: [i16; 8], rounding: i16) -> u8 {
    let [a, b, c, d, e, f, g, h] = samples;
    let sum = (d + e) * 20 - (c + f) * 6 + (b + g) * 3 - (a + h);
    ((sum + rounding) >> 5).clamp(0, 255) as u8
}

fn with_width<const W: usize>(
    target: Target,
    source: View,
    x: i32,
    y: i32,
    mode: Mode,
    is_old: bool,
) {
    debug_assert_eq!(target.height, W);
    let down = u16::from(mode == Mode::PutDown);
    let rounding = 16 - down as i16;
    let (right, below) = ((x & 3) as usize, (y & 3) as usize);
    let count = W + usize::from(below > 0);
    let mut room = [0; MOST * MOST];
    let (block, stride) = source.block(x >> 2, y >> 2, W + 1, W + 1, &mut room);

    let copy = |x: usize| {
        let mut rows: Rows<W> = [[0; W]; MOST];
        for (row, target) in rows[..count].iter_mut().enumerate() {
            target.copy_from_slice(&block[row * stride + x..][..W]);
        }
        rows
    };
    let between_columns = || {
        let mut rows: Rows<W> = [[0; W]; MOST];
        for (row, target) in rows[..count].iter_mut().enumerate() {
            let source = &block[row * stride..][..W + 1];
            let mut line = [0; MOST + 6];
            for (sample, &source) in line[3..].iter_mut().zip(source) {
                *sample = i16::from(source);
            }
            for i in 0..3 {
                line[2 - i] = line[3 + i];
                line[W + 4 + i] = line[W + 3 - i];
            }
            for (x, target) in target.iter_mut().enumerate() {
                *target = halfway(line[x..x + 8].try_into().unwrap(), rounding);
            }
        }
        rows
    };
    let between_rows = |source: &Rows<W>| {
        let mut rows: Rows<W> = [[0; W]; MOST];
        for (row, target) in rows[..W].iter_mut().enumerate() {
            let near: [&[u8; W]; 8] = std::array::from_fn(|i| {
                let place = row as i32 + i as i32 - 3;
                let last = W as i32;
                let place = match place {
                    ..0 => -1 - place,
                    _ if place > last => 2 * last + 1 - place,
                    _ => place,
                };
                &source[place as usize]
            });
            for (x, target) in target.iter_mut().enumerate() {
                *target = halfway(near.map(|row| i16::from(row[x])), rounding);
            }
        }
        rows
    };
    let mean = |a: &[[u8; W]], b: &[[u8; W]]| {
        let mut rows: Rows<W> = [[0; W]; MOST];
        for ((target, a), b) in rows[..count].iter_mut().zip(a).zip(b) {
            for ((target, &a), &b) in target.iter_mut().zip(a).zip(b) {
                *target = ((u16::from(a) + u16::from(b) + 1 - down) >> 1) as u8;
            }
        }
        rows
    };

    // To the next whole sample, for three quarters.
    let (next_column, next_row) = (right / 3, below / 3);
    let result = if is_old && right % 2 == 1 && below > 0 {
        // Takes the mean of all four values around at once.
        let across = between_columns();
        let both = between_rows(&across);
        let whole = copy(next_column);
        let upright = between_rows(&whole);
        if below == 2 {
            mean(&upright, &both)
        } else {
            let mut rows = both;
            for (y, row) in rows[..W].iter_mut().enumerate() {
                for (x, sample) in row.iter_mut().enumerate() {
                    let near = [
                        whole[y + next_row][x],
                        across[y + next_row][x],
                        upright[y][x],
                        *sample,
                    ];
                    let sum: u16 = near.map(u16::from).iter().sum();
                    *sample = ((sum + 2 - down) >> 2) as u8;
                }
            }
            rows
        }
    } else {
        let across = match right {
            0 => copy(0),
            2 => between_columns(),
            _ => mean(&between_columns(), &copy(next_column)),
        };
        match below {
            0 => across,
            2 => between_rows(&across),
            _ => mean(&between_rows(&across), &across[next_row..]),
        }
    };
    for (line, row) in target.samples.chunks_mut(target.stride).zip(&result[..W]) {
        for (sample, &value) in line.iter_mut().zip(row) {
            *sample = match mode {
                Mode::Average | Mode::AverageDown => {
                    ((u16::from(*sample) + u16::from(value) + 1) >> 1) as u8
                }
                Mode::Put | Mode::PutDown => value,
            };
        }
    }
}
