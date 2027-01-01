//! The three filters of AVS2: one for the edges of blocks, sample adaptive offsets, and the
//! adaptive loop filter.

use super::block::{Canvas, Kind, Split, Unit, chroma_quantizer};
use super::motion::{Motion, NOTHING};
use super::offsets::Offset;
use crate::parallel::for_each;
use crate::picture::{Plane, Sample};

/// Coefficients of the adaptive loop filter: for the neighbours, and the sample itself.
pub type Factors = [i32; 9];

/// What the picture header says about the filters.
#[derive(Debug, Clone)]
pub struct Settings {
    /// What is added to the quantizer before the strength of the first filter is looked up, if
    /// there is one.
    pub edges: Option<[i32; 2]>,
    /// For luma one for each of 16 parts of the picture, and one for Cb and Cr.
    pub luma: Option<Box<[Factors; 16]>>,
    pub chroma: [Option<Factors>; 2],
    /// Whether edges stay as they are where nothing moves apart. B pictures do not have this.
    pub skips_still_edges: bool,
    pub has_inter_strips: bool,
    /// Whether the filters go on over the edges of slices.
    pub crosses_slices: bool,
    pub chroma_quantizers: [i32; 2],
    pub tree_size: u32,
    pub bits: u32,
}

/// The differences between samples at an edge up to which it is filtered, and those up to
/// which the samples on a side are flat.
#[rustfmt::skip]
const EDGE_LIMITS: [u8; 64] = [
    0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 16,
    18, 20, 22, 24, 26, 28, 30, 33, 33, 35, 35, 36, 37, 37, 39, 39, 42, 44, 46, 48, 50, 52, 53, 54,
    55, 56, 57, 58, 59, 60, 61, 62, 63, 64,
];
#[rustfmt::skip]
const FLAT_LIMITS: [u8; 64] = [
    0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6,
    6, 7, 7, 7, 8, 8, 8, 9, 9, 10, 10, 11, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 23,
    24, 24, 25, 25, 26, 27,
];

/// What the filters do in one of the largest blocks.
#[derive(Debug, Clone, Copy)]
pub struct Tree {
    pub offsets: [Offset; 3],
    pub is_filtered: [bool; 3],
}

pub const NO_FILTERS: Tree = Tree {
    offsets: [Offset::Off; 3],
    is_filtered: [false; 3],
};

/// What the first filter has to know about the blocks.
struct Map<'a> {
    settings: &'a Settings,
    units: &'a [Unit],
    motion: &'a [Motion],
    columns: usize,
    rows: usize,
    /// For each unit its left and its upper edge.
    edges: Vec<[Edge; 2]>,
}

/// Whether an edge is filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Not,
    /// It is only an edge of transforms of luma.
    Luma,
    All,
}

/// Runs all filters.
pub fn filter<S: Sample + Send + Sync>(
    canvas: &mut Canvas<S>,
    settings: &Settings,
    threads: usize,
) {
    let plane = &canvas.picture.planes[0];
    let (columns, rows) = (plane.width / 8, plane.height / 8);
    let mut map = Map {
        settings,
        units: &canvas.units,
        motion: &canvas.motion,
        columns,
        rows,
        edges: Vec::new(),
    };
    let size = 1 << (settings.tree_size - 3);
    let tree_columns = columns.div_ceil(size);
    let is_joined = |tree: usize| {
        let (x, y) = (tree % tree_columns * size, tree / tree_columns * size);
        y > 0 && map.is_joined(x, y)
    };
    let trees = Trees {
        trees: &canvas.trees,
        columns: tree_columns,
        size: settings.tree_size,
        bits: settings.bits,
        is_joined: (0..canvas.trees.len()).map(is_joined).collect(),
        always_moves_up: false,
        luma: settings.luma.as_deref(),
        chroma: settings.chroma,
    };
    if settings.edges.is_some() {
        map.find_edges();
    }
    let planes = canvas.picture.planes.iter_mut().enumerate().collect();
    for_each(
        threads,
        planes,
        |(number, plane): (usize, &mut Plane<S>)| {
            if settings.edges.is_some() {
                map.smooth_edges(plane, number);
            }
            trees.filter(plane, number);
        },
    );
}

impl Map<'_> {
    /// Finds all edges of blocks and of their parts.
    fn find_edges(&mut self) {
        // Strips in intra blocks only count as such if there are others too.
        let has_strips = self.settings.has_inter_strips;
        self.edges = vec![[Edge::Not; 2]; self.columns * self.rows];
        for y in 0..self.rows {
            for x in 0..self.columns {
                let unit = self.units[y * self.columns + x];
                let size = 1 << (unit.size - 3);
                // Blocks are always at a multiple of their size.
                if unit.slice == 0 || x % size != 0 || y % size != 0 {
                    continue;
                }
                let mut set = |is_row: bool, quarter: usize, edge: Edge| {
                    self.set_edge((x, y), size, is_row, quarter, edge);
                };
                set(false, 0, Edge::All);
                set(true, 0, Edge::All);
                if size == 1 {
                    continue;
                }
                let middle: &[usize] = if size == 2 { &[2] } else { &[1, 2, 3] };
                match unit.kind {
                    Kind::Rows => set(true, 2, Edge::All),
                    Kind::Columns => set(false, 2, Edge::All),
                    Kind::RowsTop if size > 2 => set(true, 1, Edge::All),
                    Kind::RowsBottom if size > 2 => set(true, 3, Edge::All),
                    Kind::ColumnsLeft if size > 2 => set(false, 1, Edge::All),
                    Kind::ColumnsRight if size > 2 => set(false, 3, Edge::All),
                    Kind::IntraRows => middle.iter().for_each(|&at| set(true, at, Edge::Luma)),
                    Kind::IntraColumns => middle.iter().for_each(|&at| set(false, at, Edge::Luma)),
                    _ => {}
                }
                if unit.pattern == 0 {
                    continue;
                }
                match unit.split {
                    Split::None => {}
                    Split::Rows if has_strips => {
                        middle.iter().for_each(|&at| set(true, at, Edge::Luma));
                    }
                    Split::Columns if has_strips => {
                        middle.iter().for_each(|&at| set(false, at, Edge::Luma));
                    }
                    _ => {
                        set(false, 2, Edge::Luma);
                        set(true, 2, Edge::Luma);
                    }
                }
            }
        }
    }

    /// Marks an edge in a block, if nothing is there yet.
    fn set_edge(
        &mut self,
        (x, y): (usize, usize),
        size: usize,
        is_row: bool,
        quarter: usize,
        edge: Edge,
    ) {
        let distance = size * quarter / 4;
        let (x, y) = if is_row {
            (x, y + distance)
        } else {
            (x + distance, y)
        };
        let (step, other) = if is_row {
            (1, self.columns)
        } else {
            (self.columns, 1)
        };
        let at = y * self.columns + x;
        if (if is_row { y } else { x }) == 0 {
            return;
        }
        let (slice, before) = (self.units[at].slice, self.units[at - other].slice);
        if before == 0 || (slice != before && !self.settings.crosses_slices) {
            return;
        }
        for edges in self.edges[at..].iter_mut().step_by(step).take(size) {
            if edges[usize::from(is_row)] != Edge::Not {
                break;
            }
            edges[usize::from(is_row)] = edge;
        }
    }

    /// Filters the edges of blocks: first all between columns, and then all between rows.
    fn smooth_edges<S: Sample + Send + Sync>(&self, plane: &mut Plane<S>, number: usize) {
        for is_row in [false, true] {
            for y in 0..self.rows {
                for x in 0..self.columns {
                    let is_even = (if is_row { y } else { x }) % 2 == 0;
                    match self.edges[y * self.columns + x][usize::from(is_row)] {
                        Edge::All if number == 0 || is_even => {}
                        Edge::Luma if number == 0 => {}
                        _ => continue,
                    }
                    self.smooth_edge(plane, number, (x, y), is_row);
                }
            }
        }
    }

    fn smooth_edge<S: Sample + Send + Sync>(
        &self,
        plane: &mut Plane<S>,
        number: usize,
        (x, y): (usize, usize),
        is_row: bool,
    ) {
        let at = y * self.columns + x;
        let before = at - if is_row { self.columns } else { 1 };
        let (unit, other) = (&self.units[at], &self.units[before]);
        // Both halves of the edge.
        let can_skip = self.settings.skips_still_edges && unit.pattern == 0 && other.pattern == 0;
        let is_smoothed = [0, 1].map(|half| {
            let (x, y) = if is_row {
                (2 * x + half, 2 * y)
            } else {
                (2 * x, 2 * y + half)
            };
            let at = y * 2 * self.columns + x;
            let before = at - if is_row { 2 * self.columns } else { 1 };
            !(can_skip && is_same(&self.motion[at], &self.motion[before]))
        });
        if is_smoothed == [false; 2] {
            return;
        }
        let bits = self.settings.bits;
        let more = 8 * (bits as i32 - 8);
        let mut quantizer = (i32::from(unit.quantizer) + i32::from(other.quantizer) + 1) >> 1;
        if number > 0 {
            let difference = self.settings.chroma_quantizers[0];
            quantizer = chroma_quantizer(quantizer, difference, bits).into();
        }
        let offsets = self.settings.edges.unwrap_or_default();
        let index = |offset: i32| (quantizer - more + offset).clamp(0, 63) as usize;
        let edge_limit = i32::from(EDGE_LIMITS[index(offsets[0])]) << (bits - 8);
        let flat_limit = i32::from(FLAT_LIMITS[index(offsets[1])]) << (bits - 8);
        let size = if number == 0 { 8 } else { 4 };
        let stride = plane.width;
        let start = y * size * stride + x * size;
        let (along, across) = if is_row { (1, stride) } else { (stride, 1) };
        for (half, _) in is_smoothed.iter().enumerate().filter(|(_, is)| **is) {
            for step in half * size / 2..(half + 1) * size / 2 {
                let first = start + step * along - 3 * across;
                smooth(
                    &mut plane.samples[first..],
                    across,
                    (edge_limit, flat_limit),
                    number > 0,
                );
            }
        }
    }

    /// Whether the unit at a place and the one above it are in the same slice, or filters do
    /// not care.
    fn is_joined(&self, x: usize, y: usize) -> bool {
        let at = y * self.columns + x;
        self.settings.crosses_slices || self.units[at].slice == self.units[at - self.columns].slice
    }
}

/// What the second and the third filter have to know, for AVS2 and AVS3.
pub struct Trees<'a> {
    pub trees: &'a [Tree],
    /// How many of them there are in a row.
    pub columns: usize,
    /// The logarithm of their size.
    pub size: u32,
    pub bits: u32,
    /// For each one whether it and the one above are filtered together.
    pub is_joined: Vec<bool>,
    /// Whether offsets belong to a part of the picture a bit further up even where trees are not
    /// filtered together.
    pub always_moves_up: bool,
    pub luma: Option<&'a [Factors; 16]>,
    pub chroma: [Option<Factors>; 2],
}

impl Trees<'_> {
    /// Runs both filters.
    pub fn filter<S: Sample + Send + Sync>(&self, plane: &mut Plane<S>, number: usize) {
        let has_offsets = |tree: &Tree| tree.offsets[number] != Offset::Off;
        if self.trees.iter().any(has_offsets) {
            self.add_offsets(plane, number);
        }
        if self.trees.iter().any(|tree| tree.is_filtered[number]) {
            self.filter_samples(plane, number);
        }
    }

    /// Whether the tree below one is filtered together with it.
    fn is_joined_below(&self, tree: usize) -> bool {
        let below = self.is_joined.get(tree + self.columns);
        below.copied().unwrap_or(false)
    }

    /// Adds sample adaptive offsets.
    fn add_offsets<S: Sample + Send + Sync>(&self, plane: &mut Plane<S>, number: usize) {
        let size = 1usize << self.size >> usize::from(number > 0);
        let limit = (1 << self.bits) - 1;
        let source = plane.samples.clone();
        for (index, tree) in self.trees.iter().enumerate() {
            let offset = tree.offsets[number];
            if offset == Offset::Off {
                continue;
            }
            let (column, row) = (index % self.columns, index / self.columns);
            let (has_top, has_next) = match self.always_moves_up {
                true => (row > 0, index + self.columns < self.trees.len()),
                false => (self.is_joined[index], self.is_joined_below(index)),
            };
            // Then the two rows at the edge of a slice are left out.
            let edge = (has_top && !self.is_joined[index]).then_some(row * size);
            // They belong to a part of the picture that is a bit up and to the left.
            let left = (column * size).saturating_sub(4);
            let right = match (column + 1) * size {
                end if end >= plane.width => plane.width,
                end => end - 4,
            };
            let top = row * size - if has_top { 4 } else { 0 };
            let bottom = ((row + 1) * size).min(plane.height) - if has_next { 4 } else { 0 };
            let change = |sample: S, offset: i8| {
                let value = i32::from(sample.to_word()) + i32::from(offset);
                S::from_word(value.clamp(0, limit) as u16)
            };
            let stride = plane.width;
            match offset {
                Offset::Off => {}
                Offset::Band { starts, offsets } => {
                    let mut bands = [0i8; 32];
                    for (pair, start) in offsets.as_chunks::<2>().0.iter().zip(starts) {
                        bands[usize::from(start)] = pair[0];
                        bands[usize::from(start + 1) % 32] = pair[1];
                    }
                    for row in plane.samples[top * stride..bottom * stride].chunks_mut(stride) {
                        for sample in &mut row[left..right] {
                            let band = sample.to_word() >> (self.bits - 5);
                            *sample = change(*sample, bands[usize::from(band) % 32]);
                        }
                    }
                }
                Offset::Edge { direction, offsets } => {
                    let (x, y) = [(-1, 0), (0, -1), (-1, -1), (1, -1)][usize::from(direction)];
                    let (mut left, mut right) = (left, right);
                    if x != 0 {
                        left = left.max(1);
                        right = right.min(stride - 1);
                    }
                    let (mut top, mut bottom) = (top, bottom);
                    if y != 0 {
                        top += usize::from(!has_top);
                        bottom -= usize::from(!has_next);
                    }
                    let [a, b, c, d] = offsets;
                    let offsets = [a, b, 0, c, d];
                    let across = y * stride as isize + x;
                    for row in top..bottom {
                        if y != 0 && edge.is_some_and(|edge| row == edge || row + 1 == edge) {
                            continue;
                        }
                        let start = row * stride + left;
                        let count = right.saturating_sub(left);
                        let target = &mut plane.samples[start..][..count];
                        let middle = &source[start..][..count];
                        let one = &source[start.wrapping_add_signed(across)..][..count];
                        let other = &source[start.wrapping_add_signed(-across)..][..count];
                        let sides = middle.iter().zip(one.iter().zip(other));
                        for (target, (&sample, (&one, &other))) in target.iter_mut().zip(sides) {
                            let compare = |other: S| {
                                let (sample, other) = (sample.to_word(), other.to_word());
                                i8::from(sample > other) - i8::from(sample < other)
                            };
                            let kind = compare(one) + compare(other) + 2;
                            *target = change(sample, offsets[kind as usize]);
                        }
                    }
                }
            }
        }
    }

    /// Runs the adaptive loop filter.
    fn filter_samples<S: Sample + Send + Sync>(&self, plane: &mut Plane<S>, number: usize) {
        let (tree_columns, tree_rows) = (self.columns, self.trees.len() / self.columns);
        let size = 1usize << self.size >> usize::from(number > 0);
        let limit = (1 << self.bits) - 1;
        // A copy with the same samples again at both ends of each row.
        let stride = plane.width + 6;
        let mut source = Vec::with_capacity(stride * plane.height);
        for row in plane.samples.chunks_exact(plane.width) {
            source.extend([row[0]; 3]);
            source.extend(row);
            source.extend([row[row.len() - 1]; 3]);
        }
        for (index, tree) in self.trees.iter().enumerate() {
            if !tree.is_filtered[number] {
                continue;
            }
            let (column, row) = (index % tree_columns, index / tree_columns);
            let factors = match (number, self.luma) {
                (0, Some(luma)) => {
                    let part = |at: usize, count: usize| match (count + 1) / 4 {
                        0 => 3,
                        size => (at / size).min(3),
                    };
                    let part = 4 * part(row, tree_rows) + part(column, tree_columns);
                    luma[usize::from(PARTS[part])]
                }
                (0, None) => continue,
                _ => match self.chroma[number - 1] {
                    Some(factors) => factors,
                    None => continue,
                },
            };
            let has_top = self.is_joined[index];
            let has_next = row + 1 < tree_rows;
            let top = row * size - if has_top { 4 } else { 0 };
            let bottom = ((row + 1) * size).min(plane.height) - if has_next { 4 } else { 0 };
            let (left, right) = (column * size, ((column + 1) * size).min(plane.width));
            let width = right - left;
            for y in top..bottom {
                // Rows beyond the part are not used.
                let row = |distance: isize| {
                    let y = (y as isize + distance).clamp(top as isize, bottom as isize - 1);
                    &source[y as usize * stride + left..][..width + 6]
                };
                let rows = [-3, -2, -1, 0, 1, 2, 3].map(row);
                let target = &mut plane.samples[y * plane.width + left..][..width];
                filter_row(target, rows, &factors, limit);
                // In the corners there are others instead of some samples outside.
                for (x, step) in [(0, -1isize), (width - 1, 1)] {
                    let own = i32::from(rows[3][x + 3].to_word());
                    let outside = i32::from(rows[3][(x + 3).wrapping_add_signed(step)].to_word());
                    let factor = match (y == top, y + 1 == bottom) {
                        (true, _) => factors[if step < 0 { 2 } else { 4 }],
                        (_, true) => factors[if step < 0 { 4 } else { 2 }],
                        _ => continue,
                    };
                    let sum = weigh(&rows, x, &factors) + factor * (own - outside);
                    target[x] = S::from_word((sum >> 6).clamp(0, limit) as u16);
                }
            }
        }
    }
}

/// The number of each sixteenth of the picture for the adaptive loop filter.
const PARTS: [u8; 16] = [0, 1, 4, 5, 15, 2, 3, 6, 14, 11, 10, 7, 13, 12, 9, 8];

/// Whether two blocks have nearly the same motion.
fn is_same(one: &Motion, other: &Motion) -> bool {
    let ([one_vector, _], [other_vector, _]) = (one.vectors, other.vectors);
    let is_near = |a: i16, b: i16| (i32::from(a) - i32::from(b)).abs() < 4;
    one.sources[0] != NOTHING
        && one.sources[0] == other.sources[0]
        && is_near(one_vector.x, other_vector.x)
        && is_near(one_vector.y, other_vector.y)
}

/// Smooths three samples on both sides of an edge.
#[inline(always)]
fn smooth<S: Sample + Send + Sync>(
    samples: &mut [S],
    step: usize,
    (edge_limit, flat_limit): (i32, i32),
    is_chroma: bool,
) {
    let [l2, l1, l0, r0, r1, r2] =
        [0, 1, 2, 3, 4, 5].map(|at| i32::from(samples[at * step].to_word()));
    let difference = (r0 - l0).abs();
    if difference <= 1 || difference >= edge_limit {
        return;
    }
    let is_flat = |a: i32, b: i32| i32::from((a - b).abs() < flat_limit);
    let left = 2 * is_flat(l1, l0) + is_flat(l2, l0);
    let right = 2 * is_flat(r0, r1) + is_flat(r0, r2);
    let is_even = i32::from(r1 == r0 && l0 == l1);
    let strength = match left + right {
        6 => 3 + is_even,
        5 => 2 + is_even,
        4 => 1 + i32::from(left == 2),
        3 => is_flat(l1, r1),
        _ => 0,
    };
    let strength = strength - i32::from(is_chroma && strength > 0);
    let new = match strength {
        4 => [
            (4 * l0 + 3 * l2 + r0 + 4) >> 3,
            (7 * l0 + 6 * l2 + 3 * r0 + 8) >> 4,
            (9 * l0 + 9 * l2 + 8 * r0 + 6 * r2 + 16) >> 5,
            (9 * r0 + 9 * r2 + 8 * l0 + 6 * l2 + 16) >> 5,
            (7 * r0 + 6 * r2 + 3 * l0 + 8) >> 4,
            (4 * r0 + 3 * r2 + l0 + 4) >> 3,
        ],
        3 => [
            l2,
            (3 * l2 + 8 * l1 + 4 * l0 + r0 + 8) >> 4,
            (l2 + 4 * l1 + 6 * l0 + 4 * r0 + r1 + 8) >> 4,
            (l1 + 4 * l0 + 6 * r0 + 4 * r1 + r2 + 8) >> 4,
            (3 * r2 + 8 * r1 + 4 * r0 + l0 + 8) >> 4,
            r2,
        ],
        2 => [
            l2,
            l1,
            (3 * l1 + 10 * l0 + 3 * r0 + 8) >> 4,
            (3 * l0 + 10 * r0 + 3 * r1 + 8) >> 4,
            r1,
            r2,
        ],
        1 => [
            l2,
            l1,
            (3 * l0 + r0 + 2) >> 2,
            (3 * r0 + l0 + 2) >> 2,
            r1,
            r2,
        ],
        _ => return,
    };
    for (at, value) in new.into_iter().enumerate() {
        samples[at * step] = S::from_word(value as u16);
    }
}

/// Adds up the samples around one. `x` counts from the fourth sample of the rows.
#[inline(always)]
fn weigh<S: Sample + Send + Sync>(rows: &[&[S]; 7], x: usize, factors: &Factors) -> i32 {
    let at = |row: usize, x: usize| i32::from(rows[row][x].to_word());
    factors[0] * (at(0, x + 3) + at(6, x + 3))
        + factors[1] * (at(1, x + 3) + at(5, x + 3))
        + factors[2] * (at(4, x + 4) + at(2, x + 2))
        + factors[3] * (at(4, x + 3) + at(2, x + 3))
        + factors[4] * (at(4, x + 2) + at(2, x + 4))
        + factors[5] * (at(3, x + 6) + at(3, x))
        + factors[6] * (at(3, x + 5) + at(3, x + 1))
        + factors[7] * (at(3, x + 4) + at(3, x + 2))
        + factors[8] * at(3, x + 3)
        + 32
}

fn filter_row<S: Sample + Send + Sync>(
    target: &mut [S],
    rows: [&[S]; 7],
    factors: &Factors,
    limit: i32,
) {
    // This way the compiler knows that all rows are long enough.
    let length = target.len() + 6;
    let rows = rows.map(|row| &row[..length]);
    for (x, target) in target.iter_mut().enumerate() {
        *target = S::from_word((weigh(&rows, x, factors) >> 6).clamp(0, limit) as u16);
    }
}
