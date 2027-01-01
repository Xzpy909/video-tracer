//! The vectors of AVS2, and prediction from other pictures.

use crate::picture::{Plane, Sample};

/// A distance in quarters of a sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Vector {
    pub x: i16,
    pub y: i16,
}

/// In B pictures, the numbers of the later and the earlier picture.
pub const LATER: i8 = 0;
pub const EARLIER: i8 = 1;
pub const NOTHING: i8 = -1;

/// How a block is predicted from other pictures. In B pictures the first vector is for the
/// earlier picture, and the second one for the later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    pub vectors: [Vector; 2],
    /// Which pictures it uses, or [`NOTHING`].
    pub sources: [i8; 2],
    /// Whether the second vector was made from the first one. This is only for B pictures.
    pub is_symmetric: bool,
}

/// For blocks that are not predicted from other pictures.
pub const INTRA: Motion = Motion {
    vectors: [Vector { x: 0, y: 0 }; 2],
    sources: [NOTHING; 2],
    is_symmetric: false,
};

/// The distance to a picture in time, in halves of a frame, and 16384 divided by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Distance {
    pub length: i32,
    pub inverse: i32,
}

impl Distance {
    pub fn new(frames: i32) -> Distance {
        let length = ((2 * frames) & 511).max(1);
        Distance {
            length,
            inverse: 16384 / length,
        }
    }

    /// Makes a vector over this distance from one over another distance.
    pub fn scale_neighbour(self, vector: Vector, other: Distance) -> Vector {
        let scale = |value: i16| {
            let value = i64::from(value);
            let product = value.abs() * i64::from(self.length * other.inverse) + 8192;
            (value.signum() * (product >> 14)).clamp(-32768, 32767) as i16
        };
        vector.map(scale)
    }

    /// The same with another way to round, for vectors that come from another picture, or from
    /// the same block.
    pub fn scale_same_place(self, vector: Vector, other: Distance) -> Vector {
        let factor = i64::from(self.length * other.inverse);
        vector.map(|value| ((i64::from(value) * factor + 8192) >> 14) as i16)
    }

    /// The same for a vector from the later picture in a B picture.
    pub fn scale_later(self, vector: Vector, other: Distance) -> Vector {
        let scale = |value: i16| {
            let value = i64::from(value);
            let product = i64::from(other.inverse) * (1 + value.abs() * i64::from(self.length));
            (value.signum() * ((product - 1) >> 14)) as i16
        };
        vector.map(scale)
    }
}

impl Vector {
    pub fn map(self, change: impl Fn(i16) -> i16) -> Vector {
        Vector {
            x: change(self.x),
            y: change(self.y),
        }
    }

    pub fn negated(self) -> Vector {
        self.map(i16::wrapping_neg)
    }

    /// Adds a difference from the stream. If the steps grow, large differences count twice.
    pub fn plus(self, difference: Vector, steps_grow: bool) -> Vector {
        let [x, y] = [(self.x, difference.x), (self.y, difference.y)]
            .map(|(start, difference)| (i32::from(start), i32::from(difference)));
        let (mut sum_x, mut sum_y) = (x.0 + x.1, y.0 + y.1);
        if steps_grow {
            // From 2 steps away on, only every second position can be reached.
            let (odd_x, odd_y) = (-(x.0 & 1), -(y.0 & 1));
            let far =
                |odd: i32, difference: i32| 2 * difference - odd - 2 * (difference - odd).signum();
            if (x.1 - odd_x).abs() > 2 {
                sum_x = x.0 + far(odd_x, x.1);
                sum_y = y.0 + 2 * y.1 + odd_y;
            } else if (y.1 - odd_y).abs() > 2 {
                sum_x = x.0 + 2 * x.1 + odd_x;
                sum_y = y.0 + far(odd_y, y.1);
            }
        }
        let limit = |value: i32| value.clamp(-32768, 32767) as i16;
        Vector {
            x: limit(sum_x),
            y: limit(sum_y),
        }
    }
}

/// How the vector of a block is guessed from its neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guess {
    Middle,
    Left,
    Top,
    Right,
}

/// Guesses a vector from those to the left, above, and above to the right. They come with the
/// pictures they point to, and are already scaled.
pub fn guess(near: [(Vector, i8); 3], source: i8, preferred: Guess) -> Vector {
    let only = |index: usize| (0..3).all(|i| (near[i].1 != NOTHING) == (i == index));
    if let Some(index) = (0..3).find(|&index| only(index)) {
        return near[index].0;
    }
    let index = match preferred {
        Guess::Left => Some(0),
        Guess::Top => Some(1),
        Guess::Right => Some(2),
        Guess::Middle => None,
    };
    if let Some(index) = index.filter(|&index| near[index].1 == source) {
        return near[index].0;
    }
    let near = near.map(|(vector, _)| vector);
    Vector {
        x: middle(near.map(|vector| vector.x)),
        y: middle(near.map(|vector| vector.y)),
    }
}

/// The middle between the two values that go best together.
fn middle(values: [i16; 3]) -> i16 {
    let [a, b, c] = values.map(i32::from);
    let is_alone =
        |one: i32, x: i32, y: i32| (one < 0 && x > 0 && y > 0) || (one > 0 && x < 0 && y < 0);
    let (ab, bc, ca) = ((a - b).abs(), (b - c).abs(), (c - a).abs());
    let least = ab.min(bc).min(ca);
    let sum = if is_alone(a, b, c) {
        b + c
    } else if is_alone(b, a, c) {
        c + a
    } else if is_alone(c, a, b) || least == ab {
        a + b
    } else if least == bc {
        b + c
    } else {
        c + a
    };
    (sum / 2) as i16
}

pub const LUMA: [[i32; 8]; 4] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [-1, 4, -10, 57, 19, -7, 3, -1],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [-1, 3, -7, 19, 57, -10, 4, -1],
];

pub const CHROMA: [[i32; 4]; 8] = [
    [0, 64, 0, 0],
    [-4, 62, 6, 0],
    [-6, 56, 15, -1],
    [-5, 47, 25, -3],
    [-4, 36, 36, -4],
    [-3, 25, 47, -5],
    [-1, 15, 56, -6],
    [0, 6, 62, -4],
];

/// A predicted block without gaps between the rows.
pub type Prediction = [u16; 64 * 64];

/// Predicts a block of a plane. `x` and `y` count quarters of a sample for luma, and eighths
/// for chroma.
pub fn predict<S: Sample>(
    target: &mut Prediction,
    plane: &Plane<S>,
    is_chroma: bool,
    (x, y): (i32, i32),
    size: (usize, usize),
    bits: u32,
) {
    let room = &mut [0; ROOM];
    match is_chroma {
        false => {
            let (whole, parts) = ((x >> 2, y >> 2), (x & 3, y & 3));
            let filters = (&LUMA[parts.0 as usize], &LUMA[parts.1 as usize]);
            interpolate(target, room, plane, whole, parts, filters, size, bits);
        }
        true => {
            let (whole, parts) = ((x >> 3, y >> 3), (x & 7, y & 7));
            let filters = (&CHROMA[parts.0 as usize], &CHROMA[parts.1 as usize]);
            interpolate(target, room, plane, whole, parts, filters, size, bits);
        }
    }
}

/// The most samples that a block is made from.
pub const ROOM: usize = 71 * 71;

/// Predicts a block with up to 64 rows and columns between samples. `parts` only says where no
/// filter is needed.
#[expect(
    clippy::too_many_arguments,
    reason = "most are numbers that belong together"
)]
#[inline(always)]
pub fn interpolate<const TAPS: usize, S: Sample>(
    target: &mut [u16],
    room: &mut [i32; ROOM],
    plane: &Plane<S>,
    (x, y): (i32, i32),
    parts: (i32, i32),
    filters: (&[i32; TAPS], &[i32; TAPS]),
    (width, height): (usize, usize),
    bits: u32,
) {
    let before = TAPS as i32 / 2 - 1;
    let limit = (1 << bits) - 1;
    let (before_x, more_x) = if parts.0 > 0 {
        (before, TAPS - 1)
    } else {
        (0, 0)
    };
    let (before_y, more_y) = if parts.1 > 0 {
        (before, TAPS - 1)
    } else {
        (0, 0)
    };
    // All samples that are needed, with those at the edge instead of others outside.
    let stride = width + more_x;
    let rows = height + more_y;
    fetch(room, plane, (x - before_x, y - before_y), (stride, rows));
    let targets = target.chunks_exact_mut(width).take(height);
    if parts.0 == 0 && parts.1 == 0 {
        for (target, source) in targets.zip(room.chunks_exact(stride)) {
            for (target, &source) in target.iter_mut().zip(source) {
                *target = source as u16;
            }
        }
        return;
    }
    // Both filters together have more bits before they are rounded.
    let (first, last) = match parts {
        (0, _) => (0, 6),
        (_, 0) => (6, 0),
        _ => (bits - 8, 20 - bits),
    };
    if parts.0 > 0 {
        let half = 1 << first >> 1;
        let is_last = parts.1 == 0;
        for source in room.chunks_exact_mut(stride).take(rows) {
            // Each result takes the place of a sample that is not needed any more.
            for x in 0..width {
                let window: &[i32; TAPS] = source[x..x + TAPS].try_into().unwrap();
                let sum: i32 = window.iter().zip(filters.0).map(|(a, b)| a * b).sum();
                let value = (sum + half) >> first;
                source[x] = if is_last {
                    value.clamp(0, limit)
                } else {
                    value
                };
            }
        }
    }
    if parts.1 == 0 {
        for (target, source) in targets.zip(room.chunks_exact(stride)) {
            for (target, &source) in target.iter_mut().zip(source) {
                *target = source as u16;
            }
        }
        return;
    }
    let half = 1 << (last - 1);
    for (row, target) in targets.enumerate() {
        let mut sums = [half; 64];
        for (source, factor) in room[row * stride..].chunks(stride).zip(filters.1) {
            for (sum, source) in sums[..width].iter_mut().zip(source) {
                *sum += source * factor;
            }
        }
        for (target, sum) in target.iter_mut().zip(sums) {
            *target = (sum >> last).clamp(0, limit) as u16;
        }
    }
}

/// Copies a part of a plane. Outside it has the samples at the edge.
#[inline(always)]
fn fetch<S: Sample>(
    room: &mut [i32],
    plane: &Plane<S>,
    (x, y): (i32, i32),
    (width, height): (usize, usize),
) {
    let (right, bottom) = (plane.width as i32 - 1, plane.height as i32 - 1);
    let is_inside = x >= 0 && x + width as i32 - 1 <= right;
    for (row, y) in room.chunks_exact_mut(width).take(height).zip(y..) {
        let start = y.clamp(0, bottom) as usize * plane.width;
        let source = &plane.samples[start..][..plane.width];
        if is_inside {
            for (target, source) in row.iter_mut().zip(&source[x as usize..]) {
                *target = source.to_word().into();
            }
        } else {
            for (target, x) in row.iter_mut().zip(x..) {
                *target = source[x.clamp(0, right) as usize].to_word().into();
            }
        }
    }
}
