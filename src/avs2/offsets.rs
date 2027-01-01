//! Reads the sample adaptive offsets, in the way that AVS2 and AVS3 have in common.

use super::arithmetic::{Coder, Context, START};

/// How the sample adaptive offset changes samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offset {
    Off,
    /// By their values. There are two pairs of bands.
    Band {
        starts: [u8; 2],
        offsets: [i8; 4],
    },
    /// By comparing them with two neighbours, which are in opposite directions.
    Edge {
        direction: u8,
        offsets: [i8; 4],
    },
}

/// What is known about the bits of the offsets.
#[derive(Debug, Clone)]
pub struct OffsetContexts {
    merge: [Context; 3],
    mode: Context,
    offset: Context,
}

impl OffsetContexts {
    pub fn new() -> OffsetContexts {
        OffsetContexts {
            merge: [START; 3],
            mode: START,
            offset: START,
        }
    }
}

/// Reads the offsets of one of the largest blocks. They can be the same as those of the one to
/// the left or above, if these are in the same slice.
pub fn read(
    coder: &mut impl Coder,
    contexts: &mut OffsetContexts,
    has_offsets: [bool; 3],
    left: Option<[Offset; 3]>,
    top: Option<[Offset; 3]>,
) -> [Offset; 3] {
    let merge = &mut contexts.merge;
    let source = match (left, top) {
        (Some(_), Some(_)) => {
            if coder.bit(&mut merge[1]) {
                left
            } else if coder.bit(&mut merge[2]) {
                top
            } else {
                None
            }
        }
        (None, None) => None,
        (one, other) => one.or(other).filter(|_| coder.bit(&mut merge[0])),
    };
    if let Some(source) = source {
        return source;
    }
    has_offsets.map(|has| {
        if !has || coder.bit(&mut contexts.mode) {
            return Offset::Off;
        }
        match coder.even_bit() {
            true => read_bands(coder, &mut contexts.offset),
            false => read_edges(coder),
        }
    })
}

fn read_bands(coder: &mut impl Coder, context: &mut Context) -> Offset {
    let mut offsets = [0; 4];
    for offset in &mut offsets {
        if coder.bit(context) {
            continue;
        }
        let count = 1 + count_even(coder, 6);
        *offset = if coder.even_bit() { -count } else { count };
    }
    let first = (0..5).fold(0, |sum, bit| sum | u8::from(coder.even_bit()) << bit);
    let (mut order, mut distance) = (1, 2);
    while !coder.even_bit() {
        distance += 1 << order;
        order += 1;
        if order == 4 {
            order = 0;
            break;
        }
    }
    for bit in (0..order).rev() {
        distance += u8::from(coder.even_bit()) << bit;
    }
    Offset::Band {
        starts: [first, (first + distance) % 32],
        offsets,
    }
}

fn read_edges(coder: &mut impl Coder) -> Offset {
    const LARGE: [i8; 8] = [1, 0, 2, -1, 3, 4, 5, 6];
    let offsets = [
        LARGE[count_even(coder, 7) as usize],
        count_even(coder, 1),
        -count_even(coder, 1),
        -LARGE[count_even(coder, 7) as usize],
    ];
    let low = u8::from(coder.even_bit());
    Offset::Edge {
        direction: low | u8::from(coder.even_bit()) << 1,
        offsets,
    }
}

/// Counts bits that are false.
fn count_even(coder: &mut impl Coder, most: i8) -> i8 {
    let mut count = 0;
    while count < most && !coder.even_bit() {
        count += 1;
    }
    count
}
