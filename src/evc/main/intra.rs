//! Prediction of blocks from the samples around them, with 33 ways, as the Main profile has it.

/// The ways to predict without a direction.
pub const MEAN: u8 = 0;
pub const PLANE: u8 = 1;
pub const BOTH: u8 = 2;
/// Some of the directions. The others are between them.
pub const DOWN: u8 = 12;
pub const ACROSS: u8 = 24;
const FROM_TOP_RIGHT: u8 = 6;
const DIAGONAL: u8 = 18;
const FROM_BOTTOM_LEFT: u8 = 30;
/// How many ways there are.
pub const MODES: usize = 33;

/// The samples around a block. All start with the one in the corner.
pub struct Edges {
    pub top: [u16; 1 + 256],
    pub left: [u16; 1 + 256],
    pub right: [u16; 1 + 256],
}

impl Edges {
    pub const EMPTY: Edges = Edges {
        top: [0; 257],
        left: [0; 257],
        right: [0; 257],
    };
}

/// The ways from the most likely one to the least likely one, without those found before.
const ORDER: [u8; MODES] = [
    0, 2, 12, 1, 24, 11, 13, 10, 14, 9, 15, 23, 25, 22, 26, 21, 27, 18, 6, 3, 4, 5, 30, 31, 32, 17,
    16, 20, 19, 7, 8, 29, 28,
];

/// Two other directions beside one.
fn beside(mode: u8) -> [u8; 2] {
    let less = if mode < 5 { mode + 1 } else { mode - 2 };
    let more = if mode > 30 { mode - 1 } else { mode + 2 };
    [less, more]
}

/// Puts all ways into an order by those of the blocks to the left, above and to the right. The
/// first two are the most likely ones, and eight more come next.
pub fn order(left: Option<u8>, top: Option<u8>, right: Option<u8>) -> [u8; MODES] {
    let [mut first, mut second] = [left, top].map(|mode| mode.unwrap_or(MEAN));
    let mut third = None;
    if let Some(right) = right {
        match (left, top) {
            (Some(left), Some(top)) if left == top => second = right,
            (Some(left), Some(top)) => {
                third = Some(right).filter(|right| ![left, top].contains(right));
            }
            (None, _) => first = right,
            _ => second = right,
        }
    }
    let (mut a, mut b) = (first.min(second), first.max(second));
    if a == b {
        a = MEAN;
        b = if b == MEAN { BOTH } else { b };
    }
    let mut modes = [a, b].to_vec();
    let mut add = |more: &[u8], most: usize| {
        for mode in more {
            if modes.len() < most && !modes.contains(mode) {
                modes.push(*mode);
            }
        }
    };
    let middle = |a: u8, b: u8| (a + b).div_ceil(2);
    let is_flat = |mode: u8| mode < 3;
    let common = [
        DOWN,
        ACROSS,
        DIAGONAL,
        PLANE,
        FROM_TOP_RIGHT,
        FROM_BOTTOM_LEFT,
        DOWN + 4,
        ACROSS - 4,
    ];
    let direction = third.filter(|mode| !is_flat(*mode));
    if is_flat(b) {
        add(&[3 - a - b], 10);
        if let Some(right) = direction {
            add(&[right], 10);
            add(&beside(right), 10);
        }
        add(&common, 10);
        add(&[DOWN - 4, ACROSS + 4], 10);
    } else if is_flat(a) {
        add(
            match a {
                PLANE => &[BOTH, MEAN],
                BOTH => &[MEAN, PLANE],
                _ => &[BOTH, PLANE],
            },
            10,
        );
        if let Some(right) = direction {
            let between = middle(right, b);
            add(&[right], 10);
            add(&beside(right), 10);
            add(&beside(b), 10);
            add(&[between, middle(between, right), middle(between, b)], 10);
            add(&common, 10);
        } else {
            add(
                &match b {
                    31.. => [63 - b, 30, 29, 28, ACROSS, DIAGONAL],
                    ..5 => [7 - b, 5, 6, 7, DOWN, DIAGONAL],
                    13..24 => [b + 2, b - 2, b + 1, b - 1, b - 5, b + 5],
                    24.. => [b + 2, b - 2, b + 1, b - 1, b - 5, b - 10],
                    _ => [b + 2, b - 2, b + 1, b - 1, b + 5, b + 10],
                },
                10,
            );
        }
    } else {
        match third {
            Some(BOTH) => add(&[BOTH, MEAN], 10),
            Some(flat) if is_flat(flat) => add(&[flat, BOTH], 10),
            _ => add(&[BOTH, MEAN], 10),
        }
        add(direction.as_slice(), 10);
        add(&beside(a), 10);
        add(&beside(b), 10);
        if let Some(right) = direction {
            add(&beside(right), 10);
            let (low, high) = (a.min(right), b.max(right));
            let inner = a + b + right - low - high;
            add(&[middle(low, inner), middle(inner, high)], 10);
        } else {
            let between = middle(a, b);
            add(&[between, middle(between, a), middle(between, b)], 10);
        }
        add(&common, 10);
    }
    add(&ORDER, MODES);
    let mut order = [0; MODES];
    order.copy_from_slice(&modes);
    order
}

/// 2048 divided by 1, 1.5, 2.5, 4.5 and so on, rounded down.
const PARTS: [u64; 8] = [2048, 1365, 819, 455, 241, 124, 63, 32];

/// Which blocks beside the current one can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sides {
    pub left: bool,
    pub right: bool,
}

/// Predicts all samples of a block, without gaps between the rows.
pub fn predict(
    mode: u8,
    edges: &Edges,
    sides: Sides,
    (width, height): (usize, usize),
    bits: u32,
    target: &mut [u16],
) {
    let most = (1 << bits) - 1;
    let (top, left, right) = (&edges.top[1..], &edges.left[1..], &edges.right[1..]);
    let rows = target.chunks_exact_mut(width).take(height);
    let is_right = sides.right && !sides.left;
    match mode {
        MEAN => {
            let sum = |samples: &[u16]| samples.iter().map(|&sample| u64::from(sample)).sum();
            let (left, right): (u64, u64) = (sum(&left[..height]), sum(&right[..height]));
            let top: u64 = sum(&top[..width]);
            let (sum, sides) = match (sides.left, sides.right) {
                (true, true) => (top + left + right, 2 * height),
                (false, true) => (top + right, height),
                _ => (top + left, height),
            };
            let sum = sum + ((width + sides) / 2) as u64;
            let small = width.min(sides).ilog2();
            let ratio = width.ilog2().abs_diff(sides.ilog2());
            let mean = (sum * PARTS[ratio as usize]) >> (small + 12);
            rows.for_each(|row| row.fill(mean as u16));
        }
        DOWN => rows.for_each(|row| row.copy_from_slice(&top[..width])),
        ACROSS => {
            for (y, row) in rows.enumerate() {
                match (sides.left, sides.right) {
                    (true, true) => between(row, left[y], right[y]),
                    (false, true) => row.fill(right[y]),
                    _ => row.fill(left[y]),
                }
            }
        }
        PLANE => {
            let (top, side) = (
                &edges.top,
                if sides.right {
                    &edges.right
                } else {
                    &edges.left
                },
            );
            // How much larger the second half of a line is than its first half.
            let slope = |line: &[u16; 257], size: usize, start: usize| {
                let half = size / 2;
                let parts = (1..=half).map(|i| {
                    let [more, less] = [start + half + i, start + half - i];
                    i as i64 * (i64::from(line[more]) - i64::from(line[less]))
                });
                let (factor, shift) = [(13, 7), (17, 10), (5, 11), (11, 15), (23, 19), (47, 23)]
                    [size.ilog2().saturating_sub(2) as usize];
                (parts.sum::<i64>(), factor, shift)
            };
            let scale = |(sum, factor, shift): (i64, i64, i32)| {
                ((sum * 32 * factor) + (1 << (shift - 1))) >> shift
            };
            let across = match sides.right {
                // From right to left.
                true => {
                    let (sum, factor, shift) = slope(top, width, 1);
                    scale((-sum, factor, shift))
                }
                false => scale(slope(top, width, 0)),
            };
            let down = scale(slope(side, height, 0));
            let corner = if sides.right { top[1] } else { top[width] };
            let middle = (i64::from(side[height]) + i64::from(corner)) * 16;
            let (half_width, half_height) = (width as i64 / 2, height as i64 / 2);
            let start = middle - (half_height - 1) * down - (half_width - 1) * across + 16;
            for (y, row) in rows.enumerate() {
                for (x, sample) in row.iter_mut().enumerate() {
                    let x = if sides.right { width - 1 - x } else { x };
                    let value = start + down * y as i64 + across * x as i64;
                    *sample = (value >> 5).clamp(0, most) as u16;
                }
            }
        }
        BOTH if sides.left && sides.right => {
            let mut last = [0; 128];
            between(&mut last[..width], left[height - 1], right[height - 1]);
            let shift = height.ilog2();
            for (y, row) in rows.enumerate() {
                between(row, left[y], right[y]);
                for ((sample, top), bottom) in row.iter_mut().zip(top).zip(&last) {
                    let sum = u32::from(*top) * (height - 1 - y) as u32
                        + u32::from(*bottom) * (y + 1) as u32
                        + height as u32 / 2;
                    *sample = ((u32::from(*sample) + (sum >> shift) + 1) >> 1) as u16;
                }
            }
        }
        BOTH => {
            let (side, far) = match is_right {
                true => (right, edges.top[0]),
                false => (left, top[width]),
            };
            let (far, low) = (i64::from(far), i64::from(side[height]));
            let (log_width, log_height) = (width.ilog2(), height.ilog2());
            let corner = if width == height {
                (far + low + 1) >> 1
            } else {
                let ratio = log_width.abs_diff(log_height).min(5) as usize;
                let part = [0, 341, 205, 114, 60, 31][ratio];
                let small = log_width.min(log_height);
                let sum = (far << log_width) + (low << log_height);
                (sum * part + (1 << (small + 9))) >> (small + 10)
            };
            let turn = 2 * corner - far - low;
            let shift = log_width + log_height + 1;
            for (y, row) in rows.enumerate() {
                let start = i64::from(side[y]);
                for (x, sample) in row.iter_mut().enumerate() {
                    let step = if is_right { width - 1 - x } else { x } as i64;
                    let top = i64::from(top[x]);
                    let across = (start << log_width) + (step + 1) * (far - start);
                    let down = (top << log_height) + (y as i64 + 1) * (low - top);
                    let sum = (across << log_height)
                        + (down << log_width)
                        + step * y as i64 * turn
                        + (1 << (log_width + log_height));
                    *sample = (sum >> shift).clamp(0, most) as u16;
                }
            }
        }
        _ => {
            let (by_row, by_column) = STEPS[usize::from(mode)];
            let last = (width + height - 1) as isize;
            for (y, row) in rows.enumerate() {
                // How far to go in 32nds of a sample until the row above is reached.
                let up = ((y as i32 + 1) * by_row) >> 5;
                for (x, sample) in row.iter_mut().enumerate() {
                    let to_right = ((width - x) as i32 * by_column) >> 5;
                    let to_left = ((x as i32 + 1) * by_column) >> 5;
                    let (line, place, step, rest) = if mode < DOWN {
                        match sides.right && x as i32 >= width as i32 - (up >> 5) {
                            true => (&edges.right, y as i32 - (to_right >> 5), -1, to_right),
                            false => (&edges.top, x as i32 + (up >> 5), 1, up),
                        }
                    } else if mode > ACROSS {
                        if !sides.right {
                            (&edges.left, y as i32 + (to_left >> 5), 1, to_left)
                        } else if (y as i32) < to_right >> 5 {
                            let up = ((width - x) as i32 * by_row) >> 5;
                            (&edges.top, x as i32 + (up >> 5), 1, up)
                        } else {
                            (&edges.right, y as i32 - (to_right >> 5), -1, to_right)
                        }
                    } else if (y as i32) < to_left >> 5 {
                        (&edges.top, x as i32 - (up >> 5), -1, up)
                    } else if is_right {
                        (&edges.right, y as i32 + (to_right >> 5), 1, to_right)
                    } else {
                        (&edges.left, y as i32 - (to_left >> 5), -1, to_left)
                    };
                    let rest = rest & 31;
                    let get = |i: isize| {
                        let place = (place as isize + i * step).clamp(-1, last);
                        i32::from(line[(place + 1) as usize])
                    };
                    let sum = get(-1) * (32 - rest)
                        + get(0) * (64 - rest)
                        + get(1) * (32 + rest)
                        + get(2) * rest;
                    *sample = ((sum + 64) >> 7) as u16;
                }
            }
        }
    }
}

/// How many samples a direction goes to the side with each row, and down with each column, in
/// units of 1/1024.
#[rustfmt::skip]
const STEPS: [(i32, i32); MODES] = [
    (0, 0), (0, 0), (0, 0),
    (2816, 372), (2048, 512), (1408, 744), (1024, 1024), (744, 1408), (512, 2048), (372, 2816),
    (256, 4096), (128, 8192), (0, 0), (128, 8192), (256, 4096), (372, 2816), (512, 2048),
    (744, 1408), (1024, 1024), (1408, 744), (2048, 512), (2816, 372), (4096, 256), (8192, 128),
    (0, 0), (8192, 128), (4096, 256), (2816, 372), (2048, 512), (1408, 744), (1024, 1024),
    (744, 1408), (512, 2048),
];

/// Fills a row with a line from a sample on its left to one on its right.
fn between(row: &mut [u16], left: u16, right: u16) {
    let width = row.len() as u64;
    let part = PARTS[width.ilog2() as usize];
    for (x, sample) in (0..).zip(row) {
        let sum = u64::from(left) * (width - x) + u64::from(right) * (x + 1) + width / 2;
        *sample = ((sum * part) >> 12) as u16;
    }
}
