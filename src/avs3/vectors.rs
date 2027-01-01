//! How AVS3 finds out where blocks come from in other pictures.

use crate::avs2::intra::DC;
use crate::avs2::motion::{Guess, NOTHING, Vector, guess};

/// How a block is predicted from up to two other pictures, one from each list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    /// It is 0 if there is no picture.
    pub vectors: [Vector; 2],
    /// The places in the lists, or [`NOTHING`].
    pub sources: [i8; 2],
}

/// For blocks that are not predicted from other pictures.
pub const INTRA: Motion = Motion {
    vectors: [Vector { x: 0, y: 0 }; 2],
    sources: [NOTHING; 2],
};

impl Motion {
    /// The same with only one of the two pictures.
    fn only(self, list: usize) -> Motion {
        let mut motion = INTRA;
        motion.vectors[list] = self.vectors[list];
        motion.sources[list] = self.sources[list];
        motion
    }
}

/// A vector in sixteenths of a sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Precise {
    pub x: i32,
    pub y: i32,
}

impl Precise {
    /// Makes one that is not too long.
    pub fn new(x: i32, y: i32) -> Precise {
        let limit = |value: i32| value.clamp(-(1 << 17), (1 << 17) - 1);
        Precise {
            x: limit(x),
            y: limit(y),
        }
    }

    fn map(self, change: impl Fn(i32) -> i32) -> Precise {
        Precise {
            x: change(self.x),
            y: change(self.y),
        }
    }
}

/// How a block moves that also turns or changes its size: the vectors of its corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Affine {
    pub corners: [[Precise; 3]; 2],
    pub sources: [i8; 2],
    /// Without the third corner, at the bottom left, there are only 2.
    pub count: u8,
}

/// What is known about 4x4 samples of luma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    pub kind: Kind,
    pub is_skipped: bool,
    /// How many corners have vectors, if they do.
    pub corners: u8,
    /// The logarithms of the width and the height of the block.
    pub levels: (u8, u8),
    /// Where the block starts, in units.
    pub start: (u16, u16),
    /// How it is predicted from its neighbours.
    pub mode: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// It is not decoded yet, or belongs to another patch.
    Missing,
    Intra,
    Inter,
}

pub const MISSING: Unit = Unit {
    kind: Kind::Missing,
    is_skipped: false,
    corners: 0,
    levels: (2, 2),
    start: (0, 0),
    mode: DC,
};

/// What is known about the blocks of a picture, for each 4x4 samples.
pub struct Map {
    pub columns: usize,
    pub rows: usize,
    pub units: Vec<Unit>,
    pub motion: Vec<Motion>,
}

impl Map {
    pub fn new(columns: usize, rows: usize) -> Map {
        Map {
            columns,
            rows,
            units: vec![MISSING; columns * rows],
            motion: vec![INTRA; columns * rows],
        }
    }

    fn index(&self, x: isize, y: isize) -> Option<usize> {
        let (columns, rows) = (self.columns as isize, self.rows as isize);
        let is_inside = (0..columns).contains(&x) && (0..rows).contains(&y);
        is_inside.then(|| (y * columns + x) as usize)
    }

    /// The unit at a place.
    pub fn unit(&self, x: isize, y: isize) -> &Unit {
        self.index(x, y).map_or(&MISSING, |at| &self.units[at])
    }

    /// The motion at a place, if the block there is predicted from other pictures.
    fn motion(&self, x: isize, y: isize) -> Option<&Motion> {
        let at = self.index(x, y)?;
        (self.units[at].kind == Kind::Inter).then(|| &self.motion[at])
    }
}

/// The picture where vectors of the same place come from.
#[derive(Clone, Copy)]
pub struct Colocated<'a> {
    pub motion: &'a [Motion],
    /// How far its own pictures of the first list are away.
    pub distances: &'a [i32],
}

/// A block, and what there is to find its motion.
#[derive(Clone, Copy)]
pub struct Finder<'a> {
    pub map: &'a Map,
    /// How far the pictures of both lists are away.
    pub distances: &'a [Vec<i32>; 2],
    pub colocated: Option<Colocated<'a>>,
    pub has_two_lists: bool,
    /// The logarithm of the size of the largest blocks.
    pub tree_size: u32,
    /// The place and the size, in units.
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Makes a vector for one distance from one for another distance. The result is a multiple of
/// `1 << step`.
fn scale(vector: Vector, distance: i32, other: i32, step: u32) -> Vector {
    let ratio = i64::from((8192 / other * distance) << 1);
    vector.map(|value| {
        let product = i64::from(value) * ratio;
        let half = 8192 + (1i64 << step >> 1 << 14);
        let size = (product.abs() + half) >> 14 >> step << step;
        (product.signum() * size).clamp(-32768, 32767) as i16
    })
}

/// Rounds a number to a multiple of `1 << step`, where halves go away from 0.
fn round(value: i32, step: u32) -> i32 {
    value.signum() * ((value.abs() + (1 << step >> 1)) >> step << step)
}

/// Adds a difference from the stream.
pub fn add(vector: Vector, difference: (i32, i32), step: u32) -> Vector {
    let sum =
        |value: i16, more: i32| (i32::from(value) + (more << step)).clamp(-32768, 32767) as i16;
    Vector {
        x: sum(vector.x, difference.0),
        y: sum(vector.y, difference.1),
    }
}

/// How many steps there are for the precision of the corners.
pub const AFFINE_STEPS: [u32; 3] = [2, 4, 0];

impl Finder<'_> {
    /// The place of some neighbours: the lowest one on the left, the last one above, the one
    /// above to the right, the first one on the left, the one above to the left, and the first
    /// one above.
    fn neighbours(&self) -> [(isize, isize); 6] {
        let (x, y) = (self.x as isize, self.y as isize);
        let (width, height) = (self.width as isize, self.height as isize);
        [
            (x - 1, y + height - 1),
            (x + width - 1, y - 1),
            (x + width, y - 1),
            (x - 1, y),
            (x - 1, y - 1),
            (x, y - 1),
        ]
    }

    /// The vector of a neighbour for a list, made to fit another distance.
    fn scaled(&self, place: (isize, isize), list: usize, distance: i32) -> Option<Vector> {
        let motion = self.map.motion(place.0, place.1)?;
        let source = usize::try_from(motion.sources[list]).ok()?;
        let other = self.distances[list][source];
        Some(scale(motion.vectors[list], distance, other, 0))
    }

    /// Guesses a vector from the neighbours.
    pub fn guess(&self, list: usize, source: i8, step: u32) -> Vector {
        let distance = self.distances[list][source as usize];
        let [_, _, right, left, corner, top] = self.neighbours();
        let find = |place| self.scaled(place, list, distance);
        let near = [find(left), find(top), find(right).or_else(|| find(corner))];
        // It does not matter here to which picture they point.
        let near = near.map(|vector| vector.map_or((Vector::default(), NOTHING), |v| (v, 0)));
        let vector = guess(near, source, Guess::Middle);
        vector.map(|value| round(value.into(), step).clamp(-32768, 32767) as i16)
    }

    /// Guesses a vector from an earlier block.
    pub fn guess_from(&self, motion: &Motion, list: usize, source: i8, step: u32) -> Vector {
        let distance = self.distances[list][source as usize];
        let other = if motion.sources[list] == NOTHING {
            1 - list
        } else {
            list
        };
        match usize::try_from(motion.sources[other]) {
            Ok(place) => {
                let other_distance = self.distances[other][place];
                scale(motion.vectors[other], distance, other_distance, step)
            }
            Err(_) => Vector::default(),
        }
    }

    /// The vectors from about the same place in another picture.
    fn colocated(&self, x: usize, y: usize) -> Option<Motion> {
        let middle = |place: usize, end: usize| {
            let start = place & !3;
            if start + 2 >= end {
                (start + end) >> 1
            } else {
                start + 2
            }
        };
        let place = middle(y, self.map.rows) * self.map.columns + middle(x, self.map.columns);
        let colocated = self.colocated?;
        let motion = colocated.motion.get(place)?;
        let source = usize::try_from(motion.sources[0]).ok()?;
        let other = *colocated.distances.get(source)?;
        let vector = |list: usize| scale(motion.vectors[0], self.distances[list][0], other, 0);
        Some(match self.has_two_lists {
            true => Motion {
                vectors: [vector(0), vector(1)],
                sources: [0, 0],
            },
            false => Motion {
                vectors: [vector(0), Vector::default()],
                sources: [0, NOTHING],
            },
        })
    }

    /// The motion that comes from another picture, or something to take its place.
    fn colocated_or_guess(&self) -> Motion {
        if let Some(motion) = self.colocated(self.x, self.y) {
            return motion;
        }
        match self.has_two_lists {
            true => Motion {
                vectors: [self.guess(0, 0, 0), self.guess(1, 0, 0)],
                sources: [0, 0],
            },
            false => Motion {
                sources: [0, NOTHING],
                ..INTRA
            },
        }
    }

    /// The motion of neighbours: one with two pictures, one with only the second and one with
    /// only the first.
    fn of_neighbours(&self) -> [Motion; 3] {
        let [lowest, last, right, left, corner, top] = self.neighbours();
        let (mut first, mut second, mut both) = (None, None, None);
        let mut last_both = INTRA;
        for (x, y) in [lowest, last, right, left, top, corner] {
            let Some(&motion) = self.map.motion(x, y) else {
                continue;
            };
            match motion.sources {
                [_, NOTHING] => first = first.or(Some(motion)),
                [NOTHING, _] => second = second.or(Some(motion)),
                _ => {
                    both = both.or(Some(motion));
                    last_both = motion;
                }
            }
        }
        let mixed = match (first, second) {
            (Some(first), Some(second)) => Some(Motion {
                vectors: [first.vectors[0], second.vectors[1]],
                sources: [first.sources[0], second.sources[1]],
            }),
            _ => None,
        };
        let still = Motion {
            sources: [0, 0],
            ..INTRA
        };
        let last_both = both.map(|_| last_both);
        let single =
            |found: Option<Motion>, list: usize| found.or(last_both).unwrap_or(still).only(list);
        [
            both.or(mixed).unwrap_or(still),
            single(second, 1),
            single(first, 0),
        ]
    }

    /// The motion for a number from the stream. `history` has that of the last blocks.
    pub fn skipped(&self, number: usize, history: &[Motion]) -> Motion {
        if number == 0 {
            return self.colocated_or_guess();
        }
        let neighbours = self.of_neighbours();
        if number < 4 {
            return neighbours[number - 1];
        }
        let mut found = vec![self.colocated_or_guess()];
        found.extend(neighbours);
        for motion in history.iter().rev() {
            if !found.contains(motion) {
                found.push(*motion);
            }
        }
        match (found.get(number), history.last()) {
            (Some(motion), _) | (None, Some(motion)) => *motion,
            (None, None) => found[3],
        }
    }

    /// The motion of a neighbour with a small difference.
    pub fn near(&self, base: usize, step: usize, direction: usize) -> Motion {
        let places = self.neighbours();
        let all: [_; 5] = std::array::from_fn(|at| self.map.motion(places[at].0, places[at].1));
        let is_new = |at: usize, others: &[usize]| {
            all[at].filter(|motion| others.iter().all(|&other| all[other] != Some(*motion)))
        };
        let found = [
            all[0],
            is_new(1, &[0]),
            is_new(2, &[1]),
            is_new(3, &[0]),
            is_new(4, &[3, 1]),
        ];
        let mut found = found.into_iter().flatten().copied();
        let count = found.clone().count();
        let mut motion = match found.nth(base) {
            Some(motion) => motion,
            None if count == base => self.colocated_or_guess(),
            None => Motion {
                sources: [0, NOTHING],
                ..INTRA
            },
        };
        let mut steps = [1 << step; 2];
        if !motion.sources.contains(&NOTHING) {
            let [first, second] = motion.sources;
            // The closer picture gets a smaller difference.
            let first = 2 * self.distances[0][first as usize];
            let second = 2 * self.distances[1][second as usize];
            let (far, near) = if second.abs() >= first.abs() {
                (second, first)
            } else {
                (first, second)
            };
            let weight = 16384 / far.abs() * near.abs();
            let sign = if (far < 0) == (near < 0) { 1 } else { -1 };
            let less = sign * ((weight * steps[0] + 8192) >> 14);
            steps[usize::from(second.abs() < first.abs())] = less;
        }
        for (list, step) in steps.into_iter().enumerate() {
            if motion.sources[list] != NOTHING {
                let difference = [(step, 0), (-step, 0), (0, step), (0, -step)][direction];
                motion.vectors[list] = add(motion.vectors[list], difference, 0);
            }
        }
        motion
    }

    /// Guesses the vectors of the two upper corners from the neighbours.
    pub fn guess_corners(&self, list: usize, source: i8, step: u32) -> [Precise; 2] {
        let distance = self.distances[list][source as usize];
        let [_, last, right, left, corner, top] = self.neighbours();
        let find = |places: &[(isize, isize)]| {
            let mut found = places.iter();
            let vector = found.find_map(|&place| self.scaled(place, list, distance));
            let vector = vector.unwrap_or_default();
            let exact = |value: i16| round(4 * i32::from(value), step);
            Precise::new(exact(vector.x), exact(vector.y))
        };
        [find(&[left, top, corner]), find(&[last, right])]
    }

    /// The motion of a block that turns or changes its size, for a number from the stream.
    pub fn affine(&self, number: usize) -> Affine {
        let places = self.neighbours();
        let mut found: [Option<&Unit>; 5] = std::array::from_fn(|at| {
            let unit = self.map.unit(places[at].0, places[at].1);
            (unit.corners > 0).then_some(unit)
        });
        // Each block only counts once.
        let is_same = |one: Option<&Unit>, other: Option<&Unit>| {
            one.is_some() && one.map(|unit| unit.start) == other.map(|unit| unit.start)
        };
        let [lowest, last, right, left, corner] = found;
        if is_same(right, last) {
            found[2] = None;
        }
        if is_same(left, lowest) {
            found[3] = None;
        }
        if is_same(corner, left) || is_same(corner, last) {
            found[4] = None;
        }
        let mut count = 0;
        // There are at most two of this kind.
        for unit in found.into_iter().flatten().take(2) {
            if count == number {
                return self.continued(unit);
            }
            count += 1;
        }
        self.of_corners(number - count).unwrap_or(Affine {
            corners: [[Precise::default(); 3]; 2],
            sources: [0, NOTHING],
            count: 2,
        })
    }

    /// Goes on with the motion of a neighbour.
    fn continued(&self, unit: &Unit) -> Affine {
        let (width, height) = (1 << unit.levels.0, 1 << unit.levels.1);
        let (x, y) = (usize::from(unit.start.0), usize::from(unit.start.1));
        let corner = |right: bool, below: bool| {
            let x = x + if right { width / 4 - 1 } else { 0 };
            let y = y + if below { height / 4 - 1 } else { 0 };
            self.map.motion[y * self.map.columns + x]
        };
        let corners = [
            corner(false, false),
            corner(true, false),
            corner(false, true),
            corner(true, true),
        ];
        let mut start_y = 4 * y as i32;
        // Of larger blocks above only the last row is used.
        let end = 4 * y + height;
        let is_above = end % (1 << self.tree_size) == 0 && end == 4 * self.y;
        let count = if is_above { 2 } else { unit.corners };
        let (top, bottom) = if is_above {
            start_y = end as i32;
            ([corners[2], corners[3]], corners[2])
        } else {
            ([corners[0], corners[1]], corners[2])
        };
        let mut affine = Affine {
            corners: [[Precise::default(); 3]; 2],
            sources: corners[0].sources,
            count,
        };
        let (left, up) = (
            4 * self.x as i32 - 4 * x as i32,
            4 * self.y as i32 - start_y,
        );
        let (own_width, own_height) = (4 * self.width as i32, 4 * self.height as i32);
        for list in 0..2 {
            if affine.sources[list] == NOTHING {
                continue;
            }
            let vector = |motion: Motion| {
                let Vector { x, y } = motion.vectors[list];
                (i32::from(x), i32::from(y))
            };
            let (first, second) = (vector(top[0]), vector(top[1]));
            let across = (
                (second.0 - first.0) << (7 - unit.levels.0),
                (second.1 - first.1) << (7 - unit.levels.0),
            );
            let down = if count == 3 {
                let third = vector(bottom);
                (
                    (third.0 - first.0) << (7 - unit.levels.1),
                    (third.1 - first.1) << (7 - unit.levels.1),
                )
            } else {
                (-across.1, across.0)
            };
            let at = |x: i32, y: i32| {
                let sum = |first: i32, across: i32, down: i32| {
                    4 * (round((first << 7) + across * x + down * y, 7) >> 7)
                };
                Precise::new(
                    sum(first.0, across.0, down.0),
                    sum(first.1, across.1, down.1),
                )
            };
            affine.corners[list] = [
                at(left, up),
                at(left + own_width, up),
                at(left, up + own_height),
            ];
        }
        affine
    }

    /// Takes the motion of the corners from different neighbours.
    fn of_corners(&self, number: usize) -> Option<Affine> {
        let [lowest, last, right, left, corner, top] = self.neighbours();
        let find = |places: &[(isize, isize)]| {
            let mut places = places.iter();
            places.find_map(|&(x, y)| self.map.motion(x, y).copied())
        };
        let end = (self.x + self.width - 1, self.y + self.height - 1);
        let found = [
            find(&[left, top, corner]),
            find(&[last, right]),
            find(&[lowest]),
            self.colocated(end.0, end.1),
        ];
        const WAYS: [&[usize]; 6] = [
            &[0, 1, 2],
            &[0, 1, 3],
            &[0, 2, 3],
            &[1, 2, 3],
            &[0, 1],
            &[0, 2],
        ];
        let is_usable = |way: &[usize], list: usize| {
            let source =
                |corner: usize| found[corner].map_or(NOTHING, |motion| motion.sources[list]);
            let first = source(way[0]);
            first != NOTHING && way.iter().all(|&corner| source(corner) == first)
        };
        // All corners have to be there, even if only one list is used.
        let mut ways = WAYS.iter().enumerate().filter(|(_, way)| {
            way.iter().all(|&corner| found[corner].is_some())
                && (is_usable(way, 0) || is_usable(way, 1))
        });
        let (index, way) = ways.nth(number)?;
        let mut affine = Affine {
            corners: [[Precise::default(); 3]; 2],
            sources: [NOTHING; 2],
            count: way.len() as u8,
        };
        for list in (0..2).filter(|&list| is_usable(way, list)) {
            affine.sources[list] = found[way[0]].map_or(NOTHING, |motion| motion.sources[list]);
            let mut corners = found.map(|motion| {
                let Vector { x, y } = motion.unwrap_or(INTRA).vectors[list];
                (i32::from(x), i32::from(y))
            });
            // The one that is missing follows from the others.
            let other =
                |a: (i32, i32), b: (i32, i32), c: (i32, i32)| (a.0 + b.0 - c.0, a.1 + b.1 - c.1);
            let [a, b, c, d] = corners;
            match index {
                1 => corners[2] = other(d, a, b),
                2 => corners[1] = other(d, a, c),
                3 => corners[0] = other(b, c, d),
                5 => {
                    let shift = 7 + self.width.ilog2() - self.height.ilog2();
                    corners[1] = (
                        round(((c.1 - a.1) << shift) + (a.0 << 7), 7) >> 7,
                        round(((a.0 - c.0) << shift) + (a.1 << 7), 7) >> 7,
                    );
                }
                _ => {}
            }
            affine.corners[list] =
                [0, 1, 2].map(|at| Precise::new(4 * corners[at].0, 4 * corners[at].1));
        }
        Some(affine)
    }
}

impl Affine {
    /// The vectors of the parts of a block for one list. `levels` are the logarithms of its
    /// width and its height, and `part` is the size of a part.
    pub fn vectors(&self, list: usize, levels: (u32, u32), part: usize, target: &mut Vec<Precise>) {
        let [first, second, third] = self.corners[list];
        let (width, height) = (1usize << levels.0, 1usize << levels.1);
        let slope = |from: i32, to: i32, level: u32| ((to - from) << 7) >> level;
        let across = Precise {
            x: slope(first.x, second.x, levels.0),
            y: slope(first.y, second.y, levels.0),
        };
        let down = if self.count == 3 {
            Precise {
                x: slope(first.x, third.x, levels.1),
                y: slope(first.y, third.y, levels.1),
            }
        } else {
            Precise {
                x: -across.y,
                y: across.x,
            }
        };
        target.clear();
        for y in (0..height).step_by(part) {
            for x in (0..width).step_by(part) {
                // Parts in the corners have exactly the vectors of the corners.
                let (x, y) = if (x, y) == (0, 0) {
                    (0, 0)
                } else if (x + part, y) == (width, 0) {
                    (width, 0)
                } else if (x, y + part) == (0, height) && self.count == 3 {
                    (0, height)
                } else {
                    (x + part / 2, y + part / 2)
                };
                let (x, y) = (x as i32, y as i32);
                let sum = Precise {
                    x: (first.x << 7) + across.x * x + down.x * y,
                    y: (first.y << 7) + across.y * x + down.y * y,
                };
                let vector = sum.map(|value| round(value, 7) >> 7);
                target.push(Precise::new(vector.x, vector.y));
            }
        }
    }
}

impl From<Precise> for Vector {
    /// The closest one in quarters of a sample.
    fn from(precise: Precise) -> Vector {
        let short = |value: i32| (round(value, 2) >> 2).clamp(-32768, 32767) as i16;
        Vector {
            x: short(precise.x),
            y: short(precise.y),
        }
    }
}
