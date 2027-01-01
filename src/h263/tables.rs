//! The constant tables of ITU-T H.263 that MPEG-4 does not have too. The codes are given
//! as their bits, their length and what they stand for.

use crate::mpeg4::tables::{ESCAPE, event};

/// Coefficients of intra macroblocks with advanced intra coding (Annex I), and of others
/// with the alternative codes (Annex S).
#[rustfmt::skip]
pub const COEFFICIENTS_INTRA: [(u32, u8, u16); 103] = [
    (0x2, 2, event(false, 0, 1)),
    (0x6, 3, event(false, 0, 2)),
    (0xe, 4, event(false, 0, 3)),
    (0xc, 5, event(false, 0, 4)),
    (0xd, 5, event(false, 0, 5)),
    (0x10, 6, event(false, 0, 6)),
    (0x11, 6, event(false, 0, 7)),
    (0x12, 6, event(false, 0, 8)),
    (0x16, 7, event(false, 0, 9)),
    (0x1b, 8, event(false, 0, 10)),
    (0x20, 9, event(false, 0, 11)),
    (0x21, 9, event(false, 0, 12)),
    (0x1a, 9, event(false, 0, 13)),
    (0x1b, 9, event(false, 0, 14)),
    (0x1c, 9, event(false, 0, 15)),
    (0x1d, 9, event(false, 0, 16)),
    (0x1e, 9, event(false, 0, 17)),
    (0x1f, 9, event(false, 0, 18)),
    (0x23, 11, event(false, 0, 19)),
    (0x22, 11, event(false, 0, 20)),
    (0x57, 12, event(false, 0, 21)),
    (0x56, 12, event(false, 0, 22)),
    (0x55, 12, event(false, 0, 23)),
    (0x54, 12, event(false, 0, 24)),
    (0x53, 12, event(false, 0, 25)),
    (0xf, 4, event(false, 1, 1)),
    (0x14, 6, event(false, 1, 2)),
    (0x14, 7, event(false, 1, 3)),
    (0x1e, 8, event(false, 1, 4)),
    (0xf, 10, event(false, 1, 5)),
    (0x21, 11, event(false, 1, 6)),
    (0x50, 12, event(false, 1, 7)),
    (0xb, 5, event(false, 2, 1)),
    (0x15, 7, event(false, 2, 2)),
    (0xe, 10, event(false, 2, 3)),
    (0x9, 10, event(false, 2, 4)),
    (0x15, 6, event(false, 3, 1)),
    (0x1d, 8, event(false, 3, 2)),
    (0xd, 10, event(false, 3, 3)),
    (0x51, 12, event(false, 3, 4)),
    (0x13, 6, event(false, 4, 1)),
    (0x23, 9, event(false, 4, 2)),
    (0x7, 11, event(false, 4, 3)),
    (0x17, 7, event(false, 5, 1)),
    (0x22, 9, event(false, 5, 2)),
    (0x52, 12, event(false, 5, 3)),
    (0x1c, 8, event(false, 6, 1)),
    (0xc, 10, event(false, 6, 2)),
    (0x1f, 8, event(false, 7, 1)),
    (0xb, 10, event(false, 7, 2)),
    (0x25, 9, event(false, 8, 1)),
    (0xa, 10, event(false, 8, 2)),
    (0x24, 9, event(false, 9, 1)),
    (0x6, 11, event(false, 9, 2)),
    (0x21, 10, event(false, 10, 1)),
    (0x20, 10, event(false, 11, 1)),
    (0x8, 10, event(false, 12, 1)),
    (0x20, 11, event(false, 13, 1)),
    (0x7, 4, event(true, 0, 1)),
    (0xc, 6, event(true, 0, 2)),
    (0x10, 7, event(true, 0, 3)),
    (0x13, 8, event(true, 0, 4)),
    (0x11, 9, event(true, 0, 5)),
    (0x12, 9, event(true, 0, 6)),
    (0x4, 10, event(true, 0, 7)),
    (0x27, 11, event(true, 0, 8)),
    (0x26, 11, event(true, 0, 9)),
    (0x5f, 12, event(true, 0, 10)),
    (0xf, 6, event(true, 1, 1)),
    (0x13, 9, event(true, 1, 2)),
    (0x5, 10, event(true, 1, 3)),
    (0x25, 11, event(true, 1, 4)),
    (0xe, 6, event(true, 2, 1)),
    (0x14, 9, event(true, 2, 2)),
    (0x24, 11, event(true, 2, 3)),
    (0xd, 6, event(true, 3, 1)),
    (0x6, 10, event(true, 3, 2)),
    (0x5e, 12, event(true, 3, 3)),
    (0x11, 7, event(true, 4, 1)),
    (0x7, 10, event(true, 4, 2)),
    (0x13, 7, event(true, 5, 1)),
    (0x5d, 12, event(true, 5, 2)),
    (0x12, 7, event(true, 6, 1)),
    (0x5c, 12, event(true, 6, 2)),
    (0x14, 8, event(true, 7, 1)),
    (0x5b, 12, event(true, 7, 2)),
    (0x15, 8, event(true, 8, 1)),
    (0x1a, 8, event(true, 9, 1)),
    (0x19, 8, event(true, 10, 1)),
    (0x18, 8, event(true, 11, 1)),
    (0x17, 8, event(true, 12, 1)),
    (0x16, 8, event(true, 13, 1)),
    (0x19, 9, event(true, 14, 1)),
    (0x15, 9, event(true, 15, 1)),
    (0x16, 9, event(true, 16, 1)),
    (0x18, 9, event(true, 17, 1)),
    (0x17, 9, event(true, 18, 1)),
    (0x4, 11, event(true, 19, 1)),
    (0x5, 11, event(true, 20, 1)),
    (0x58, 12, event(true, 21, 1)),
    (0x59, 12, event(true, 22, 1)),
    (0x5a, 12, event(true, 23, 1)),
    (0x3, 7, ESCAPE),
];

/// The bits that the types of macroblocks in B pictures stand for.
pub const FORWARDS: u16 = 1;
pub const BACKWARDS: u16 = 2;
pub const BOTH: u16 = FORWARDS | BACKWARDS;
pub const DIRECT: u16 = 4;
pub const INTRA: u16 = 8;
/// There are blocks with coefficients.
pub const BLOCKS: u16 = 16;
/// The quantiser changes.
pub const QUANT: u16 = 32;
pub const STUFFING: u16 = 0;

/// The types of macroblocks in B pictures.
pub const TYPES_B: [(u32, u8, u16); 15] = [
    (0x1, 1, DIRECT),
    (0x3, 3, DIRECT | BLOCKS),
    (0x1, 5, DIRECT | BLOCKS | QUANT),
    (0x4, 4, FORWARDS),
    (0x5, 4, FORWARDS | BLOCKS),
    (0x6, 6, FORWARDS | BLOCKS | QUANT),
    (0x2, 4, BACKWARDS),
    (0x3, 4, BACKWARDS | BLOCKS),
    (0x7, 6, BACKWARDS | BLOCKS | QUANT),
    (0x4, 6, BOTH),
    (0x5, 6, BOTH | BLOCKS),
    (0x1, 6, BOTH | BLOCKS | QUANT),
    (0x1, 10, STUFFING),
    (0x1, 7, INTRA | BLOCKS),
    (0x1, 8, INTRA | BLOCKS | QUANT),
];

/// Which chroma blocks have coefficients in B pictures.
pub const PATTERNS_CHROMA_B: [(u32, u8, u16); 4] =
    [(0x0, 1, 0), (0x2, 2, 1), (0x7, 3, 2), (0x6, 3, 3)];

/// The new quantiser for the old one if a single bit tells it (Annex T).
#[rustfmt::skip]
pub const QUANT_STEPS: [[u8; 32]; 2] = [
    [
        0, 3, 1, 2, 3, 4, 5, 6, 7, 8, 9, 9, 10, 11, 12, 13,
        14, 15, 16, 17, 18, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    ],
    [
        0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17,
        18, 19, 20, 21, 22, 24, 25, 26, 27, 28, 29, 30, 31, 31, 31, 26,
    ],
];

/// The quantiser of chroma for that of luma (Annex T).
#[rustfmt::skip]
pub const QUANTS_CHROMA: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 6, 7, 8, 9, 9, 10, 10, 11, 11,
    12, 12, 12, 13, 13, 13, 14, 14, 14, 14, 14, 15, 15, 15, 15, 15,
];

/// How much the filter for edges can change samples, for each quantiser (Annex J).
#[rustfmt::skip]
pub const FILTER_STRENGTHS: [u8; 32] = [
    0, 1, 1, 2, 2, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 7,
    7, 8, 8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 11, 12, 12, 12,
];

/// The codes for how much the first coefficient of blocks changes in RealVideo 1, modulo 256.
pub fn mean_codes(is_chroma: bool) -> Vec<(u32, u8, u16)> {
    // How many codes there are with 2 bits, 3 bits and so on.
    let counts: [usize; 15] = match is_chroma {
        false => [1, 0, 2, 4, 8, 16, 32, 0, 64, 0, 128, 0, 256, 0, 512],
        true => [1, 2, 4, 0, 8, 0, 16, 0, 32, 0, 64, 0, 128, 0, 256],
    };
    // The values count down from each of the first ones.
    const VALUES: [(u8, usize); 19] = [
        (0, 1),
        (1, 1),
        (255, 1),
        (3, 2),
        (254, 2),
        (7, 4),
        (252, 4),
        (15, 8),
        (248, 8),
        (31, 16),
        (240, 16),
        (63, 32),
        (224, 32),
        (127, 64),
        (192, 64),
        (255, 128),
        (128, 128),
        (127, 256),
        (128, 256),
    ];
    let values = VALUES.iter().flat_map(|&(first, count)| {
        let values = std::iter::successors(Some(first), |value| Some(value.wrapping_sub(1)));
        values.take(count)
    });
    let lengths = (2..).zip(counts);
    let lengths = lengths.flat_map(|(length, count)| std::iter::repeat_n(length, count));
    let mut next = 0u32;
    let mut codes: Vec<_> = lengths
        .zip(values)
        .map(|(length, value)| {
            let code = next >> (32 - u32::from(length));
            next += 1 << (32 - u32::from(length));
            (code, length, value.into())
        })
        .collect();
    // Encoders also have 18 bits for the same as 255. Only the first ones count.
    let (start, free) = if is_chroma { (0x1fe, 9) } else { (0x7f, 11) };
    codes.extend((0..1 << free).map(|rest| (start << free | rest, 18, 255)));
    codes
}
