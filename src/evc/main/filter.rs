//! The filters for the edges of blocks in the Main profile.

use super::block::{Canvas, Unit};
use super::motion::Place;
use crate::avs2::motion::{NOTHING, Vector};
use crate::evc::filter::{STRENGTHS, far, smooth};
use crate::picture::{Plane, Sample};

/// What a picture needs for it.
pub struct Settings<'a> {
    /// The quantizers of Cb and Cr by that of luma.
    pub chroma: [&'a [i32]; 2],
    pub bits: u32,
    /// The times of the pictures in both lists.
    pub times: [&'a [i32]; 2],
    /// The largest block as a power of two.
    pub tree_log: u32,
    /// Whether edges between tiles are filtered.
    pub crosses_tiles: bool,
    /// The numbers that change the limits, for the filter that looks at more samples.
    pub offsets: Option<[i32; 2]>,
}

/// A block whose edges are filtered, and whether it has luma and chroma.
#[derive(Debug, Clone, Copy)]
pub struct Outline {
    pub place: Place,
    pub planes: [bool; 2],
}

/// The largest transform, whose edges are filtered too.
const TRANSFORM: usize = 64;

/// Filters all edges, first those between columns and then those between rows. The blocks are in
/// the order of the stream.
pub fn filter<S: Sample>(canvas: &mut Canvas<S>, outlines: &[Outline], settings: &Settings) {
    let columns = canvas.columns;
    let mut done = vec![false; canvas.units.len()];
    for outline in outlines {
        let Place {
            x,
            y,
            width,
            height,
        } = outline.place;
        let step = width.min(TRANSFORM);
        for x in (x..x + width).step_by(step) {
            let at = y / 4 * columns + x / 4;
            let end = x + step;
            if x > 0 && done[at - 1] {
                filter_edge(canvas, (x, y), height, false, outline.planes, settings);
            }
            if end / 4 < columns && done[at + step / 4] {
                filter_edge(canvas, (end, y), height, false, outline.planes, settings);
            }
            for row in done[at..].chunks_mut(columns).take(height / 4) {
                row[..step / 4].fill(true);
            }
        }
    }
    for outline in outlines {
        let Place {
            x,
            y,
            width,
            height,
        } = outline.place;
        for y in (y..y + height).step_by(TRANSFORM).filter(|y| *y > 0) {
            filter_edge(canvas, (x, y), width, true, outline.planes, settings);
        }
    }
}

/// Filters an edge above or to the left of a place.
fn filter_edge<S: Sample>(
    canvas: &mut Canvas<S>,
    (x, y): (usize, usize),
    length: usize,
    is_row: bool,
    planes: [bool; 2],
    settings: &Settings,
) {
    let has_grid = settings.offsets.is_some();
    if has_grid && (if is_row { y } else { x }) % 8 != 0 {
        return;
    }
    let columns = canvas.columns;
    let (back, next) = if is_row { (columns, 1) } else { (1, columns) };
    let start = y / 4 * columns + x / 4;
    if canvas.units[start].tile != canvas.units[start - back].tile && !settings.crosses_tiles {
        return;
    }
    for i in 0..length / 4 {
        let at = start + i * next;
        let (unit, other) = (&canvas.units[at], &canvas.units[at - back]);
        let (x, y) = if is_row {
            (x + 4 * i, y)
        } else {
            (x, y + 4 * i)
        };
        let strength = match settings.offsets {
            None => weakness(unit, other),
            Some(_) => {
                let size = 1 << settings.tree_log;
                let is_tree_edge = (if is_row { y } else { x }) % size == 0;
                Some(level(unit, other, is_tree_edge, settings.times))
            }
        };
        let Some(strength) = strength.filter(|strength| !has_grid || *strength > 0) else {
            continue;
        };
        let quantizer = match has_grid {
            true => (usize::from(unit.quantizer) + usize::from(other.quantizer)).div_ceil(2),
            false => usize::from(unit.quantizer),
        };
        for (number, plane) in canvas.picture.planes.iter_mut().enumerate() {
            let shift = usize::from(number > 0);
            if !planes[shift] {
                continue;
            }
            let quantizer = match number {
                0 => quantizer as i32,
                _ => settings.chroma[number - 1][quantizer],
            };
            let (place, size) = ((x >> shift, y >> shift), 4 >> shift);
            match settings.offsets {
                Some(offsets) => {
                    let limits = Limits::new(quantizer, offsets, strength, settings.bits);
                    limits.filter(plane, place, size, is_row);
                }
                None => {
                    let base = STRENGTHS[quantizer.clamp(0, 51) as usize];
                    let strength = i32::from(base.saturating_sub(strength)) << (settings.bits - 8);
                    if strength > 0 {
                        smooth(plane, place, size, is_row, strength, settings.bits);
                    }
                }
            }
        }
    }
}

/// How much weaker the simple filter is than next to intra blocks, or nothing if it is off.
fn weakness(unit: &Unit, other: &Unit) -> Option<u8> {
    if unit.is_intra || other.is_intra {
        return Some(0);
    }
    if unit.is_coded || other.is_coded {
        return Some(1);
    }
    if unit.is_copy || other.is_copy {
        return Some(2);
    }
    // This filter takes the vectors after a search, unlike the other one.
    let [a, b] = [unit, other].map(|unit| used(unit, unit.refined));
    let is_far = if unit.motion.sources == other.motion.sources {
        far(a[0], b[0]) || far(a[1], b[1])
    } else if unit.motion.sources == [other.motion.sources[1], other.motion.sources[0]] {
        far(a[0], b[1]) || far(a[1], b[0])
    } else {
        true
    };
    is_far.then_some(2)
}

/// The vectors without those that say nothing.
fn used(unit: &Unit, vectors: [Vector; 2]) -> [Vector; 2] {
    [0, 1].map(|list| match unit.motion.sources[list] {
        NOTHING => Vector::default(),
        _ => vectors[list],
    })
}

/// How much is filtered by the filter that looks at more samples, from 0 to 4.
fn level(unit: &Unit, other: &Unit, is_tree_edge: bool, times: [&[i32]; 2]) -> u8 {
    if unit.is_intra || other.is_intra {
        return if is_tree_edge { 4 } else { 3 };
    }
    if unit.is_copy || other.is_copy {
        return 3;
    }
    if unit.is_coded || other.is_coded || unit.is_partial || other.is_partial {
        return 2;
    }
    let time = |unit: &Unit| {
        [0, 1].map(|list| {
            let source = usize::try_from(unit.motion.sources[list]).ok()?;
            times[list].get(source).copied()
        })
    };
    let [first, second] = [unit, other].map(time);
    let [a, b] = [unit, other].map(|unit| used(unit, unit.motion.vectors));
    let is_straight = !far(a[0], b[0]) && !far(a[1], b[1]);
    let is_crossed = !far(a[0], b[1]) && !far(a[1], b[0]);
    let is_same = match (first == second, first == [second[1], second[0]]) {
        (true, true) => is_straight && is_crossed,
        (true, false) => is_straight,
        (false, true) if first[0] == first[1] => is_straight && is_crossed,
        (false, true) => is_crossed,
        (false, false) => false,
    };
    u8::from(!is_same)
}

/// How large the steps between samples can be at an edge.
#[rustfmt::skip]
const STEPS: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 5, 6, 7, 8, 9, 10, 12, 13,
    15, 17, 20, 22, 25, 28, 32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182,
    203, 226, 255, 255,
];

/// The same for samples on the same side.
#[rustfmt::skip]
const SIDE_STEPS: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4,
    6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18,
];

/// How much samples can change, for the levels 1, 2 and 3.
#[rustfmt::skip]
const CHANGES: [[u8; 3]; 35] = [
    [0, 0, 1], [0, 0, 1], [0, 0, 1], [0, 0, 1], [0, 1, 1],
    [0, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1],
    [1, 1, 2], [1, 1, 2], [1, 1, 2], [1, 1, 2], [1, 2, 3],
    [1, 2, 3], [2, 2, 3], [2, 2, 4], [2, 3, 4], [2, 3, 4],
    [3, 3, 5], [3, 4, 6], [3, 4, 6], [4, 5, 7], [4, 5, 8],
    [4, 6, 9], [5, 7, 10], [6, 8, 11], [6, 8, 13], [7, 10, 14],
    [8, 11, 16], [9, 12, 18], [10, 13, 20], [11, 15, 23], [13, 17, 25],
];

struct Limits {
    level: u8,
    step: i32,
    side_step: i32,
    change: i32,
    bits: u32,
}

impl Limits {
    fn new(quantizer: i32, offsets: [i32; 2], level: u8, bits: u32) -> Limits {
        let [first, second] = offsets.map(|offset| (quantizer + offset).clamp(0, 51) as usize);
        Limits {
            level,
            step: i32::from(STEPS[first]) << (bits - 8),
            side_step: i32::from(SIDE_STEPS[second]) << (bits - 8),
            change: match first.checked_sub(17) {
                Some(row) => CHANGES[row][usize::from(level.min(3)) - 1].into(),
                None => 0,
            },
            bits,
        }
    }

    /// Filters `size` rows or columns. Luma has blocks with four samples.
    fn filter<S: Sample>(
        &self,
        plane: &mut Plane<S>,
        (x, y): (usize, usize),
        size: usize,
        is_row: bool,
    ) {
        if self.step == 0 || self.side_step == 0 {
            return;
        }
        let (step, next) = match is_row {
            true => (plane.width, 1),
            false => (1, plane.width),
        };
        let more = self.bits.saturating_sub(9);
        let (is_luma, most) = (size == 4, (1 << self.bits) - 1);
        let side = if is_luma { 4 } else { 2 };
        let start = y * plane.width + x;
        for i in 0..size {
            let start = start + i * next;
            let samples = &mut plane.samples;
            let mut a = [0; 4];
            let mut b = [0; 4];
            for i in 0..side {
                a[i] = i32::from(samples[start - (i + 1) * step].to_word());
                b[i] = i32::from(samples[start + i * step].to_word());
            }
            if (a[0] - b[0]).abs() >= self.step
                || (a[1] - a[0]).abs() >= self.side_step
                || (b[1] - b[0]).abs() >= self.side_step
            {
                continue;
            }
            let is_flat = |x: &[i32; 4]| is_luma && (x[0] - x[2]).abs() < self.side_step;
            let flat = [is_flat(&a), is_flat(&b)];
            let (mut new_a, mut new_b) = (a, b);
            if self.level == 4 {
                let is_near = (a[0] - b[0]).abs() < (self.step >> 2) + 2;
                let smooth = |x: &[i32; 4], y: &[i32; 4], is_flat: bool, target: &mut [i32; 4]| {
                    if is_flat && is_near {
                        target[0] = (x[2] + 2 * (x[1] + x[0] + y[0]) + y[1] + 4) >> 3;
                        target[1] = (x[2] + x[1] + x[0] + y[0] + 2) >> 2;
                        target[2] = (2 * x[3] + 3 * x[2] + x[1] + x[0] + y[0] + 4) >> 3;
                    } else {
                        target[0] = (2 * x[1] + x[0] + y[1] + 2) >> 2;
                    }
                };
                smooth(&a, &b, flat[0], &mut new_a);
                smooth(&b, &a, flat[1], &mut new_b);
            } else {
                let (outer, inner) = match is_luma {
                    true => {
                        let count = i32::from(flat[0]) + i32::from(flat[1]);
                        let outer = self.change << more;
                        (outer, outer + (count << more))
                    }
                    false => (0, (self.change + 1) << more),
                };
                let change = (4 * (b[0] - a[0]) + a[1] - b[1] + 4) >> 3;
                let change = change.clamp(-inner, inner);
                new_a[0] = (a[0] + change).clamp(0, most);
                new_b[0] = (b[0] - change).clamp(0, most);
                let second = |x: &[i32; 4], y: &[i32; 4]| {
                    let change = (3 * (x[2] + x[0] + y[0]) - 8 * x[1] - y[1]) >> 4;
                    (x[1] + change.clamp(-outer, outer)).clamp(0, most)
                };
                if flat[0] {
                    new_a[1] = second(&a, &b);
                }
                if flat[1] {
                    new_b[1] = second(&b, &a);
                }
            }
            for i in 0..side.min(3) {
                samples[start - (i + 1) * step] = S::from_word(new_a[i] as u16);
                samples[start + i * step] = S::from_word(new_b[i] as u16);
            }
        }
    }
}
