//! The filter of AVS3 for the edges of blocks. The two filters after it are those of AVS2.

use super::block::{Canvas, TOP_SHIFT};
use crate::avs2::block::chroma_quantizer;
use crate::avs2::filter::{Factors, Trees};
use crate::parallel::for_each;
use crate::picture::{Plane, Sample};

/// What the picture header says about the filters.
#[derive(Debug, Clone)]
pub struct Settings {
    /// What is added to the quantizer before the strength of the first filter is looked up, if
    /// there is one.
    pub edges: Option<[i32; 2]>,
    /// For luma one for each of 16 parts of the picture, and one for Cb and Cr.
    pub luma: Option<Box<[Factors; 16]>>,
    pub chroma: [Option<Factors>; 2],
    /// Whether the filters go on over the edges of patches.
    pub crosses_patches: bool,
    pub chroma_quantizers: [i32; 2],
    pub tree_size: u32,
    pub bits: u32,
}

/// The differences between samples at an edge up to which the filter is strongest, and those up
/// to which the samples on a side are flat.
#[rustfmt::skip]
const EDGE_LIMITS: [u8; 64] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 4,
    4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10, 10, 11, 12, 13, 15, 16, 17, 19, 21, 23, 25, 27, 29, 32, 35,
    38, 41, 45, 49, 54, 59,
];
#[rustfmt::skip]
const FLAT_LIMITS: [u8; 64] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3,
    4, 4, 5, 5, 5, 6, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 23,
    24, 24, 25, 25, 26, 27,
];

/// Runs all filters.
pub fn filter<S: Sample + Send + Sync>(
    canvas: &mut Canvas<S>,
    settings: &Settings,
    threads: usize,
) {
    let columns = canvas.map.columns.div_ceil(1 << (settings.tree_size - 2));
    let patches = &canvas.patches;
    let is_joined = |tree: usize| {
        tree >= columns && (settings.crosses_patches || patches[tree] == patches[tree - columns])
    };
    let trees = Trees {
        trees: &canvas.trees,
        columns,
        size: settings.tree_size,
        bits: settings.bits,
        is_joined: (0..canvas.trees.len()).map(is_joined).collect(),
        always_moves_up: true,
        luma: settings.luma.as_deref(),
        chroma: settings.chroma,
    };
    let edges = settings.edges.map(|offsets| Edges {
        settings,
        offsets,
        marks: &canvas.marks,
        columns: canvas.map.columns,
        quantizers: &canvas.quantizers,
        tree_columns: columns,
    });
    let planes = canvas.picture.planes.iter_mut().enumerate().collect();
    for_each(
        threads,
        planes,
        |(number, plane): (usize, &mut Plane<S>)| {
            if let Some(edges) = &edges {
                edges.smooth(plane, number, false);
                edges.smooth(plane, number, true);
            }
            trees.filter(plane, number);
        },
    );
}

/// What the first filter has to know.
struct Edges<'a> {
    settings: &'a Settings,
    offsets: [i32; 2],
    marks: &'a [u8],
    /// How many units there are in a row, and how many of the largest blocks.
    columns: usize,
    quantizers: &'a [u8],
    tree_columns: usize,
}

impl Edges<'_> {
    /// Filters the edges between columns or those between rows.
    fn smooth<S: Sample>(&self, plane: &mut Plane<S>, number: usize, is_row: bool) {
        let mask = if number == 0 { 1 } else { 2 };
        let mask = if is_row { mask << TOP_SHIFT } else { mask };
        // Chroma has fewer edges.
        let step = if number == 0 { 2 } else { 4 };
        let size = if number == 0 { 4 } else { 2 };
        let stride = plane.width;
        let (along, across) = if is_row { (1, stride) } else { (stride, 1) };
        let mut last = None;
        let mut limits = (0, 0);
        for (y, marks) in self.marks.chunks_exact(self.columns).enumerate() {
            if is_row && y % step != 0 {
                continue;
            }
            for (x, mark) in marks.iter().enumerate() {
                if mark & mask == 0 || (!is_row && x % step != 0) {
                    continue;
                }
                let before = if is_row { (x, y - 1) } else { (x - 1, y) };
                let quantizers = [(x, y), before].map(|place| self.quantizer(place));
                if last != Some(quantizers) {
                    limits = self.limits(quantizers, number);
                    last = Some(quantizers);
                }
                let start = y * size * stride + x * size;
                for step in 0..size {
                    let start = start + step * along;
                    if number == 0 {
                        smooth_luma(&mut plane.samples[start - 4 * across..], across, limits);
                    } else {
                        smooth_chroma(&mut plane.samples[start - 3 * across..], across, limits);
                    }
                }
            }
        }
    }

    /// The quantizer of a unit.
    fn quantizer(&self, (x, y): (usize, usize)) -> i32 {
        let shift = self.settings.tree_size - 2;
        self.quantizers[(y >> shift) * self.tree_columns + (x >> shift)].into()
    }

    fn limits(&self, quantizers: [i32; 2], number: usize) -> (i32, i32) {
        let bits = self.settings.bits;
        let more = 8 * (bits as i32 - 8);
        let [one, other] = match number {
            0 => quantizers,
            _ => {
                let difference = self.settings.chroma_quantizers[number - 1];
                quantizers.map(|luma| chroma_quantizer(luma, difference, bits).into())
            }
        };
        let quantizer = ((one + other + 1) >> 1) - more;
        let index = |offset: i32| (quantizer + offset).clamp(0, 63) as usize;
        (
            i32::from(EDGE_LIMITS[index(self.offsets[0])]) << (bits - 8),
            i32::from(FLAT_LIMITS[index(self.offsets[1])]) << (bits - 8),
        )
    }
}

/// Smooths three samples on both sides of an edge. The first sample is the fourth one before
/// the edge.
#[inline(always)]
fn smooth_luma<S: Sample>(samples: &mut [S], step: usize, (edge_limit, flat_limit): (i32, i32)) {
    let [l3, l2, l1, l0, r0, r1, r2, r3] =
        [0, 1, 2, 3, 4, 5, 6, 7].map(|at| i32::from(samples[at * step].to_word()));
    let is_flat = |a: i32, b: i32| i32::from((a - b).abs() < flat_limit);
    let left = 2 * is_flat(l1, l0) + is_flat(l2, l0);
    let right = 2 * is_flat(r0, r1) + is_flat(r0, r2);
    let strength = match left + right {
        6 => {
            let quarter = flat_limit / 4;
            let is_flat = (r0 - r1).abs() <= quarter && (l0 - l1).abs() <= quarter;
            3 + i32::from(is_flat && (r0 - l0).abs() < edge_limit)
        }
        5 => 2 + i32::from(r1 == r0 && l0 == l1),
        4 => 1 + i32::from(left == 2),
        3 => is_flat(l1, r1),
        _ => 0,
    };
    let new = match strength {
        4 => [
            (2 * (l3 + l2 + l1) + l0 + r0 + 4) >> 3,
            (4 * (l2 + l0 + l1) + l1 + 3 * r0 + 8) >> 4,
            (3 * (l2 + r1) + 8 * (l1 + l0 + r0) + 2 * l0 + 16) >> 5,
            (3 * (r2 + l1) + 8 * (r1 + r0 + l0) + 2 * r0 + 16) >> 5,
            (4 * (r2 + r1 + r0) + r1 + 3 * l0 + 8) >> 4,
            (2 * (r3 + r2 + r1) + r0 + l0 + 4) >> 3,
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
        samples[(at + 1) * step] = S::from_word(value as u16);
    }
}

/// Smooths up to two samples on both sides of an edge. The first sample is the third one before
/// the edge.
#[inline(always)]
fn smooth_chroma<S: Sample>(samples: &mut [S], step: usize, (edge_limit, flat_limit): (i32, i32)) {
    let [l2, l1, l0, r0, r1, r2] =
        [0, 1, 2, 3, 4, 5].map(|at| i32::from(samples[at * step].to_word()));
    let (left, right) = ((l1 - l0).abs(), (r0 - r1).abs());
    if left >= flat_limit || right >= flat_limit {
        return;
    }
    let is_flat = (l2 - l0).abs() < flat_limit
        && (r2 - r0).abs() < flat_limit
        && left.max(right) <= flat_limit / 4
        && (r0 - l0).abs() < edge_limit;
    let mut set = |at: usize, value: i32| samples[at * step] = S::from_word(value as u16);
    set(2, (3 * l1 + 10 * l0 + 3 * r0 + 8) >> 4);
    set(3, (3 * r1 + 10 * r0 + 3 * l0 + 8) >> 4);
    if is_flat {
        set(1, (3 * l2 + 8 * l1 + 3 * l0 + 2 * r0 + 8) >> 4);
        set(4, (3 * r2 + 8 * r1 + 3 * r0 + 2 * l0 + 8) >> 4);
    }
}
