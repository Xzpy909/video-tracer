//! Predicts blocks of AVS2 from the samples around them.

use crate::picture::Sample;

pub const DC: u8 = 0;
pub const PLANE: u8 = 1;
pub const SMOOTH: u8 = 2;
/// Straight down.
pub const DOWN: u8 = 12;
/// To the right.
pub const ACROSS: u8 = 24;
/// The number of modes. Those without a name are other angles.
pub const MODES: u8 = 33;

/// Which neighbours of a block are there.
#[derive(Debug, Clone, Copy, Default)]
pub struct Neighbours {
    pub left: bool,
    pub top: bool,
    pub corner: bool,
    pub right: bool,
    pub below: bool,
}

/// Where the corner is in the samples around a block.
const CORNER: usize = 256;

/// The samples around a block: those on the left from the corner backwards, and those above it
/// from there on.
pub struct Around([i32; 2 * CORNER]);

impl Around {
    /// Collects the samples around a block. Missing ones get the values of others.
    pub fn new<S: Sample>(
        samples: &[S],
        stride: usize,
        start: usize,
        (width, height): (usize, usize),
        has: Neighbours,
        middle: i32,
    ) -> Around {
        let mut around = [middle; 2 * CORNER];
        let (left, top) = around.split_at_mut(CORNER);
        let (corner, top) = top.split_first_mut().unwrap();
        let word = |at: usize| i32::from(samples[at].to_word());
        if has.top {
            for (x, value) in top[..width].iter_mut().enumerate() {
                *value = word(start - stride + x);
            }
        }
        let mut last = width;
        if has.right {
            for (x, value) in top[width..2 * width].iter_mut().enumerate() {
                *value = word(start - stride + width + x);
            }
            last = 2 * width;
        }
        let value = top[last - 1];
        top[last..].fill(value);
        let mut rows = 0;
        if has.left {
            rows = height;
        }
        if has.below {
            rows = 2 * height;
        }
        for y in if has.left { 0 } else { height }..rows {
            left[CORNER - 1 - y] = word(start + y * stride - 1);
        }
        let rows = rows.max(height);
        let value = left[CORNER - rows];
        left[..CORNER - rows].fill(value);
        *corner = if has.corner {
            word(start - stride - 1)
        } else if has.top {
            top[0]
        } else if has.left {
            left[CORNER - 1]
        } else {
            middle
        };
        Around(around)
    }

    /// Collects as many samples as there are above the block and to its left. Those after them
    /// are the same as the last one.
    pub fn collect<S: Sample>(
        samples: &[S],
        stride: usize,
        start: usize,
        (above, beside): (usize, usize),
        has_corner: bool,
        middle: i32,
    ) -> Around {
        let mut around = [middle; 2 * CORNER];
        let word = |at: usize| i32::from(samples[at].to_word());
        if above > 0 {
            for (x, value) in around[CORNER + 1..][..above].iter_mut().enumerate() {
                *value = word(start - stride + x);
            }
            let last = around[CORNER + above];
            around[CORNER + above..].fill(last);
        }
        if beside > 0 {
            for y in 0..beside {
                around[CORNER - 1 - y] = word(start + y * stride - 1);
            }
            let last = around[CORNER - beside];
            around[..CORNER - beside].fill(last);
        }
        around[CORNER] = if has_corner {
            word(start - stride - 1)
        } else if above > 0 {
            around[CORNER + 1]
        } else if beside > 0 {
            around[CORNER - 1]
        } else {
            middle
        };
        Around(around)
    }

    /// A sample above the block, where 0 is the corner.
    #[inline(always)]
    pub fn top(&self, x: usize) -> i32 {
        self.0[CORNER + x]
    }

    #[inline(always)]
    pub fn left(&self, y: usize) -> i32 {
        self.0[CORNER - y]
    }
}

/// How far an angle goes to the side for each row: a factor and a shift.
const SLOPES: [(i32, u32); 33] = [
    (0, 0),
    (0, 0),
    (0, 0),
    (11, 2),
    (2, 0),
    (11, 3),
    (1, 0),
    (93, 7),
    (1, 1),
    (93, 8),
    (1, 2),
    (1, 3),
    (0, 0),
    (1, 3),
    (1, 2),
    (93, 8),
    (1, 1),
    (93, 7),
    (1, 0),
    (11, 3),
    (2, 0),
    (11, 2),
    (4, 0),
    (8, 0),
    (0, 0),
    (8, 0),
    (4, 0),
    (11, 2),
    (2, 0),
    (11, 3),
    (1, 0),
    (93, 7),
    (1, 1),
];

/// The same down for each column.
const SLOPES_DOWN: [(i32, u32); 33] = [
    (0, 0),
    (0, 0),
    (0, 0),
    (93, 8),
    (1, 1),
    (93, 7),
    (1, 0),
    (11, 3),
    (2, 0),
    (11, 2),
    (4, 0),
    (8, 0),
    (0, 0),
    (8, 0),
    (4, 0),
    (11, 2),
    (2, 0),
    (11, 3),
    (1, 0),
    (93, 7),
    (1, 1),
    (93, 8),
    (1, 2),
    (1, 3),
    (0, 0),
    (1, 3),
    (1, 2),
    (93, 8),
    (1, 1),
    (93, 7),
    (1, 0),
    (11, 3),
    (2, 0),
];

/// How many whole samples it is to the side after some steps, and how many 32nds.
fn slope((factor, shift): (i32, u32), steps: usize) -> (usize, i32) {
    let distance = (32 * steps as i32 * factor) >> shift;
    ((distance >> 5) as usize, distance & 31)
}

/// Mixes four samples next to each other.
#[inline(always)]
fn mix([a, b, c, d]: [i32; 4], part: i32) -> i32 {
    (a * (32 - part) + b * (64 - part) + c * (32 + part) + d * part + 64) >> 7
}

/// Predicts a block. `has` only matters without a direction.
pub fn predict<S: Sample>(
    target: &mut [S],
    stride: usize,
    size: (usize, usize),
    mode: u8,
    around: &Around,
    has: Neighbours,
    bits: u32,
) {
    let limit = (1 << bits) - 1;
    let sample = |value: i32| S::from_word(value.clamp(0, limit) as u16);
    predict_values(target, stride, size, mode, around, has, bits, sample);
}

/// The same with another way to store the values. They can be too large or too small.
#[expect(clippy::too_many_arguments, reason = "most are only passed on")]
pub fn predict_values<T: Copy>(
    target: &mut [T],
    stride: usize,
    (width, height): (usize, usize),
    mode: u8,
    around: &Around,
    has: Neighbours,
    bits: u32,
    sample: impl Fn(i32) -> T,
) {
    let rows = target.chunks_mut(stride).take(height);
    match mode {
        DC => {
            let sum = |values: &[i32]| values.iter().sum::<i32>();
            let top = || sum(&around.0[CORNER + 1..][..width]);
            let left = || sum(&around.0[CORNER - height..CORNER]);
            let (w, h) = (width as i32, height as i32);
            let value = match (has.top, has.left) {
                (true, true) => ((top() + left() + (w + h) / 2) * (512 / (w + h))) >> 9,
                (true, false) => (top() + w / 2) / w,
                (false, true) => (left() + h / 2) / h,
                (false, false) => 1 << (bits - 1),
            };
            rows.for_each(|row| row[..width].fill(sample(value)));
        }
        PLANE => {
            let slope = |size: usize, at: &dyn Fn(usize) -> i32| {
                let half = size / 2;
                let sum = |i: usize| i as i32 * (at(half + i) - at(half - i));
                let sum: i32 = (1..=half).map(sum).sum();
                let (factor, shift) = match size {
                    4 => (13, 7),
                    8 => (17, 10),
                    16 => (5, 11),
                    32 => (11, 15),
                    _ => (23, 19),
                };
                (32 * sum * factor + (1 << (shift - 1))) >> shift
            };
            let across = slope(width, &|x| around.top(x));
            let down = slope(height, &|y| around.left(y));
            let corners = 16 * (around.left(height) + around.top(width));
            let (w, h) = (width as i32, height as i32);
            let start = corners - (h / 2 - 1) * down - (w / 2 - 1) * across + 16;
            for (y, row) in rows.enumerate() {
                let mut value = start + y as i32 * down;
                for target in &mut row[..width] {
                    *target = sample(value >> 5);
                    value += across;
                }
            }
        }
        SMOOTH => {
            let (w, h) = (width.trailing_zeros(), height.trailing_zeros());
            let (a, b) = (around.top(width), around.left(height));
            let corner = match w.min(h) {
                _ if w == h => (a + b + 1) >> 1,
                shift => {
                    // AVS2 only has blocks that are up to 4 times as long.
                    let factor = [0, 21, 13, 7, 4, 2][w.abs_diff(h) as usize];
                    (((a << w) + (b << h)) * factor + (1 << (shift + 5))) >> (shift + 6)
                }
            };
            let twist = 2 * corner - a - b;
            let half = 1 << (w + h);
            for (y, row) in rows.enumerate() {
                let left = around.left(y + 1);
                for (x, target) in row[..width].iter_mut().enumerate() {
                    let top = around.top(x + 1);
                    let (x, y) = (x as i32, y as i32);
                    let across = (left << w) + (x + 1) * (a - left);
                    let down = (top << h) + (y + 1) * (b - top);
                    let sum = (across << h) + (down << w) + x * y * twist;
                    *target = sample((sum + half) >> (w + h + 1));
                }
            }
        }
        DOWN => {
            for row in rows {
                for (x, target) in row[..width].iter_mut().enumerate() {
                    *target = sample(around.top(x + 1));
                }
            }
        }
        ACROSS => rows
            .enumerate()
            .for_each(|(y, row)| row[..width].fill(sample(around.left(y + 1)))),
        3..=11 => {
            for (y, row) in rows.enumerate() {
                let (whole, part) = slope(SLOPES[usize::from(mode)], y + 1);
                let source = &around.0[CORNER + whole..][..width + 3];
                for (target, source) in row[..width].iter_mut().zip(source.windows(4)) {
                    *target = sample(mix([source[0], source[1], source[2], source[3]], part));
                }
            }
        }
        _ => {
            let down: [_; 64] =
                std::array::from_fn(|x| slope(SLOPES_DOWN[usize::from(mode)], x + 1));
            let is_between = mode < ACROSS;
            for (y, row) in rows.enumerate() {
                let (whole, part) = slope(SLOPES[usize::from(mode)], y + 1);
                for (x, (target, &(steps, down))) in row[..width].iter_mut().zip(&down).enumerate()
                {
                    let value = if !is_between {
                        let at = CORNER - y - steps;
                        let source = [0, 1, 2, 3].map(|i| around.0[at - i]);
                        mix(source, down)
                    } else if y < steps {
                        // It meets the samples above the block.
                        let at = CORNER + x - whole;
                        mix(
                            [2, 1, 0, -1].map(|i| around.0[at.wrapping_add_signed(i)]),
                            part,
                        )
                    } else {
                        let at = CORNER - (y - steps);
                        mix(
                            [-2, -1, 0, 1].map(|i| around.0[at.wrapping_add_signed(i)]),
                            down,
                        )
                    };
                    *target = sample(value);
                }
            }
        }
    }
}
