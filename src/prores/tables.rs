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
