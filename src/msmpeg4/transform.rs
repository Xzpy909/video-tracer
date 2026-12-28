//! The inverse transform of WMV2. It is defined exactly, so that all decoders get the same.

use crate::idct::Block;

/// `cos(i * PI / 16) * sqrt(2)`, for `i` from 1 to 7, with 11 bits.
const WEIGHTS: [i32; 7] = [2841, 2676, 2408, 2048, 1609, 1108, 565];

/// Transforms 8 values. `rounds` is done with products, and `bias` is added to all results.
#[inline(always)]
fn eight(x: [i32; 8], rounds: impl Fn(i32) -> i32, bias: i32) -> [i32; 8] {
    let [w1, w2, w3, w4, w5, w6, w7] = WEIGHTS;
    // Damaged data can have values that are too large, so nothing here may panic.
    let pair = |a: i32, x: i32, b: i32, y: i32| rounds(a.wrapping_mul(x) + b.wrapping_mul(y));
    let a1 = pair(w1, x[1], w7, x[7]);
    let a7 = pair(w7, x[1], -w1, x[7]);
    let a5 = pair(w5, x[5], w3, x[3]);
    let a3 = pair(w3, x[5], -w5, x[3]);
    let a2 = pair(w2, x[2], w6, x[6]);
    let a6 = pair(w6, x[2], -w2, x[6]);
    // These can be divided without a rest, or they are not divided at all.
    let a0 = pair(w4, x[0], w4, x[4]);
    let a4 = pair(w4, x[0], -w4, x[4]);
    // 181 / 256 is close to the root of 1/2.
    let part = |value: i32| value.wrapping_mul(181).wrapping_add(128) >> 8;
    let s1 = part(a1 - a5 + a7 - a3);
    let s2 = part(a1 - a5 - a7 + a3);
    [
        a0 + a2 + a1 + a5,
        a4 + a6 + s1,
        a4 - a6 + s2,
        a0 - a2 + a7 + a3,
        a0 - a2 - a7 - a3,
        a4 - a6 - s2,
        a4 + a6 - s1,
        a0 + a2 - a1 - a5,
    ]
    .map(|value| value + bias)
}

pub fn whole(block: &mut Block) {
    for row in block.as_chunks_mut::<8>().0 {
        let values = eight(row.map(i32::from), |value| value, 1 << 7);
        *row = values.map(|value| (value >> 8) as i16);
    }
    let source = *block;
    for x in 0..8 {
        let column = std::array::from_fn(|y| i32::from(source[8 * y + x]));
        let values = eight(column, |value| (value + 4) >> 3, 1 << 13);
        for (y, value) in values.into_iter().enumerate() {
            block[8 * y + x] = (value >> 14) as i16;
        }
    }
}
