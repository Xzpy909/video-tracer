//! Smooths the edges between blocks: intra blocks before they become samples, and
//! all blocks of the finished picture.

use super::headers::{Kind, Structure};
use super::macroblocks::Macroblock;
use super::tables::split;

/// Smooths four values across an edge between intra blocks. `is_odd` is for the row
/// or column, so that rounding goes both ways equally often.
#[inline(always)]
fn smooth([a, b, c, d]: [i32; 4], is_odd: bool) -> [i32; 4] {
    let (first, second) = if is_odd { (3, 4) } else { (4, 3) };
    let outer = a - d;
    let inner = a - d + b - c;
    [
        (8 * a - outer + first) >> 3,
        (8 * b - inner + second) >> 3,
        (8 * c + inner + first) >> 3,
        (8 * d + outer + second) >> 3,
    ]
}

/// Smooths `count` places along an edge, from `at` on. `across` is the distance
/// between values on both sides of it, `along` that between places.
pub(super) fn smooth_edge(
    values: &mut [i16],
    at: usize,
    across: usize,
    along: usize,
    count: usize,
) {
    for i in 0..count {
        let start = at + i * along - 2 * across;
        let places = [0, 1, 2, 3].map(|j| start + j * across);
        let new = smooth(places.map(|place| values[place].into()), i % 2 != 0);
        for (place, value) in places.into_iter().zip(new) {
            values[place] = value as i16;
        }
    }
}

/// How uneven four samples are.
#[inline(always)]
fn step([a, b, c, d]: [i32; 4]) -> i32 {
    (2 * (a - d) - 5 * (b - c) + 4) >> 3
}

/// Changes the samples next to an edge. Returns whether it is one to filter.
#[inline(always)]
fn filter_line(samples: &mut [u8], at: usize, across: usize, quantizer: i32) -> bool {
    let start = at - 4 * across;
    let s: [i32; 8] = std::array::from_fn(|i| samples[start + i * across].into());
    let middle = step([s[2], s[3], s[4], s[5]]);
    let size = middle.abs();
    if size >= quantizer {
        return false;
    }
    let sides = step([s[0], s[1], s[2], s[3]])
        .abs()
        .min(step([s[4], s[5], s[6], s[7]]).abs());
    let difference = s[3] - s[4];
    let most = difference.abs() >> 1;
    if sides >= size || most == 0 {
        return false;
    }
    // It has to make the difference smaller.
    if (middle < 0) == (difference >= 0) {
        let change = ((5 * (size - sides)) >> 3).min(most) * difference.signum();
        samples[at - across] = (s[3] - change) as u8;
        samples[at] = (s[4] + change) as u8;
    }
    true
}

/// Filters an edge from `at` on, always four places together. The third of them
/// decides.
fn filter_edge(
    samples: &mut [u8],
    at: usize,
    across: usize,
    along: usize,
    count: usize,
    quantizer: i32,
) {
    for at in (0..count).step_by(4).map(|i| at + i * along) {
        if filter_line(samples, at + 2 * along, across, quantizer) {
            for i in [0, 1, 3] {
                filter_line(samples, at + i * along, across, quantizer);
            }
        }
    }
}

/// A plane of a slice, where a field has only each second row.
pub(super) struct Lines<'a> {
    pub samples: &'a mut [u8],
    pub stride: usize,
}

impl Lines<'_> {
    /// Filters below or above an edge that goes from left to right.
    fn horizontal(&mut self, x: usize, y: usize, count: usize, quantizer: i32) {
        let at = y * self.stride + x;
        filter_edge(self.samples, at, self.stride, 1, count, quantizer);
    }

    /// The same for only the rows of one field.
    fn horizontal_in_field(&mut self, x: usize, y: usize, count: usize, quantizer: i32) {
        let at = y * self.stride + x;
        filter_edge(self.samples, at, 2 * self.stride, 1, count, quantizer);
    }

    fn vertical(&mut self, x: usize, y: usize, count: usize, quantizer: i32) {
        let at = y * self.stride + x;
        filter_edge(self.samples, at, 1, self.stride, count, quantizer);
    }

    fn vertical_in_field(&mut self, x: usize, y: usize, count: usize, quantizer: i32) {
        let at = y * self.stride + x;
        filter_edge(self.samples, at, 1, 2 * self.stride, count, quantizer);
    }
}

/// The part of a picture that is filtered on its own.
pub(super) struct Filter<'a> {
    pub planes: [Lines<'a>; 3],
    pub macroblocks: &'a [Macroblock],
    pub columns: usize,
    pub kind: Kind,
    pub structure: Structure,
    pub quantizer: i32,
}

/// Where the blocks of a macroblock are: the plane, x and y.
const PLACES: [(usize, usize, usize); 6] = [
    (0, 0, 0),
    (0, 8, 0),
    (0, 0, 8),
    (0, 8, 8),
    (1, 0, 0),
    (2, 0, 0),
];

fn has_vertical_split(way: u8) -> bool {
    matches!(way, split::COLUMNS | split::QUARTERS)
}

fn has_horizontal_split(way: u8) -> bool {
    matches!(way, split::ROWS | split::QUARTERS)
}

impl Filter<'_> {
    /// Filters all horizontal edges, and then all vertical ones.
    pub fn run(&mut self) {
        type Way<'a> = fn(&mut Filter<'a>, usize, usize);
        let [horizontal, vertical]: [Way; 2] = match (self.structure, self.kind) {
            (Structure::Interlaced, Kind::I | Kind::BI) => {
                [Self::horizontal_intra_frame, Self::vertical_intra_frame]
            }
            (Structure::Interlaced, _) => [Self::horizontal_frame, Self::vertical_frame],
            (_, Kind::I | Kind::BI) | (Structure::Progressive, Kind::B) => {
                [Self::horizontal_intra, Self::vertical_intra]
            }
            (_, Kind::P) => [Self::horizontal_p, Self::vertical_p],
            (Structure::Fields, Kind::B) => [Self::horizontal_b_field, Self::vertical_b_field],
        };
        for filter in [horizontal, vertical] {
            for i in 0..self.macroblocks.len() {
                filter(self, i % self.columns, i / self.columns);
            }
        }
    }

    fn rows(&self) -> usize {
        self.macroblocks.len() / self.columns
    }

    /// Whether blocks of this number touch the next macroblock on the right, and
    /// there is none.
    fn is_at_right(&self, column: usize, block: usize) -> bool {
        column + 1 == self.columns && !matches!(block, 0 | 2)
    }

    fn is_at_bottom(&self, row: usize, block: usize) -> bool {
        row + 1 == self.rows() && block >= 2
    }

    // Pictures where all edges are treated alike.

    fn horizontal_intra(&mut self, column: usize, row: usize) {
        for (block, y) in [(0, 16 * row), (0, 16 * row + 8), (4, 8 * row), (5, 8 * row)] {
            if y > 0 {
                let (plane, size) = (PLACES[block].0, if block == 0 { 16 } else { 8 });
                self.planes[plane].horizontal(column * size, y, size, self.quantizer);
            }
        }
    }

    fn vertical_intra(&mut self, column: usize, row: usize) {
        let x = 16 * column;
        for (block, x) in [(0, x), (0, x + 8), (4, x / 2), (5, x / 2)] {
            if x > 0 {
                let (plane, size) = (PLACES[block].0, if block == 0 { 16 } else { 8 });
                self.planes[plane].vertical(x, row * size, size, self.quantizer);
            }
        }
    }

    fn horizontal_intra_frame(&mut self, column: usize, row: usize) {
        let has_field_transform = self.macroblocks[row * self.columns + column].field_transform;
        for (block, y) in [(0, 16 * row), (0, 16 * row + 8), (4, 8 * row), (5, 8 * row)] {
            if y == 0 || y % 16 == 8 && block == 0 && has_field_transform {
                continue;
            }
            let (plane, size) = (PLACES[block].0, if block == 0 { 16 } else { 8 });
            for y in [y, y + 1] {
                self.planes[plane].horizontal_in_field(column * size, y, size, self.quantizer);
            }
        }
    }

    fn vertical_intra_frame(&mut self, column: usize, row: usize) {
        let x = 16 * column;
        for (block, x) in [(0, x), (0, x + 8), (4, x / 2), (5, x / 2)] {
            if x > 0 {
                let (plane, size) = (PLACES[block].0, if block == 0 { 16 } else { 8 });
                for y in [row * size, row * size + 1] {
                    self.planes[plane].vertical_in_field(x, y, size / 2, self.quantizer);
                }
            }
        }
    }

    // Progressive P pictures and P fields. Edges are filtered where vectors differ or
    // there are coefficients.

    /// Whether two blocks are predicted in a different way, or not at all.
    fn differs(&self, a: (usize, usize), b: (usize, usize)) -> bool {
        let [(first, i), (second, j)] = [a, b].map(|(at, block)| (&self.macroblocks[at], block));
        let motion = |macroblock: &Macroblock, block: usize| match block {
            0..4 => (
                macroblock.vectors[0][block],
                macroblock.opposite[0] >> block & 1 != 0,
            ),
            _ => (macroblock.chroma_vector, macroblock.is_chroma_opposite),
        };
        (first.intra >> i | second.intra >> j) & 1 != 0 || motion(first, i) != motion(second, j)
    }

    /// The quarters of a block that have coefficients. The first one is bit 3.
    fn quarters(&self, (at, block): (usize, usize)) -> u32 {
        self.macroblocks[at].coded >> (4 * block) & 15
    }

    fn horizontal_p(&mut self, column: usize, row: usize) {
        let at = row * self.columns + column;
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, y) = (size * column + x, size * row + y);
            let here = (at, block);
            let coded = self.quarters(here);
            if !self.is_at_bottom(row, block) {
                let below = match block {
                    0 | 1 => (at, block + 2),
                    2 | 3 => (at + self.columns, block - 2),
                    _ => (at + self.columns, block),
                };
                let parts = match self.differs(here, below) {
                    true => 3,
                    false => (coded | self.quarters(below) >> 2) & 3,
                };
                self.horizontal_parts(plane, x, y + 8, parts);
            }
            if has_horizontal_split(self.macroblocks[at].splits[block]) {
                self.horizontal_parts(plane, x, y + 4, (coded | coded >> 2) & 3);
            }
        }
    }

    /// Filters halves of an edge: bit 1 is for the left one, bit 0 for the right one.
    fn horizontal_parts(&mut self, plane: usize, x: usize, y: usize, parts: u32) {
        // The order makes no difference, because they do not touch.
        for (bit, x) in [(2, x), (1, x + 4)] {
            if parts & bit != 0 {
                self.planes[plane].horizontal(x, y, 4, self.quantizer);
            }
        }
    }

    fn vertical_p(&mut self, column: usize, row: usize) {
        let at = row * self.columns + column;
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, y) = (size * column + x, size * row + y);
            let here = (at, block);
            let coded = self.quarters(here);
            if !self.is_at_right(column, block) {
                let right = match block {
                    0 | 2 => (at, block + 1),
                    1 | 3 => (at + 1, block - 1),
                    _ => (at + 1, block),
                };
                let parts = match self.differs(here, right) {
                    true => 5,
                    false => (coded | self.quarters(right) >> 1) & 5,
                };
                self.vertical_parts(plane, x + 8, y, parts);
            }
            if has_vertical_split(self.macroblocks[at].splits[block]) {
                self.vertical_parts(plane, x + 4, y, (coded | coded >> 1) & 5);
            }
        }
    }

    /// Filters halves of an edge: bit 2 is for the upper one, bit 0 for the lower one.
    fn vertical_parts(&mut self, plane: usize, x: usize, y: usize, parts: u32) {
        for (bit, y) in [(4, y), (1, y + 4)] {
            if parts & bit != 0 {
                self.planes[plane].vertical(x, y, 4, self.quantizer);
            }
        }
    }

    // B fields: all edges of blocks, and those inside where there are coefficients.

    fn horizontal_b_field(&mut self, column: usize, row: usize) {
        let at = row * self.columns + column;
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, y) = (size * column + x, size * row + y);
            if !self.is_at_bottom(row, block) {
                self.horizontal_parts(plane, x, y + 8, 3);
            }
            if has_horizontal_split(self.macroblocks[at].splits[block]) {
                let coded = self.quarters((at, block));
                self.horizontal_parts(plane, x, y + 4, (coded | coded >> 2) & 3);
            }
        }
    }

    fn vertical_b_field(&mut self, column: usize, row: usize) {
        let at = row * self.columns + column;
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, y) = (size * column + x, size * row + y);
            if !self.is_at_right(column, block) {
                self.vertical_parts(plane, x + 8, y, 5);
            }
            if has_vertical_split(self.macroblocks[at].splits[block]) {
                let coded = self.quarters((at, block));
                self.vertical_parts(plane, x + 4, y, (coded | coded >> 1) & 5);
            }
        }
    }

    // P and B frames that are interlaced: the rows of each field are filtered apart.

    fn horizontal_frame(&mut self, column: usize, row: usize) {
        let macroblock = &self.macroblocks[row * self.columns + column];
        let (splits, has_field_transform) = (macroblock.splits, macroblock.field_transform);
        let (is_first, is_last) = (row == 0, row + 1 == self.rows());
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, top) = (size * column + x, size * row);
            let is_split = has_horizontal_split(splits[block]);
            let mut filter =
                |y: usize| self.planes[plane].horizontal_in_field(x, top + y, 8, self.quantizer);
            if block < 4 && has_field_transform {
                let parity = block / 2;
                if is_split {
                    filter(8 + parity);
                }
                if !is_last {
                    filter(16 + parity);
                }
                continue;
            }
            if block >= 2 && is_last {
                continue;
            }
            // Four rows of a field do not fit above the split in the first row of
            // macroblocks.
            let has_room = !is_first || matches!(block, 2 | 3);
            if is_split && has_room {
                filter(y + 4);
                filter(y + 5);
            }
            filter(y + 8);
            filter(y + 9);
        }
    }

    fn vertical_frame(&mut self, column: usize, row: usize) {
        let macroblock = &self.macroblocks[row * self.columns + column];
        let (splits, has_field_transform) = (macroblock.splits, macroblock.field_transform);
        for (block, (plane, x, y)) in PLACES.into_iter().enumerate() {
            let size = if block < 4 { 16 } else { 8 };
            let (x, y) = (size * column + x, size * row + y);
            let is_split = has_vertical_split(splits[block]);
            let has_next = !self.is_at_right(column, block);
            let edges = [(is_split, x + 4), (has_next, x + 8)];
            for (_, x) in edges.into_iter().filter(|edge| edge.0) {
                let plane = &mut self.planes[plane];
                if block < 4 && has_field_transform {
                    let y = size * row + block / 2;
                    plane.vertical_in_field(x, y, 8, self.quantizer);
                } else {
                    plane.vertical_in_field(x, y, 4, self.quantizer);
                    plane.vertical_in_field(x, y + 1, 4, self.quantizer);
                }
            }
        }
    }
}
