//! Reads the coefficients of AVS2. They come in groups of 4x4, from the last one to the first.

use super::arithmetic::{Arithmetic, Context, Contexts};
use super::transform::Block;
use crate::error::{Error, Result};

/// The order of the coefficients in a group, and of the groups in most blocks: column and row.
const ZIGZAG_4X4: [(u8, u8); 16] = zigzag::<4, 16>();
const ZIGZAG_2X2: [(u8, u8); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
const ZIGZAG_8X8: [(u8, u8); 64] = zigzag::<8, 64>();

/// The same for blocks that are four times as wide as high, or the other way around.
const ROW: [(u8, u8); 4] = [(0, 0), (1, 0), (2, 0), (3, 0)];
const COLUMN: [(u8, u8); 4] = [(0, 0), (0, 1), (0, 2), (0, 3)];
const TWO_ROWS: [(u8, u8); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (4, 0),
    (5, 0),
    (4, 1),
    (5, 1),
    (6, 0),
    (7, 0),
    (6, 1),
    (7, 1),
];
const TWO_COLUMNS: [(u8, u8); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (0, 2),
    (1, 1),
    (1, 2),
    (0, 3),
    (0, 4),
    (1, 3),
    (1, 4),
    (0, 5),
    (0, 6),
    (1, 5),
    (1, 6),
    (0, 7),
    (1, 7),
];

const fn zigzag<const SIZE: usize, const COUNT: usize>() -> [(u8, u8); COUNT] {
    let mut places = [(0, 0); COUNT];
    let mut number = 0;
    let mut diagonal = 0;
    while diagonal < 2 * SIZE - 1 {
        let mut step = 0;
        while step <= diagonal {
            // Odd diagonals go down, and even ones go up.
            let (x, y) = match diagonal % 2 {
                0 => (step, diagonal - step),
                _ => (diagonal - step, step),
            };
            if x < SIZE && y < SIZE {
                places[number] = (x as u8, y as u8);
                number += 1;
            }
            step += 1;
        }
        diagonal += 1;
    }
    places
}

/// What decides in which order coefficients come, and which contexts they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The block is predicted from the samples above it.
    Down,
    /// It is predicted from the left. Columns and rows are swapped then.
    Across,
    Other,
}

/// The arrangement of a block.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub is_luma: bool,
    pub direction: Direction,
}

/// How to get from a level to a coefficient.
#[derive(Debug, Clone, Copy)]
pub struct Quantizer {
    pub scale: i32,
    pub shift: u32,
}

impl Quantizer {
    /// `size` is the logarithm of the size of the block.
    pub fn new(quantizer: u8, size: u32, bits: u32) -> Quantizer {
        let quantizer = usize::from(quantizer);
        Quantizer {
            scale: SCALES[quantizer].into(),
            shift: u32::from(SHIFTS[quantizer]) + bits + 1 + size - 16,
        }
    }

    fn apply(self, level: i32) -> i32 {
        ((level * self.scale + (1 << (self.shift - 1))) >> self.shift).clamp(-32768, 32767)
    }
}

const SCALES: [u16; 80] = [
    32768, 36061, 38968, 42495, 46341, 50535, 55437, 60424, 32932, 35734, 38968, 42495, 46177,
    50535, 55109, 59933, 65535, 35734, 38968, 42577, 46341, 50617, 55027, 60097, 32809, 35734,
    38968, 42454, 46382, 50576, 55109, 60056, 65535, 35734, 38968, 42495, 46320, 50515, 55109,
    60076, 65535, 35744, 38968, 42495, 46341, 50535, 55099, 60087, 65535, 35734, 38973, 42500,
    46341, 50535, 55109, 60097, 32771, 35734, 38965, 42497, 46341, 50535, 55109, 60099, 32768,
    36061, 38968, 42495, 46341, 50535, 55437, 60424, 32932, 35734, 38968, 42495, 46177, 50535,
    55109, 59933,
];

const SHIFTS: [u8; 80] = [
    15, 15, 15, 15, 15, 15, 15, 15, 14, 14, 14, 14, 14, 14, 14, 14, 14, 13, 13, 13, 13, 13, 13, 13,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11, 11, 11, 10, 10, 10, 10, 10, 10, 10,
    10, 9, 9, 9, 9, 9, 9, 9, 8, 8, 8, 8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 7, 7, 6, 6, 6, 6, 6, 6, 6,
    6,
];

/// Reads a block into `block`, without gaps between the rows. Returns how many columns and
/// rows can have coefficients.
pub fn read(
    coder: &mut Arithmetic,
    contexts: &mut Contexts,
    layout: Layout,
    quantizer: Quantizer,
    block: &mut Block,
) -> Result<(usize, usize)> {
    let Layout {
        width,
        height,
        is_luma,
        direction,
    } = layout;
    block[..width * height].fill(0);
    let kind = usize::from(!is_luma);
    let groups: &[(u8, u8)] = match (width, height) {
        (4, 4) => &ZIGZAG_2X2[..1],
        (8, 8) => &ZIGZAG_2X2,
        (16, 16) => &ZIGZAG_4X4,
        (32, 32) => &ZIGZAG_8X8,
        (16, 4) => &ROW,
        (4, 16) => &COLUMN,
        (32, 8) => &TWO_ROWS,
        _ => &TWO_COLUMNS,
    };
    let is_alone = groups.len() == 1;
    let last = match is_alone {
        true => 0,
        false => read_last(coder, &mut contexts.last_group[kind], groups, layout),
    };
    // The larger the levels were, the larger the next ones are expected to be.
    let mut rank = 0;
    let mut used = (0, 0);
    for (index, &group) in groups[..=last].iter().enumerate().rev() {
        if rank > 0 {
            let context = usize::from(is_luma && index > 0);
            if !coder.bit(&mut contexts.has_group[kind][context]) {
                continue;
            }
        }
        let places = &mut contexts.last_place[kind];
        let mut place = read_place(coder, places, rank == 0, group, layout, is_alone);
        let mut pairs = [(0i32, 0u8); 16];
        let mut count = 0usize;
        loop {
            let level = if coder.rare_bit() {
                33 + coder.number()? as i32
            } else {
                let half = count.div_ceil(2).min(2);
                let base = 10 * usize::from(index == 0 && place < 3);
                let context = base + rank.min(half + 2) + 5 * half / 2;
                let contexts = &mut contexts.levels[kind][context..=context];
                1 + coder.count(contexts, 31) as i32
            };
            if level > 32767 {
                return Err(Error::Invalid("a coefficient"));
            }
            let before = sum_before(&pairs[..count]);
            let row = ((before + level) >> 1).min(2) as usize;
            let contexts = &mut contexts.runs[kind][row];
            let run = read_run(coder, contexts, place, is_alone, index == 0, layout);
            pairs[count] = (level, run as u8);
            count += 1;
            if level > [0, 1, 2, 4, 3000][rank] {
                rank = [0, 1, 2, 3, 3, 4][level.min(5) as usize];
            }
            if run == place {
                break;
            }
            place -= run + 1;
        }
        coder.check()?;
        for pair in &mut pairs[..count] {
            if coder.even_bit() {
                pair.0 = -pair.0;
            }
        }
        let swap = |(x, y): (u8, u8)| match direction {
            Direction::Across if width == height => (usize::from(y), usize::from(x)),
            _ => (usize::from(x), usize::from(y)),
        };
        let (left, top) = swap(group);
        let (left, top) = (4 * left, 4 * top);
        used = (used.0.max(left + 4), used.1.max(top + 4));
        let mut next = 0;
        for &(level, run) in pairs[..count].iter().rev() {
            next += usize::from(run);
            let (x, y) = swap(ZIGZAG_4X4[next]);
            block[(top + y) * width + left + x] = quantizer.apply(level);
            next += 1;
        }
    }
    Ok(used)
}

/// Adds up the levels of the last coefficients before this one, as far as they are near.
fn sum_before(pairs: &[(i32, u8)]) -> i32 {
    let (mut sum, mut distance) = (0, 0);
    for &(level, run) in pairs.iter().rev() {
        distance += run;
        if distance >= 6 {
            break;
        }
        sum += level.abs();
        distance += 1;
    }
    sum
}

/// Finds out which group is the last one.
fn read_last(
    coder: &mut Arithmetic,
    contexts: &mut [Context; 6],
    groups: &[(u8, u8)],
    layout: Layout,
) -> usize {
    if groups.len() == 4 {
        return coder.count(&mut contexts[..3], 3) as usize;
    }
    if !coder.bit(&mut contexts[3]) {
        return 0;
    }
    let is_swapped = layout.is_luma && layout.direction == Direction::Other;
    let (mut columns, mut rows) = (layout.width as u32 / 4 - 1, layout.height as u32 / 4 - 1);
    if is_swapped {
        std::mem::swap(&mut columns, &mut rows);
    }
    let x = coder.count(&mut contexts[4..5], columns);
    let y = match (x, rows) {
        (0, 1) => 1,
        (0, _) => 1 + coder.count(&mut contexts[5..], rows - 1),
        _ => coder.count(&mut contexts[5..], rows),
    };
    let last = match is_swapped {
        true => (y as u8, x as u8),
        false => (x as u8, y as u8),
    };
    groups.iter().position(|&group| group == last).unwrap_or(0)
}

/// Finds out which coefficient of a group is the last one.
fn read_place(
    coder: &mut Arithmetic,
    contexts: &mut [Context; 48],
    is_first: bool,
    (group_x, group_y): (u8, u8),
    layout: Layout,
    is_alone: bool,
) -> usize {
    let first = usize::from(is_first);
    // For chroma the order is always the same.
    let is_other = !layout.is_luma || layout.direction == Direction::Other;
    let start = match layout.is_luma {
        false if is_alone => 0,
        false => 4 + 4 * first,
        true if is_alone => 40 + 4 * usize::from(is_other),
        true if group_x > 0 && group_y > 0 => 32 + 4 * first,
        true => {
            let is_corner = usize::from(group_x == 0 && group_y == 0);
            4 * (4 * first + 2 * is_corner + usize::from(is_other))
        }
    };
    let mut x = coder.count(&mut contexts[start..start + 2], 3) as u8;
    let mut y = coder.count(&mut contexts[start + 2..start + 4], 3) as u8;
    if group_x == 0 && group_y > 0 && is_other {
        std::mem::swap(&mut x, &mut y);
    }
    if !is_first {
        x = 3 - x;
        if is_other {
            y = 3 - y;
        }
    }
    let place = ZIGZAG_4X4.iter().position(|&place| place == (x, y));
    place.unwrap_or(0)
}

/// How many coefficients are 0 before the next one that is not.
#[inline(always)]
fn read_run(
    coder: &mut Arithmetic,
    contexts: &mut [Context; 11],
    place: usize,
    is_alone: bool,
    is_first: bool,
    layout: Layout,
) -> usize {
    let is_other = layout.direction == Direction::Other;
    let mut run = 0;
    while run < place {
        let left = place - run;
        let group = match layout.is_luma {
            false => usize::from(left >= 6),
            true if is_other => usize::from(left >= 4) + usize::from(left >= 11),
            true => usize::from(ZIGZAG_4X4[left - 1].1).div_ceil(2),
        };
        let kinds = if layout.is_luma { 4 } else { 3 };
        let context = match (is_first, left) {
            (true, 1) => 0,
            (true, _) => 1 + group,
            (false, _) => kinds + group,
        };
        let context = context + if is_alone { 0 } else { kinds };
        if coder.bit(&mut contexts[context]) {
            break;
        }
        run += 1;
    }
    run
}
