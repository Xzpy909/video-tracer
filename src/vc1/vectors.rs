//! Predicts vectors from those of neighbors.

use super::headers::{Kind, PictureHeader, Structure};
use super::macroblocks::Macroblock;
use super::predict::Vector;
use super::tables::{self, FieldScale};
use crate::bits::BitReader;

/// The macroblocks of a slice that are decoded so far, by rows.
pub(super) struct Grid {
    pub macroblocks: Vec<Macroblock>,
    pub columns: usize,
}

/// The macroblock to predict vectors for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Place {
    pub column: usize,
    /// The row in the slice.
    pub row: usize,
    /// Rows of the picture that are above the slice, and all rows.
    pub first_row: usize,
    pub rows: usize,
}

/// A vector that is not complete yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Difference {
    pub x: i32,
    pub y: i32,
    /// For fields, whether the vector points to another field than expected.
    pub is_other: bool,
}

/// How many blocks of a macroblock get the vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Macroblock,
    /// Two blocks next to each other, for one field of an interlaced frame.
    Half,
    Block,
}

/// A vector of a neighbor.
#[derive(Debug, Clone, Copy)]
struct Neighbor {
    x: i32,
    y: i32,
    is_opposite: bool,
}

impl Neighbor {
    fn mean(self, other: Neighbor) -> Neighbor {
        Neighbor {
            x: (self.x + other.x + 1) >> 1,
            y: (self.y + other.y + 1) >> 1,
            is_opposite: self.is_opposite,
        }
    }

    /// In interlaced frames, whether it points to the other field.
    fn is_to_other_field(self) -> bool {
        self.y & 4 != 0
    }
}

fn median(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(a.min(b).max(c))
}

/// The median of all three, where those that are missing count as 0.
fn median_of(neighbors: [Option<Neighbor>; 3]) -> (i32, i32) {
    let [a, b, c] = neighbors.map(|neighbor| neighbor.map_or((0, 0), |n| (n.x, n.y)));
    (median(a.0, b.0, c.0), median(a.1, b.1, c.1))
}

/// Puts a vector together, which starts again at the other end of its range.
fn wrap(value: i32, limit: i32) -> i32 {
    ((value + limit) & (2 * limit - 1)) - limit
}

fn to_vector(x: i32, y: i32) -> Vector {
    [x as i16, y as i16]
}

/// The vector for chroma in macroblocks with one for each block: something in the
/// middle of those that are used.
pub(super) fn middle(vectors: &[Vector; 4], is_used: impl Fn(usize) -> bool) -> Option<Vector> {
    let mut used = [[0; 4]; 2];
    let mut count = 0;
    for (i, vector) in vectors.iter().enumerate() {
        if is_used(i) {
            used[0][count] = vector[0].into();
            used[1][count] = vector[1].into();
            count += 1;
        }
    }
    let value = |values: &mut [i32; 4]| {
        let values = &mut values[..count];
        values.sort_unstable();
        match *values {
            [_, a, b, _] | [a, b] => (a + b) / 2,
            [_, a, _] => a,
            _ => 0,
        }
    };
    let [x, y] = used.each_mut().map(value);
    (count >= 2).then(|| to_vector(x, y))
}

/// The part of a vector up to a picture, or beyond it, for B pictures that take
/// vectors from the picture after them.
pub(super) fn part(vector: Vector, fraction: i32, quarters: bool) -> [Vector; 2] {
    [fraction, fraction - 256].map(|fraction| {
        vector.map(|value| {
            let product = i32::from(value) * fraction;
            let value = match quarters {
                true => (product + 128) >> 8,
                false => 2 * ((product + 255) >> 9),
            };
            value as i16
        })
    })
}

/// Keeps a macroblock that a vector points to near the picture. `shift` tells how
/// large it is.
fn pull_back(value: i32, position: usize, count: usize, shift: u32, first: i32) -> i32 {
    let start = (position << shift) as i32;
    let last = (count << shift) as i32 - 4;
    (start + value).max(first).min(last) - start
}

impl Grid {
    pub fn current(&mut self, place: Place) -> &mut Macroblock {
        &mut self.macroblocks[place.row * self.columns + place.column]
    }

    /// A vector by the place of its block in the slice, in units of 8 samples.
    fn neighbor(&self, x: usize, y: usize, direction: usize) -> Neighbor {
        let macroblock = &self.macroblocks[y / 2 * self.columns + x / 2];
        let block = x % 2 + y % 2 * 2;
        let [x, y] = macroblock.vectors[direction][block].map(i32::from);
        Neighbor {
            x,
            y,
            is_opposite: macroblock.opposite[direction] >> block & 1 != 0,
        }
    }

    fn is_intra(&self, x: usize, y: usize) -> bool {
        let macroblock = &self.macroblocks[y / 2 * self.columns + x / 2];
        macroblock.intra >> (x % 2 + y % 2 * 2) & 1 != 0
    }

    pub fn set(
        &mut self,
        place: Place,
        direction: usize,
        block: usize,
        scope: Scope,
        vector: Vector,
        is_opposite: bool,
    ) {
        let blocks = match scope {
            Scope::Macroblock => 0..4,
            Scope::Half => block..block + 2,
            Scope::Block => block..block + 1,
        };
        let macroblock = self.current(place);
        for block in blocks {
            macroblock.vectors[direction][block] = vector;
            macroblock.opposite[direction] &= !(1 << block);
            macroblock.opposite[direction] |= u8::from(is_opposite) << block;
        }
    }

    /// Sets a vector in progressive P pictures and in fields.
    #[expect(clippy::too_many_arguments)]
    pub fn predict(
        &mut self,
        bits: &mut BitReader,
        header: &PictureHeader,
        is_final: bool,
        place: Place,
        block: usize,
        scope: Scope,
        difference: Difference,
        direction: usize,
    ) {
        let is_field = header.frame.structure == Structure::Fields;
        let (x, y) = (2 * place.column + block % 2, 2 * place.row + block / 2);
        let is_last = place.column + 1 == self.columns;
        let other = match (scope, block) {
            (Scope::Macroblock, _) if self.columns == 1 => None,
            (Scope::Macroblock, _) if is_last && is_field && header.four_vectors => {
                Some((x - 2, y))
            }
            (Scope::Macroblock, _) if is_last => Some((x - 1, y)),
            (Scope::Macroblock, _) => Some((x + 2, y)),
            (_, 0) if x > 0 => Some((x - 1, y)),
            (_, 0) if is_field && self.columns == 1 => None,
            (_, 0) if is_final => Some((x + 1, y)),
            // Early encoders took the last block of the row before.
            (_, 0) => y.checked_sub(1).map(|y| (2 * self.columns - 1, y)),
            (_, 1) if is_last => Some((x - 1, y)),
            (_, 1 | 2) => Some((x + 1, y)),
            _ => Some((x - 1, y)),
        };
        let above = |(x, y): (usize, usize)| Some((x, y.checked_sub(1)?));
        let places = [
            above((x, y)),
            other.and_then(above),
            x.checked_sub(1).map(|x| (x, y)),
        ];
        let is_usable = |&(x, y): &(usize, usize)| !(is_field && self.is_intra(x, y));
        let mut neighbors = places.map(|place| {
            let (x, y) = place.filter(is_usable)?;
            Some(self.neighbor(x, y, direction))
        });

        let mut is_opposite = false;
        if is_field {
            let count = |opposite| {
                let found = neighbors.iter().flatten();
                found.filter(|n| n.is_opposite == opposite).count()
            };
            is_opposite = match header.two_fields {
                true => (count(false) <= count(true)) != difference.is_other,
                false => !header.same_parity,
            };
            for neighbor in neighbors.iter_mut().flatten() {
                if neighbor.is_opposite != is_opposite {
                    scale(neighbor, header, is_opposite, direction);
                }
            }
        }

        let [a, b, c] = neighbors;
        let (mut px, mut py) = match neighbors.iter().flatten().count() {
            0 => (0, 0),
            1 => a.or(c).or(b).map_or((0, 0), |n| (n.x, n.y)),
            _ => median_of(neighbors),
        };
        if !is_field {
            let first = if scope == Scope::Macroblock { -60 } else { -28 };
            // In units of 32, because blocks count here.
            px = pull_back_block(px, x, 2 * self.columns, first);
            py = pull_back_block(py, y + 2 * place.first_row, 2 * place.rows, first);
        }
        if let (Some(a), Some(c)) = (a, c)
            && (!is_field || header.kind == Kind::P)
        {
            let is_far = |n: Neighbor| (px - n.x).abs() + (py - n.y).abs() > 32;
            if is_far(a) || is_far(c) {
                let chosen = if bits.flag() { a } else { c };
                (px, py) = (chosen.x, chosen.y);
            }
        }

        let mut limits = header.range.limit;
        if is_field && header.two_fields {
            limits[1] >>= 1;
        }
        let offset = i32::from(is_opposite && header.parity == 1);
        let factor = if header.quarters { 1 } else { 2 };
        let x = wrap(px + factor * difference.x, limits[0]);
        let y = wrap(py + factor * difference.y - offset, limits[1]) + offset;
        self.set(place, direction, block, scope, to_vector(x, y), is_opposite);
    }

    /// Sets a vector in interlaced frames.
    pub fn predict_in_frame(
        &mut self,
        header: &PictureHeader,
        place: Place,
        block: usize,
        scope: Scope,
        difference: Difference,
        direction: usize,
    ) {
        let index = place.row * self.columns + place.column;
        let is_field = self.macroblocks[index].field_vectors;
        // The vector of a block, or if only the neighbor has them for each field, the
        // mean of both.
        let get = |index: usize, block: usize| {
            let macroblock: &Macroblock = &self.macroblocks[index];
            let vector = |block: usize| {
                let [x, y] = macroblock.vectors[direction][block].map(i32::from);
                Neighbor {
                    x,
                    y,
                    is_opposite: false,
                }
            };
            match macroblock.field_vectors && !is_field {
                true => vector(block).mean(vector(block ^ 2)),
                false => vector(block),
            }
        };
        let is_intra = |index: usize| self.macroblocks[index].intra != 0;
        let both_fields = |index: usize| is_field && self.macroblocks[index].field_vectors;

        let a = match block % 2 {
            1 => Some(get(index, block - 1)),
            _ if place.column == 0 || is_intra(index - 1) => None,
            _ => Some(get(index - 1, block + 1)),
        };
        let (mut b, mut c) = (None, None);
        if block >= 2 && !is_field {
            (b, c) = (Some(get(index, 1)), Some(get(index, 0)));
        } else if let Some(above) = index.checked_sub(self.columns) {
            if !is_intra(above) {
                let from = if both_fields(above) { block } else { block | 2 };
                b = Some(get(above, from));
            }
            if self.columns > 1 {
                let is_last = place.column + 1 == self.columns;
                let at = if is_last { above - 1 } else { above + 1 };
                if !is_intra(at) {
                    let from = match (is_last, both_fields(at)) {
                        (false, true) => block & 2,
                        (false, false) => 2,
                        (true, true) => block | 1,
                        (true, false) => 3,
                    };
                    c = Some(get(at, from));
                }
            }
        }

        let found = [a, b, c];
        let count = found.iter().flatten().count();
        let opposite = found.iter().flatten();
        let opposite = opposite.filter(|n| n.is_to_other_field()).count();
        let (px, py) = if !is_field && self.columns == 1 {
            b.map_or((0, 0), |n| (n.x, n.y))
        } else if count == 0 {
            (0, 0)
        } else if count > 1 && (!is_field || count == 3 && opposite % 3 == 0) {
            median_of(found)
        } else {
            // The first one to the field that most of them point to.
            let is_other = count > 1 && 2 * opposite > count;
            let mut fitting = found
                .iter()
                .flatten()
                .filter(|n| count == 1 || n.is_to_other_field() == is_other);
            fitting.next().map_or((0, 0), |n| (n.x, n.y))
        };
        let x = wrap(px + difference.x, header.range.limit[0]);
        let y = wrap(py + difference.y, header.range.limit[1]);
        self.set(place, direction, block, scope, to_vector(x, y), false);
    }

    /// Predicts one vector for a macroblock in a progressive B picture.
    pub fn predict_b(
        &self,
        header: &PictureHeader,
        is_advanced: bool,
        place: Place,
        difference: Difference,
        direction: usize,
    ) -> Vector {
        let index = place.row * self.columns + place.column;
        let get = |index: usize| {
            let [x, y] = self.macroblocks[index].vectors[direction][0].map(i32::from);
            Neighbor {
                x,
                y,
                is_opposite: false,
            }
        };
        let left = (place.column > 0).then(|| get(index - 1));
        let (mut px, mut py) = match index.checked_sub(self.columns) {
            None => left.map_or((0, 0), |n| (n.x, n.y)),
            Some(above) if self.columns == 1 => {
                let above = get(above);
                (above.x, above.y)
            }
            Some(above) => {
                let is_last = place.column + 1 == self.columns;
                let other = if is_last { above - 1 } else { above + 1 };
                median_of([Some(get(above)), Some(get(other)), left])
            }
        };
        let shift = if is_advanced { 6 } else { 5 };
        let first = 4 - (1 << shift);
        px = pull_back(px, place.column, self.columns, shift, first);
        py = pull_back(py, place.first_row + place.row, place.rows, shift, first);
        let factor = if header.quarters { 1 } else { 2 };
        let limits = header.range.limit;
        to_vector(
            wrap(px + factor * difference.x, limits[0]),
            wrap(py + factor * difference.y, limits[1]),
        )
    }

    /// Keeps vectors that were taken from another picture near this one.
    pub fn pull_back_direct(&self, place: Place, vector: Vector) -> Vector {
        let [x, y] = vector.map(i32::from);
        to_vector(
            pull_back(x, place.column, self.columns, 6, -60),
            pull_back(y, place.first_row + place.row, place.rows, 6, -60),
        )
    }
}

fn pull_back_block(value: i32, position: usize, count: usize, first: i32) -> i32 {
    pull_back(value, position, count, 5, first)
}

/// Changes a vector to one field so that it fits the other field, which is nearer or
/// farther away.
fn scale(vector: &mut Neighbor, header: &PictureHeader, to_opposite: bool, direction: usize) {
    let is_b = header.kind == Kind::B;
    let distance = match is_b {
        true => header.frame.distances[direction],
        false => header.frame.distance,
    }
    .min(3);
    let table = direction ^ usize::from(header.is_second_field);
    let is_backward = is_b && !header.is_second_field && direction == 1;
    let half = u32::from(!header.quarters);
    let factor = match (to_opposite, is_backward) {
        (true, false) => Err(tables::TO_OPPOSITE[table][distance]),
        (false, true) => Err(tables::TO_SAME_BACKWARD[distance]),
        (false, false) => Ok(&tables::TO_SAME[table][distance]),
        (true, true) => Ok(&tables::TO_OPPOSITE_BACKWARD[distance]),
    };
    let (x, y) = (vector.x >> half, vector.y >> half);
    let (x, y) = match factor {
        Err(factor) => ((x * factor) >> 8, (y * factor) >> 8),
        Ok(factors) => {
            let [limit_x, limit_y] = header.range.limit;
            let offset = i32::from(header.parity == 1 && to_opposite);
            (
                scale_far(x, factors, 0).clamp(-limit_x, limit_x - 1),
                scale_far(y, factors, 1).clamp(offset - limit_y / 2, limit_y / 2 - 1 + offset),
            )
        }
    };
    (vector.x, vector.y) = (x << half, y << half);
}

/// Scales a coordinate. The factor for those near 0 is another one than for others,
/// and very long ones stay as they are.
fn scale_far(value: i32, factors: &FieldScale, coordinate: usize) -> i32 {
    let longest = [255, 63][coordinate];
    if value.abs() > longest {
        value
    } else if value.abs() < factors.ends[coordinate] {
        (value * factors.near) >> 8
    } else {
        ((value * factors.far) >> 8) + value.signum() * factors.offsets[coordinate]
    }
}

/// Where a B picture without own vectors looks for them, and where they lead.
#[derive(Debug, Clone, Copy)]
pub(super) struct Direct {
    /// From the picture before and from the one after.
    pub vectors: [Vector; 2],
    pub is_opposite: bool,
}
