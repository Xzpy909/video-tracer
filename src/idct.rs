//! The inverse discrete cosine transform.
//!
//! The standards for MPEG video say how precise it has to be, but not what
//! exactly comes out. Small differences add up from frame to frame, so it is
//! best to do the same as the encoder. There are two versions here. One gives
//! the same results as the `simple` one in FFmpeg, which most encoders and
//! players are close to. The other one gives those of Xvid.

/// The coefficients of a block by rows, and what they become.
pub(crate) type Block = [i16; 64];

/// An inverse transform that works in place.
pub(crate) type Transform = fn(&mut Block);

/// Weights for one direction: `cos(i * PI / 16) * sqrt(2)`, for `i` from 1 to 7.
type Weights = [i32; 7];

/// Rounded to 14 bits. The one in the middle is a little too small, which keeps
/// the result of large values within 16 bits.
const WEIGHTS: Weights = [22725, 21407, 19266, 16383, 12873, 8867, 4520];

/// Transforms 8 values. `bias` is added to all of them, for rounding.
#[inline(always)]
fn transform_8(x: [i32; 8], w: &Weights, bias: i32) -> [i32; 8] {
    // Damaged data can have values that are too large, so nothing here may panic.
    let sum = |terms: [(i32, i32); 4]| {
        let products = terms.map(|(weight, value)| weight.wrapping_mul(value));
        products.into_iter().fold(0, i32::wrapping_add)
    };
    let [w1, w2, w3, w4, w5, w6, w7] = *w;
    let even = [
        [(w4, x[0]), (w2, x[2]), (w4, x[4]), (w6, x[6])],
        [(w4, x[0]), (w6, x[2]), (-w4, x[4]), (-w2, x[6])],
        [(w4, x[0]), (-w6, x[2]), (-w4, x[4]), (w2, x[6])],
        [(w4, x[0]), (-w2, x[2]), (w4, x[4]), (-w6, x[6])],
    ]
    .map(|terms| sum(terms).wrapping_add(bias));
    let odd = [
        [(w1, x[1]), (w3, x[3]), (w5, x[5]), (w7, x[7])],
        [(w3, x[1]), (-w7, x[3]), (-w1, x[5]), (-w5, x[7])],
        [(w5, x[1]), (-w1, x[3]), (w7, x[5]), (w3, x[7])],
        [(w7, x[1]), (-w5, x[3]), (w3, x[5]), (-w1, x[7])],
    ]
    .map(sum);
    let first = |i: usize| even[i].wrapping_add(odd[i]);
    let last = |i: usize| even[i].wrapping_sub(odd[i]);
    [
        first(0),
        first(1),
        first(2),
        first(3),
        last(3),
        last(2),
        last(1),
        last(0),
    ]
}

/// How one version of the transform rounds.
struct Rounding {
    weights: Weights,
    row_shift: u32,
    column_shift: u32,
    /// Added to each column before its transform, times the weight in the middle.
    column_bias: i32,
}

/// Does all rows and then all columns. `flat_row` gives the result for a row
/// that has only its first value.
#[inline(always)]
fn transform(block: &mut Block, how: &Rounding, flat_row: impl Fn(i32) -> i16) {
    transform_rows(block, how, flat_row);
    transform_columns(block, how);
}

#[inline(always)]
fn transform_rows(block: &mut Block, how: &Rounding, flat_row: impl Fn(i32) -> i16) {
    for row in block.as_chunks_mut::<8>().0 {
        if row[1..].iter().all(|&value| value == 0) {
            *row = [flat_row(row[0].into()); 8];
            continue;
        }
        let half = 1 << (how.row_shift - 1);
        let values = transform_8(row.map(i32::from), &how.weights, half);
        *row = values.map(|value| (value >> how.row_shift) as i16);
    }
}

#[inline(always)]
fn transform_columns(block: &mut Block, how: &Rounding) {
    let source = *block;
    let bias = how.weights[3] * how.column_bias;
    for x in 0..8 {
        let column = std::array::from_fn(|y| i32::from(source[8 * y + x]));
        let values = transform_8(column, &how.weights, bias);
        for y in 0..8 {
            block[8 * y + x] = (values[y] >> how.column_shift) as i16;
        }
    }
}

const SIMPLE: Rounding = Rounding {
    weights: WEIGHTS,
    row_shift: 11,
    column_shift: 20,
    column_bias: (1 << 19) / WEIGHTS[3],
};

/// The same results as FFmpeg's `simple` transform for 8 bits per sample.
pub(crate) fn simple(block: &mut Block) {
    simple_rows(block);
    simple_columns(block);
}

/// Only the first half of [`simple`]. Some formats have blocks with another height.
pub(crate) fn simple_rows(block: &mut Block) {
    transform_rows(block, &SIMPLE, |first| (first << 3) as i16);
}

/// Only the second half of [`simple`].
pub(crate) fn simple_columns(block: &mut Block) {
    transform_columns(block, &SIMPLE);
}

/// The same results as FFmpeg for ProRes with 10 bits per sample. The transform
/// is 0 for gray, so half of the largest sample is added.
pub(crate) fn prores_10(block: &mut Block) {
    const HOW: Rounding = Rounding {
        weights: [22725, 21407, 19265, 16384, 12873, 8867, 4520],
        row_shift: 15,
        column_shift: 18,
        column_bias: (1 << 13) + (1 << 17) / 16384,
    };
    transform(block, &HOW, |first| ((first + 1) >> 1) as i16);
}

/// The same with 12 bits per sample.
pub(crate) fn prores_12(block: &mut Block) {
    const HOW: Rounding = Rounding {
        weights: [45451, 42813, 38531, 32767, 25746, 17734, 9041],
        row_shift: 16,
        column_shift: 17,
        column_bias: (1 << 13) + (1 << 16) / 32767,
    };
    transform(block, &HOW, |first| ((first + 1) >> 1) as i16);
}

/// The same results as FFmpeg for ProRes RAW. They have 16 bits, and the values between the rows
/// and the columns even more.
pub(crate) fn prores_raw(block: &mut [i32; 64]) {
    const WEIGHTS: Weights = [22725, 21407, 19265, 16384, 12873, 8867, 4520];
    for row in block.as_chunks_mut::<8>().0 {
        *row = transform_8(*row, &WEIGHTS, 1 << 12).map(|value| value >> 13);
    }
    for x in 0..8 {
        let column = std::array::from_fn(|y| block[8 * y + x]);
        let values = transform_8(column, &WEIGHTS, 1 << 14);
        for y in 0..8 {
            block[8 * y + x] = values[y] >> 15;
        }
    }
}

/// The same results as FFmpeg for VC-3 with 10 bits per sample.
pub(crate) fn vc3_10(block: &mut Block) {
    const HOW: Rounding = Rounding {
        weights: [22725, 21407, 19265, 16384, 12873, 8867, 4520],
        row_shift: 12,
        column_shift: 19,
        column_bias: (1 << 18) / 16384,
    };
    transform(block, &HOW, |first| (first << 2) as i16);
}

/// The same with 12 bits per sample.
pub(crate) fn vc3_12(block: &mut Block) {
    const HOW: Rounding = Rounding {
        weights: [45451, 42813, 38531, 32767, 25746, 17734, 9041],
        row_shift: 16,
        column_shift: 17,
        column_bias: (1 << 16) / 32767,
    };
    transform(block, &HOW, |first| ((first + 1) >> 1) as i16);
}

/// The same results as Xvid. Files made with Xvid look best with it.
///
/// Each row is transformed with weights that already have the first factor for
/// the columns in them, so that those need less work.
pub(crate) fn xvid(block: &mut Block) {
    // cos(k * PI / 16) * sqrt(2), for the rows with these numbers.
    const W1: Weights = [31521, 29692, 26722, 22725, 17855, 12299, 6270];
    const W2: Weights = [29692, 27969, 25172, 21407, 16819, 11585, 5906];
    const W3: Weights = [26722, 25172, 22654, 19266, 15137, 10426, 5315];
    const W4: Weights = [22725, 21407, 19266, 16384, 12873, 8867, 4520];
    const ROWS: [(&Weights, i32); 8] = [
        (&W4, 65536),
        (&W1, 3597),
        (&W2, 2260),
        (&W3, 1203),
        (&W4, 0),
        (&W3, 120),
        (&W2, 512),
        (&W1, 512),
    ];
    for (row, (weights, bias)) in block.as_chunks_mut::<8>().0.iter_mut().zip(ROWS) {
        let values = transform_8(row.map(i32::from), weights, bias);
        *row = values.map(|value| (value >> 11) as i16);
    }

    /// Multiplies with a fraction of 65536.
    fn part(fraction: i32, value: i32) -> i32 {
        fraction.wrapping_mul(value) >> 16
    }
    // Tangents of PI / 16, PI / 8 and 3 * PI / 16, and the root of 1/8.
    const TAN_1: i32 = 0x32ec;
    const TAN_2: i32 = 0x6a0a;
    const TAN_3: i32 = 0xab0e;
    const ROOT: i32 = 0x5a82;
    let source = *block;
    for x in 0..8 {
        let c: [i32; 8] = std::array::from_fn(|y| i32::from(source[8 * y + x]));
        let (a, b) = (c[1] + part(TAN_1, c[7]), part(TAN_1, c[1]) - c[7]);
        let (d, e) = (c[3] + part(TAN_3, c[5]), part(TAN_3, c[3]) - c[5]);
        let (inner, outer) = (a - d, b + e);
        let odd = [
            a + d,
            2 * part(ROOT, inner + outer),
            2 * part(ROOT, inner - outer),
            b - e,
        ];
        let (f, g) = (c[2] + part(TAN_2, c[6]), part(TAN_2, c[2]) - c[6]);
        let (h, k) = (c[0] + c[4], c[0] - c[4]);
        let even = [h + f, k + g, k - g, h - f];
        for y in 0..4 {
            block[8 * y + x] = ((even[y] + odd[y]) >> 6) as i16;
            block[8 * (7 - y) + x] = ((even[y] - odd[y]) >> 6) as i16;
        }
    }
}

/// The inverse transform for blocks of DV where the first four rows of coefficients are
/// for the sum of the two fields, and the others for the difference. Here these rows take
/// turns. The results are the same as in FFmpeg.
pub(crate) fn fields_2_4_8(block: &mut Block) {
    // cos(PI / 8) and cos(3 * PI / 8), divided by the root of 2 and rounded to 12 bits.
    const C1: i32 = 2676;
    const C2: i32 = 1108;
    for rows in block.as_chunks_mut::<16>().0 {
        for x in 0..8 {
            let (sum, difference) = (rows[x], rows[8 + x]);
            rows[x] = sum.wrapping_add(difference);
            rows[8 + x] = sum.wrapping_sub(difference);
        }
    }
    simple_rows(block);
    let source = *block;
    for field in 0..2 {
        for x in 0..8 {
            let [a, b, c, d]: [i32; 4] =
                std::array::from_fn(|y| source[8 * (2 * y + field) + x].into());
            let even = [a + c, a - c].map(|value| (value << 11) + (1 << 16));
            let odd = [b * C1 + d * C2, b * C2 - d * C1];
            let values = [
                even[0] + odd[0],
                even[1] + odd[1],
                even[1] - odd[1],
                even[0] - odd[0],
            ];
            for (y, value) in values.into_iter().enumerate() {
                block[8 * (2 * y + field) + x] = (value >> 17) as i16;
            }
        }
    }
}

/// The transform of APV, which the standard defines exactly. It does not divide by 2^13 at the
/// end, because that depends on the number of bits. `has_details` is false if there is only the
/// first coefficient.
pub(crate) fn apv(block: &mut [i32; 64], has_details: bool) {
    const WEIGHTS: Weights = [89, 84, 75, 64, 50, 35, 18];
    if !has_details {
        *block = [((64 * block[0] + 64) >> 7) * 64; 64];
        return;
    }
    let source = *block;
    for x in 0..8 {
        let column = std::array::from_fn(|y| source[8 * y + x]);
        let values = transform_8(column, &WEIGHTS, 64);
        for y in 0..8 {
            block[8 * y + x] = values[y] >> 7;
        }
    }
    for row in block.as_chunks_mut::<8>().0 {
        *row = transform_8(*row, &WEIGHTS, 0);
    }
}

/// The same results as FFmpeg for the studio profile of MPEG-4, with 10 bits per sample.
pub(crate) fn studio_10(block: &mut [i32; 64]) {
    const WEIGHTS: Weights = [22725, 21407, 19265, 16384, 12873, 8867, 4520];
    for row in block.as_chunks_mut::<8>().0 {
        *row = transform_8(*row, &WEIGHTS, 1 << 12).map(|value| value >> 13);
    }
    for x in 0..8 {
        let column = std::array::from_fn(|y| block[8 * y + x]);
        let values = transform_8(column, &WEIGHTS, 1 << 20);
        for y in 0..8 {
            block[8 * y + x] = values[y] >> 21;
        }
    }
}

/// Writes a transformed block as samples.
#[inline]
pub(crate) fn put(block: &Block, samples: &mut [u8], stride: usize) {
    for (row, values) in samples.chunks_mut(stride).zip(block.as_chunks::<8>().0) {
        for (sample, &value) in row[..8].iter_mut().zip(values) {
            *sample = value.clamp(0, 255) as u8;
        }
    }
}

/// Adds a transformed block to samples.
#[inline]
pub(crate) fn add(block: &Block, samples: &mut [u8], stride: usize) {
    for (row, values) in samples.chunks_mut(stride).zip(block.as_chunks::<8>().0) {
        for (sample, &value) in row[..8].iter_mut().zip(values) {
            *sample = value.saturating_add(i16::from(*sample)).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn exact(block: &Block) -> [f64; 64] {
        let factor = |i: usize| if i == 0 { 0.125f64.sqrt() } else { 0.5 };
        let wave =
            |i: usize, at: usize| factor(i) * ((2 * at + 1) as f64 * i as f64 * PI / 16.0).cos();
        std::array::from_fn(|at| {
            let terms = block
                .iter()
                .enumerate()
                .map(|(i, &value)| f64::from(value) * wave(i / 8, at / 8) * wave(i % 8, at % 8));
            terms.sum()
        })
    }

    #[test]
    fn close_to_the_exact_values() {
        let mut state = 1u32;
        let mut random = |range: i32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as i32 % (2 * range + 1) - range
        };
        for transform in [simple as Transform, xvid] {
            let mut total = 0.0;
            for round in 0..500 {
                let mut block = [0; 64];
                for _ in 0..1 + round % 40 {
                    block[random(31) as usize & 63] = random(300) as i16;
                }
                let expected = exact(&block);
                transform(&mut block);
                for (&value, expected) in block.iter().zip(expected) {
                    let error = (f64::from(value) - expected).abs();
                    assert!(error < 1.6, "{value} instead of {expected}");
                    total += error;
                }
            }
            assert!(total / (500.0 * 64.0) < 0.27);
        }
    }

    #[test]
    fn samples_are_limited() {
        let mut block = [0; 64];
        block[..4].copy_from_slice(&[-5, 100, 300, i16::MAX]);
        let mut samples = [200; 80];
        put(&block, &mut samples, 10);
        assert_eq!(samples[..10], [0, 100, 255, 255, 0, 0, 0, 0, 200, 200]);
        add(&block, &mut samples, 10);
        assert_eq!(samples[..10], [0, 200, 255, 255, 0, 0, 0, 0, 200, 200]);
    }
}
