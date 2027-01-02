//! The constant tables of SMPTE RDD 36.

/// How numbers are written: a Rice code with `rice` bits after the first 1, as
/// long as there are up to `last_rice` zeros before it. Otherwise it is an
/// exponential Golomb code of the order `golomb`.
#[derive(Debug, Clone, Copy)]
pub struct Code {
    pub last_rice: u32,
    pub rice: u32,
    pub golomb: u32,
}

const fn code(last_rice: u32, rice: u32, golomb: u32) -> Code {
    Code {
        last_rice,
        rice,
        golomb,
    }
}

/// For the first coefficient of the first block.
pub const FIRST_DC: Code = code(0, 5, 6);

/// For the others, by the number before.
pub const DC: [Code; 7] = [
    code(0, 0, 1),
    code(0, 1, 2),
    code(0, 1, 2),
    code(1, 2, 3),
    code(1, 2, 3),
    code(0, 3, 4),
    code(0, 3, 4),
];

/// For the number of zeros before a coefficient, by the last such number.
pub const RUNS: [Code; 16] = [
    code(2, 0, 1),
    code(2, 0, 1),
    code(1, 0, 1),
    code(1, 0, 1),
    code(0, 0, 1),
    code(1, 1, 2),
    code(1, 1, 2),
    code(1, 1, 2),
    code(1, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 2, 3),
];

/// For the size of a coefficient, by the last one.
pub const LEVELS: [Code; 10] = [
    code(0, 0, 1),
    code(2, 0, 2),
    code(1, 0, 1),
    code(2, 0, 1),
    code(0, 0, 1),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 1, 2),
    code(0, 2, 3),
];

/// The place of each coefficient in a block.
#[rustfmt::skip]
pub const SCAN: [u8; 64] = [
    0, 1, 8, 9, 2, 3, 10, 11,
    16, 17, 24, 25, 18, 19, 26, 27,
    4, 5, 12, 20, 13, 6, 7, 14,
    21, 28, 29, 22, 15, 23, 30, 31,
    32, 33, 40, 48, 41, 34, 35, 42,
    49, 56, 57, 50, 43, 36, 37, 44,
    51, 58, 59, 52, 45, 38, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// The same for interlaced frames.
#[rustfmt::skip]
pub const SCAN_INTERLACED: [u8; 64] = [
    0, 8, 1, 9, 16, 24, 17, 25,
    2, 10, 3, 11, 18, 26, 19, 27,
    32, 40, 33, 34, 41, 48, 56, 49,
    42, 35, 43, 50, 57, 58, 51, 59,
    4, 12, 5, 6, 13, 20, 28, 21,
    14, 7, 15, 22, 29, 36, 44, 37,
    30, 23, 31, 38, 45, 52, 60, 53,
    46, 39, 47, 54, 61, 62, 55, 63,
];

/// Codes of ProRes RAW, which are chosen by the number before. They have the values of FFmpeg.
pub mod raw {
    use super::{Code, code};

    /// For the first coefficient of the first block, and that of the second one.
    pub const FIRST_DC: Code = code(2, 12, 11);
    pub const SECOND_DC: Code = code(0, 4, 6);
    /// For the first size of another coefficient, and for the first count of them.
    pub const FIRST_LEVEL: Code = code(0, 1, 3);
    pub const FIRST_TIMES: Code = code(0, 2, 4);

    pub fn dc(last: u32) -> Code {
        match last {
            0 => code(0, 0, 1),
            1 | 2 => code(0, 1, 2),
            3 | 4 => code(0, 2, 3),
            5..=10 => code(0, 3, 3),
            11..=22 => code(0, 4, 4),
            _ => code(0, 6, 7),
        }
    }

    pub fn levels(last: u32) -> Code {
        match last {
            0 => code(0, 0, 0),
            1 => code(2, 1, 1),
            2 | 3 => code(1, 1, 1),
            4..=6 => code(2, 2, 2),
            7..=9 => code(1, 2, 2),
            10..=17 => code(2, 3, 3),
            18 | 19 => code(1, 3, 3),
            20..=41 => code(2, 4, 4),
            42..=93 => code(3, 5, 5),
            _ => code(1, 6, 6),
        }
    }

    /// For the number of zeros.
    pub fn runs(last: u32) -> Code {
        match last {
            0 => code(2, 0, 0),
            1 => code(1, 0, 0),
            2 | 3 => code(0, 0, 0),
            4 | 5 => code(2, 1, 1),
            6 | 7 => code(1, 1, 1),
            8 | 9 => code(0, 1, 1),
            10 | 11 => code(0, 1, 2),
            12 => code(2, 2, 2),
            13..=24 => code(0, 2, 2),
            25 | 26 => code(0, 2, 3),
            _ => code(0, 4, 4),
        }
    }

    /// For how many coefficients come one after another, by the last size.
    pub fn times(last: u32) -> Code {
        match last {
            0 => code(1, 0, 0),
            1 => code(1, 1, 1),
            2 | 3 => code(2, 2, 2),
            4 | 5 => code(1, 2, 2),
            6 | 7 => code(4, 3, 3),
            8..=13 => code(2, 3, 3),
            _ => code(0, 3, 3),
        }
    }
}
