//! The filter for the edges of blocks.

use super::motion::Motion;
use crate::picture::{Picture, Plane};

/// For each quantiser, how far samples can change for both kinds of edges, and how large a
/// difference can be across an edge and next to it.
const LIMITS: [[u8; 4]; 32] = [
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 0],
    [0, 0, 128, 3],
    [0, 1, 128, 3],
    [0, 1, 122, 3],
    [1, 1, 96, 4],
    [1, 1, 75, 4],
    [1, 1, 59, 4],
    [1, 1, 47, 6],
    [1, 1, 37, 6],
    [1, 1, 29, 6],
    [1, 2, 23, 7],
    [1, 2, 18, 8],
    [1, 2, 15, 8],
    [1, 2, 13, 9],
    [2, 3, 11, 9],
    [2, 3, 10, 10],
    [2, 3, 9, 10],
    [2, 4, 8, 11],
    [3, 4, 7, 11],
    [3, 5, 6, 12],
    [3, 5, 5, 13],
    [3, 5, 4, 14],
    [4, 7, 3, 15],
    [5, 8, 2, 16],
    [5, 9, 1, 17],
];

/// What is known of the edge of 4x4 samples on one side.
#[derive(Debug, Clone, Copy, Default)]
struct Edge {
    quant: u8,
    /// 2 for blocks that are predicted from their surroundings, and 1 if something else is
    /// different there.
    strength: u8,
}

/// The edges of a picture.
pub struct Filter {
    /// How many blocks of 4x4 samples are in a row.
    width: usize,
    /// For edges between columns, and for those between rows.
    edges: [Vec<Edge>; 2],
    has_chroma: bool,
}

/// The limits for the sides of an edge.
struct Limits {
    change: [i32; 2],
    across: i32,
    along: i32,
}

impl Limits {
    fn new(sides: [Edge; 2]) -> Limits {
        let change = sides.map(|side| match side.strength {
            0 => 0,
            strength => LIMITS[usize::from(side.quant)][usize::from(strength) - 1].into(),
        });
        let [_, _, across, along] = LIMITS[usize::from(sides[1].quant)];
        Limits {
            change,
            across: across.into(),
            along: 4 * i32::from(along),
        }
    }
}

impl Filter {
    /// The size is a multiple of 16 samples.
    pub fn new(width: usize, height: usize, has_chroma: bool) -> Filter {
        let count = width / 4 * (height / 4);
        Filter {
            width: width / 4,
            edges: [(); 2].map(|()| vec![Edge::default(); count]),
            has_chroma,
        }
    }

    /// Filters the edges of a block and some around it. `strength` is the one on all of its sides.
    /// If it is 0, it depends on `motions`, which has `stride` of them in a row.
    pub fn filter(
        &mut self,
        picture: &mut Picture<u8>,
        (x, y, size): (usize, usize, usize),
        (quant, strength): (usize, u8),
        (motions, stride): (&[Motion], usize),
    ) {
        let count = size / 4;
        let at = y / 4 * self.width + x / 4;
        let edge = Edge {
            quant: quant as u8,
            strength,
        };
        for i in 0..count {
            for side in [0, count - 1] {
                self.edges[0][at + i * self.width + side] = edge;
                self.edges[1][at + side * self.width + i] = edge;
            }
        }
        if strength == 0 {
            let motion_at = y / 4 * stride + x / 4;
            let sides = [(x, 1, 1, self.width, stride), (y, self.width, stride, 1, 1)];
            for (edges, (place, back, motion_back, step, motion_step)) in
                self.edges.iter_mut().zip(sides)
            {
                if place == 0 {
                    continue;
                }
                for i in 0..count {
                    let edge = at + i * step;
                    let motion = motion_at + i * motion_step;
                    if edges[edge - back].strength == 0
                        && motions[motion].is_far_from(&motions[motion - motion_back])
                    {
                        edges[edge].strength = 1;
                    }
                }
            }
        }
        for x in (x..x + size).step_by(8) {
            self.filter_corner(picture, x, y);
        }
        for y in (y + 8..y + size).step_by(8) {
            self.filter_corner(picture, x, y);
        }
    }

    /// Filters the edges that meet at a corner of 8x8 samples. Those after the corner are only
    /// filtered as far as nothing changes them later.
    fn filter_corner(&self, picture: &mut Picture<u8>, x: usize, y: usize) {
        let plane = &picture.planes[0];
        let (width, height) = (plane.width, plane.height);
        let parts = |place: usize, end: usize| {
            let first = if place > 0 { place - 4 } else { place };
            let last = if place + 8 >= end { place + 4 } else { place };
            (first..=last).step_by(4)
        };
        if x > 0 {
            for y in parts(y, height) {
                self.filter_edge(picture, x, y, 0);
            }
        }
        if y > 0 {
            for x in parts(x, width) {
                self.filter_edge(picture, x, y, 1);
            }
        }
    }

    fn filter_edge(&self, picture: &mut Picture<u8>, x: usize, y: usize, direction: usize) {
        let at = y / 4 * self.width + x / 4;
        let back = [1, self.width][direction];
        let sides = [self.edges[direction][at - back], self.edges[direction][at]];
        let strength = sides[0].strength.max(sides[1].strength);
        if strength == 0 {
            return;
        }
        let limits = Limits::new(sides);
        let count = if strength >= 2 && self.has_chroma {
            3
        } else {
            1
        };
        for (index, plane) in picture.planes[..count].iter_mut().enumerate() {
            let shift = usize::from(index > 0);
            let stride = plane.width;
            let start = (y >> shift) * stride + (x >> shift);
            let (step, next) = if direction == 0 {
                (1, stride)
            } else {
                (stride, 1)
            };
            match index {
                0 => filter_luma(plane, start, step, next, &limits),
                _ => filter_chroma(plane, start, step, next, &limits),
            }
        }
    }
}

/// How much samples next to the edge change, and whether the change is the weaker one.
struct Change {
    most: i32,
    is_weak: bool,
}

impl Change {
    /// `smooth` tells for both sides whether the samples there are nearly the same.
    fn new(limits: &Limits, smooth: [bool; 2]) -> Option<Change> {
        let more: i32 = smooth
            .map(|is_smooth| if is_smooth { 3 } else { 1 })
            .iter()
            .sum();
        let [a, b] = limits.change;
        smooth.contains(&true).then_some(Change {
            most: (a + b + more) >> 1,
            is_weak: smooth.contains(&false),
        })
    }

    /// Returns what is added before the edge and taken away behind it. `samples` are two on each
    /// side.
    #[inline(always)]
    fn at(&self, limits: &Limits, [a, b, c, d]: [i32; 4]) -> Option<i32> {
        let difference = c - b;
        let most = if self.is_weak { 384 } else { 256 };
        if difference == 0 || (limits.across * difference.abs()) & -128 > most {
            return None;
        }
        Some(match self.is_weak {
            true => clip((difference + 1) >> 1, self.most >> 1),
            false => clip((a - d + 4 * difference + 4) >> 3, self.most),
        })
    }
}

fn clip(value: i32, most: i32) -> i32 {
    value.clamp(-most, most)
}

fn filter_luma(plane: &mut Plane<u8>, start: usize, step: usize, next: usize, limits: &Limits) {
    let lines = [0, 1, 2, 3].map(|i| start + i * next);
    // Three samples on each side.
    let read = |plane: &Plane<u8>, at: usize| {
        [0, 1, 2, 3, 4, 5].map(|i| i32::from(plane.samples[at + i * step - 3 * step]))
    };
    let mut sums = [0; 2];
    for at in lines {
        let [_, b, c, d, e, _] = read(plane, at);
        sums[0] += b - c;
        sums[1] += e - d;
    }
    let smooth = sums.map(|sum| sum.abs() < limits.along);
    let Some(change) = Change::new(limits, smooth) else {
        return;
    };
    for at in lines {
        let [a, b, c, d, e, f] = read(plane, at);
        let Some(part) = change.at(limits, [b, c, d, e]) else {
            continue;
        };
        let most = match change.is_weak {
            true => limits.change.map(|most| most >> 1),
            false => limits.change,
        };
        let mut set = |at: usize, value: i32| plane.samples[at] = value.clamp(0, 255) as u8;
        set(at - step, c + part);
        set(at, d - part);
        if smooth[0] && (b - a).abs() <= limits.along >> 2 {
            set(
                at - 2 * step,
                b - clip((b - c + b - a - part) >> 1, most[0]),
            );
        }
        if smooth[1] && (e - f).abs() <= limits.along >> 2 {
            set(at + step, e - clip((e - d + e - f + part) >> 1, most[1]));
        }
    }
}

fn filter_chroma(plane: &mut Plane<u8>, start: usize, step: usize, next: usize, limits: &Limits) {
    let read = |plane: &Plane<u8>, at: usize| {
        [0, 1, 2, 3].map(|i| i32::from(plane.samples[at + i * step - 2 * step]))
    };
    let [a, b, c, d] = read(plane, start);
    let smooth = [a - b, d - c].map(|difference| 4 * difference.abs() < limits.along);
    let Some(change) = Change::new(limits, smooth) else {
        return;
    };
    for at in [start, start + next] {
        let [a, b, c, d] = read(plane, at);
        if let Some(part) = change.at(limits, [a, b, c, d]) {
            plane.samples[at - step] = (b + part).clamp(0, 255) as u8;
            plane.samples[at] = (c - part).clamp(0, 255) as u8;
        }
    }
}
