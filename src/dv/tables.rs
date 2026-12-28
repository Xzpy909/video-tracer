//! The constant tables of DV, with the values from ITU-R BT.1618 and BT.1620.

use crate::vlc::Vlc;

/// Weights of the coefficients in the order in which they are stored, times 2^14.
#[rustfmt::skip]
pub(super) const WEIGHTS: [u16; 64] = [
    32768, 16705, 16705, 17734, 17032, 17734, 18205, 18081, 18081, 18205, 18725, 18562, 19195,
    18562, 18725, 19266, 19091, 19705, 19705, 19091, 19266, 21407, 19643, 20267, 20228, 20267,
    19643, 21407, 22725, 21826, 20853, 20806, 20806, 20853, 21826, 22725, 23170, 23170, 21407,
    21400, 21407, 23170, 23170, 24598, 23786, 22018, 22018, 23786, 24598, 25251, 24465, 22654,
    24465, 25251, 25972, 25172, 25172, 25972, 26722, 27969, 26722, 29692, 29692, 31521,
];

/// The same for blocks where the difference between the fields is transformed apart.
#[rustfmt::skip]
pub(super) const FIELD_WEIGHTS: [u16; 64] = [
    32768, 16384, 16705, 16705, 17734, 17734, 17734, 17734, 18081, 18081, 18725, 18725, 21407,
    21407, 19091, 19091, 19195, 19195, 18205, 18205, 18725, 18725, 19705, 19705, 20267, 20267,
    21826, 21826, 23170, 23170, 20806, 20806, 20267, 20267, 19266, 19266, 21407, 21407, 20853,
    20853, 21400, 21400, 23786, 23786, 24465, 24465, 22018, 22018, 23170, 23170, 22725, 22725,
    24598, 24598, 24465, 24465, 25172, 25172, 27969, 27969, 25972, 25972, 29692, 29692,
];

/// The order of the coefficients in such blocks. The rows of the sum and of the
/// difference take turns.
#[rustfmt::skip]
pub(super) const FIELD_ORDER: [u8; 64] = [
    0, 8, 1, 9, 16, 24, 2, 10, 17, 25, 32, 40, 48, 56, 33, 41, 18, 26, 3, 11, 4, 12, 19, 27, 34,
    42, 49, 57, 50, 58, 35, 43, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 51, 59, 52, 60, 37, 45,
    22, 30, 7, 15, 23, 31, 38, 46, 53, 61, 54, 62, 39, 47, 55, 63,
];

/// Weights of luma and chroma for 1080 lines, times 128.
#[rustfmt::skip]
pub(super) const WEIGHTS_1080: [[u16; 64]; 2] = [
    [
        128, 16, 16, 17, 17, 17, 18, 18, 18, 18, 18, 18, 19, 18, 18, 19, 19, 19, 19, 19, 19, 42,
        38, 40, 40, 40, 38, 42, 44, 43, 41, 41, 41, 41, 43, 44, 45, 45, 42, 42, 42, 45, 45, 48,
        46, 43, 43, 46, 48, 49, 48, 44, 48, 49, 101, 98, 98, 101, 104, 109, 104, 116, 116, 123,
    ],
    [
        128, 16, 16, 17, 17, 17, 25, 25, 25, 25, 26, 25, 26, 25, 26, 26, 26, 27, 27, 26, 26, 42,
        38, 40, 40, 40, 38, 42, 44, 43, 41, 41, 41, 41, 43, 44, 91, 91, 84, 84, 84, 91, 91, 96,
        93, 86, 86, 93, 96, 197, 191, 177, 191, 197, 203, 197, 197, 203, 209, 219, 209, 232,
        232, 246,
    ],
];

/// The same for 720 lines.
#[rustfmt::skip]
pub(super) const WEIGHTS_720: [[u16; 64]; 2] = [
    [
        128, 16, 16, 17, 17, 17, 18, 18, 18, 18, 18, 18, 19, 18, 18, 19, 19, 19, 19, 19, 19, 42,
        38, 40, 40, 40, 38, 42, 44, 43, 41, 41, 41, 41, 43, 44, 68, 68, 63, 63, 63, 68, 68, 96,
        92, 86, 86, 92, 96, 98, 96, 88, 96, 98, 202, 196, 196, 202, 208, 218, 208, 232, 232,
        246,
    ],
    [
        128, 24, 24, 26, 26, 26, 36, 36, 36, 36, 36, 36, 38, 36, 36, 38, 38, 38, 38, 38, 38, 84,
        76, 80, 80, 80, 76, 84, 88, 86, 82, 82, 82, 82, 86, 88, 182, 182, 168, 168, 168, 182,
        182, 192, 186, 192, 172, 186, 192, 394, 382, 354, 382, 394, 406, 394, 394, 406, 418,
        438, 418, 464, 464, 492,
    ],
];

/// The quantizer of high definition video, by its number.
pub(super) const HD_STEPS: [u32; 16] = [1, 1, 2, 3, 4, 5, 6, 7, 8, 16, 18, 20, 22, 24, 28, 52];

/// The quantizer of other video as powers of two. The number is the one in the stream and
/// [`CLASS_OFFSETS`] together. There is one for each of four groups of coefficients.
pub(super) const STEPS: [[u8; 4]; 22] = [
    [3, 3, 4, 4],
    [3, 3, 4, 4],
    [2, 3, 3, 4],
    [2, 3, 3, 4],
    [2, 2, 3, 3],
    [2, 2, 3, 3],
    [1, 2, 2, 3],
    [1, 2, 2, 3],
    [1, 1, 2, 2],
    [1, 1, 2, 2],
    [0, 1, 1, 2],
    [0, 1, 1, 2],
    [0, 0, 1, 1],
    [0, 0, 1, 1],
    [0, 0, 0, 1],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
];

/// How many coefficients there are up to the end of each group.
pub(super) const GROUPS: [usize; 4] = [6, 21, 43, 64];

/// For each class of blocks, what is added to the number of the quantizer.
pub(super) const CLASS_OFFSETS: [usize; 4] = [6, 3, 0, 1];

/// The end of a block, as a number of zeros.
pub(super) const END: u16 = 127;

/// The shorter codes: their length without the sign, a number of zeros, and the value
/// after them. A value of 0 has no sign.
#[rustfmt::skip]
const CODES: [(u8, u16, u16); 89] = [
    (2, 0, 1), (3, 0, 2), (4, 127, 0), (4, 1, 1), (4, 0, 3), (4, 0, 4), (5, 2, 1), (5, 1, 2),
    (5, 0, 5), (5, 0, 6), (6, 3, 1), (6, 4, 1), (6, 0, 7), (6, 0, 8), (7, 5, 1), (7, 6, 1),
    (7, 2, 2), (7, 1, 3), (7, 1, 4), (7, 0, 9), (7, 0, 10), (7, 0, 11), (8, 7, 1), (8, 8, 1),
    (8, 9, 1), (8, 10, 1), (8, 3, 2), (8, 4, 2), (8, 2, 3), (8, 1, 5), (8, 1, 6), (8, 1, 7),
    (8, 0, 12), (8, 0, 13), (8, 0, 14), (8, 0, 15), (8, 0, 16), (8, 0, 17), (9, 11, 1),
    (9, 12, 1), (9, 13, 1), (9, 14, 1), (9, 5, 2), (9, 6, 2), (9, 3, 3), (9, 4, 3), (9, 2, 4),
    (9, 2, 5), (9, 1, 8), (9, 0, 18), (9, 0, 19), (9, 0, 20), (9, 0, 21), (9, 0, 22),
    (10, 5, 3), (10, 3, 4), (10, 3, 5), (10, 2, 6), (10, 1, 9), (10, 1, 10), (10, 1, 11),
    (11, 0, 0), (11, 1, 0), (11, 6, 3), (11, 4, 4), (11, 3, 6), (11, 1, 12), (11, 1, 13),
    (11, 1, 14), (12, 2, 0), (12, 3, 0), (12, 4, 0), (12, 5, 0), (12, 7, 2), (12, 8, 2),
    (12, 9, 2), (12, 10, 2), (12, 7, 3), (12, 8, 3), (12, 4, 5), (12, 3, 7), (12, 2, 7),
    (12, 2, 8), (12, 2, 9), (12, 2, 10), (12, 2, 11), (12, 1, 15), (12, 1, 16), (12, 1, 17),
];

/// The bits, the length and the meaning of all codes. The meaning is the number of zeros
/// times 512, twice the value, and 1 if it is negative.
pub(super) fn codes() -> Vec<(u32, u8, u16)> {
    let zeros = (0..64).map(|run| (13, run, 0));
    let values = (0..256).map(|value| (15, 0, value));
    let mut codes = Vec::new();
    // The next one, as a part of all codes with 16 bits.
    let mut next = 0u32;
    for (length, run, value) in CODES.into_iter().chain(zeros).chain(values) {
        let signs = if value > 0 { 2 } else { 1 };
        for sign in 0..signs {
            let length = length + signs as u8 - 1;
            codes.push((next >> (16 - length), length, run << 9 | value << 1 | sign));
            next += 1 << (16 - length);
        }
    }
    codes
}

pub(super) fn table() -> Vlc {
    Vlc::new(codes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_combination_of_bits_is_a_code() {
        let total: u32 = codes().iter().map(|code| 1 << (16 - code.1)).sum();
        assert_eq!(total, 1 << 16);
        assert!(codes().contains(&(0b0110, 4, END << 9)));
    }
}
