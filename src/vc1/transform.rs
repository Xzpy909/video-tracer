//! The inverse transforms, which are defined with whole numbers so that all
//! decoders get the same results.

use crate::idct::{self, Block};

/// Transforms eight values. `bias` is added to all of them.
#[inline(always)]
fn eight(x: [i32; 8], bias: i32) -> [i32; 8] {
    let sum = 12 * (x[0] + x[4]) + bias;
    let difference = 12 * (x[0] - x[4]) + bias;
    let (a, b) = (16 * x[2] + 6 * x[6], 6 * x[2] - 16 * x[6]);
    let even = [sum + a, difference + b, difference - b, sum - a];
    let odd = [
        16 * x[1] + 15 * x[3] + 9 * x[5] + 4 * x[7],
        15 * x[1] - 4 * x[3] - 16 * x[5] - 9 * x[7],
        9 * x[1] - 16 * x[3] + 4 * x[5] + 15 * x[7],
        4 * x[1] - 9 * x[3] + 15 * x[5] - 16 * x[7],
    ];
    std::array::from_fn(|i| match i {
        0..4 => even[i] + odd[i],
        _ => even[7 - i] - odd[7 - i],
    })
}

/// Transforms four values.
#[inline(always)]
fn four(x: [i32; 4], bias: i32) -> [i32; 4] {
    four_with(x, bias, [17, 22, 10])
}

#[inline(always)]
fn four_with(x: [i32; 4], bias: i32, [all, long, short]: [i32; 3]) -> [i32; 4] {
    let sum = all * (x[0] + x[2]) + bias;
    let difference = all * (x[0] - x[2]) + bias;
    let (a, b) = (long * x[1] + short * x[3], short * x[1] - long * x[3]);
    [sum + a, difference + b, difference - b, sum - a]
}

/// What comes out of the rows is stored with 16 bits.
fn rows<const N: usize>(block: &mut Block, count: usize, transform: impl Fn([i32; N]) -> [i32; N]) {
    for row in block.as_chunks_mut::<8>().0.iter_mut().take(count) {
        let values = transform(std::array::from_fn(|x| row[x].into()));
        for (target, value) in row.iter_mut().zip(values) {
            *target = value as i16;
        }
    }
}

fn columns<const N: usize>(
    block: &mut Block,
    count: usize,
    transform: impl Fn([i32; N]) -> [i32; N],
) {
    let source = *block;
    for x in 0..count {
        let values = transform(std::array::from_fn(|y| source[8 * y + x].into()));
        for (y, value) in values.into_iter().enumerate() {
            block[8 * y + x] = value as i16;
        }
    }
}

/// Transforms the first `width` x `height` coefficients of a block, where both are 4
/// or 8.
pub(super) fn exact(block: &mut Block, width: usize, height: usize) {
    if block[1..].iter().all(|&value| value == 0) {
        // Only the mean differs from 0, which is true for many blocks.
        let factor = |size| if size == 8 { 12 } else { 17 };
        let value = (factor(width) * i32::from(block[0]) + 4) >> 3;
        let value = (factor(height) * i32::from(value as i16) + 64) >> 7;
        return block.fill(value as i16);
    }
    match width {
        8 => rows(block, height, |x| eight(x, 4).map(|value| value >> 3)),
        _ => rows(block, height, |x| four(x, 4).map(|value| value >> 3)),
    }
    match height {
        8 => columns(block, width, |x| {
            let values = eight(x, 64);
            std::array::from_fn(|i| (values[i] + i32::from(i >= 4)) >> 7)
        }),
        _ => columns(block, width, |x| four(x, 64).map(|value| value >> 7)),
    }
}

/// The same for early encoders, which used an ordinary cosine transform.
pub(super) fn early(block: &mut Block, width: usize, height: usize) {
    // cos(k * PI / 8), or for the first one cos(PI / 4), with 15 and 12 bits.
    const ROW: [i32; 3] = [23170, 30274, 12540];
    const COLUMN: [i32; 3] = [2896, 3784, 1567];
    match (width, height) {
        (8, 8) => return idct::simple(block),
        (8, _) => {
            // With only four rows, the others stay 0.
            block[32..].fill(0);
            idct::simple_rows(block);
        }
        _ => rows(block, height, |x| {
            four_with(x, 1 << 10, ROW).map(|value| value >> 11)
        }),
    }
    match height {
        8 => idct::simple_columns(block),
        _ => columns(block, width, |x| {
            four_with(x, 1 << 16, COLUMN).map(|value| value >> 17)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mean_is_the_same_everywhere() {
        // The short way for such blocks has to give what the long one would.
        for size in [(8, 8), (8, 4), (4, 8), (4, 4)] {
            for value in [-2000, -77, -3, 1, 9, 100, 1999] {
                let mut block = [0; 64];
                block[0] = value;
                exact(&mut block, size.0, size.1);
                let mut long = [0; 64];
                (long[0], long[63]) = (value, 1);
                if size == (8, 8) {
                    long[63] = 0;
                    rows(&mut long, 8, |x| eight(x, 4).map(|value| value >> 3));
                    columns(&mut long, 8, |x| eight(x, 64).map(|value| value >> 7));
                } else {
                    exact(&mut long, size.0, size.1);
                }
                for y in 0..size.1 {
                    assert_eq!(block[8 * y..][..size.0], long[8 * y..][..size.0]);
                }
            }
        }
    }
}
