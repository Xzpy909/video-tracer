//! Turns blocks into samples.

use crate::picture::{Lines, Plane, View};

use super::blocks::{Block, PlaneBlocks, PlaneLayout, Reference};
use super::headers::Factors;
use super::tokens::{Blocks, PlaneTokens};

/// What all blocks of a plane have in common.
pub struct Job<'a> {
    pub layout: &'a PlaneLayout,
    pub blocks: &'a PlaneBlocks,
    pub tokens: &'a PlaneTokens,
    /// For each quality of the picture.
    pub factors: &'a [&'a Factors],
    /// 0 for luma, 1 and 2 for chroma.
    pub index: usize,
    /// The last picture and the last key frame, unless this is one.
    pub references: Option<[&'a Plane<u8>; 2]>,
    /// How strong the filter is.
    pub limit: i32,
}

/// Decodes a plane that starts as a copy of the last one.
pub fn render(job: &Job, plane: &mut Plane<u8>) {
    let stride = plane.width;
    let references = job
        .references
        .map(|planes| planes.map(|plane| plane.view(Lines::All)));
    let mut tokens = Blocks::new(job.tokens);
    let mut values = [0; 64];
    for &index in &job.blocks.coded {
        let block = &job.blocks.blocks[index as usize];
        let (x, y) = position(index as usize, job.layout);
        let is_inter = usize::from(block.reference != Reference::None);
        let factors = job.factors.get(usize::from(block.quality));
        let factors = &factors.unwrap_or(&job.factors[0])[is_inter][job.index];
        let has_more = tokens.take(factors, &mut values);
        values[0] = 0;
        // The first coefficient has the first quality in all blocks.
        let first = i32::from(block.dc) * i32::from(job.factors[0][is_inter][job.index][0]);
        let target = &mut plane.samples[y * stride + x..];
        match (block.reference, &references) {
            (Reference::Last, Some([last, _])) => predict(last, block, (x, y), target, stride),
            (Reference::Golden, Some([_, golden])) => {
                predict(golden, block, (x, y), target, stride);
            }
            _ => {
                for row in target.chunks_mut(stride).take(8) {
                    row[..8].fill(128);
                }
            }
        }
        if has_more {
            values[0] = first as i16;
            transform(&mut values);
            for (row, values) in target.chunks_mut(stride).zip(values.as_chunks::<8>().0) {
                for (sample, &value) in row.iter_mut().zip(values) {
                    *sample = add(*sample, ((i32::from(value) + 8) >> 4) as i16);
                }
            }
            values = [0; 64];
        } else if first != 0 {
            let value = ((first + 15) >> 5) as i16;
            for row in target.chunks_mut(stride).take(8) {
                for sample in &mut row[..8] {
                    *sample = add(*sample, value);
                }
            }
        }
    }
    if job.limit > 0 {
        filter(job, plane);
    }
}

/// Where a block starts.
fn position(index: usize, layout: &PlaneLayout) -> (usize, usize) {
    (8 * (index % layout.width), 8 * (index / layout.width))
}

#[inline(always)]
fn add(sample: u8, value: i16) -> u8 {
    (i32::from(sample) + i32::from(value)).clamp(0, 255) as u8
}

/// Copies a block from another picture.
fn predict(view: &View, block: &Block, (x, y): (usize, usize), target: &mut [u8], stride: usize) {
    let [move_x, move_y] = block.vector.map(i32::from);
    let (x, y) = (x as i32 + (move_x >> 1), y as i32 + (move_y >> 1));
    let (half_x, half_y) = ((move_x & 1) as usize, (move_y & 1) as usize);
    let mut room = [0; 81];
    let (source, source_stride) = view.block(x, y, 8 + half_x, 8 + half_y, &mut room);
    // The mean of two samples, which are on a line in the direction of the vector.
    let mut first = 0;
    let mut second = half_y * source_stride + half_x;
    if half_x & half_y > 0 && (move_x < 0) != (move_y < 0) {
        (first, second) = (1, source_stride);
    }
    for (y, row) in target.chunks_mut(stride).take(8).enumerate() {
        let start = y * source_stride;
        let row = &mut row[..8];
        let one = &source[start + first..][..8];
        if second == 0 {
            row.copy_from_slice(one);
            continue;
        }
        let other = &source[start + second..][..8];
        for ((sample, &a), &b) in row.iter_mut().zip(one).zip(other) {
            *sample = ((u16::from(a) + u16::from(b)) >> 1) as u8;
        }
    }
}

/// Cosines and sines of multiples of 1/16 of half a turn.
const C1: i32 = 64277;
const C2: i32 = 60547;
const C3: i32 = 54491;
const C4: i32 = 46341;
const C5: i32 = 36410;
const C6: i32 = 25080;
const C7: i32 = 12785;

/// The transform of eight values. Everything has 16 bits.
#[inline(always)]
fn transform_row(v: [i16; 8]) -> [i16; 8] {
    let times = |factor: i32, value: i16| ((factor * i32::from(value)) >> 16) as i16;
    let (add, sub) = (i16::wrapping_add, i16::wrapping_sub);
    let sum = times(C4, add(v[0], v[4]));
    let difference = times(C4, sub(v[0], v[4]));
    let a = add(times(C1, v[1]), times(C7, v[7]));
    let b = sub(times(C7, v[1]), times(C1, v[7]));
    let c = add(times(C3, v[3]), times(C5, v[5]));
    let d = sub(times(C3, v[5]), times(C5, v[3]));
    let g = add(times(C2, v[2]), times(C6, v[6]));
    let h = sub(times(C6, v[2]), times(C2, v[6]));
    let (e, f) = (times(C4, sub(a, c)), times(C4, sub(b, d)));
    let (ac, bd) = (add(a, c), add(b, d));
    let even = [
        add(sum, g),
        add(difference, e),
        sub(sum, g),
        sub(difference, e),
    ];
    let odd = [ac, add(f, h), bd, sub(f, h)];
    [
        add(even[0], odd[0]),
        add(even[1], odd[1]),
        sub(even[1], odd[1]),
        add(even[2], odd[2]),
        sub(even[2], odd[2]),
        add(even[3], odd[3]),
        sub(even[3], odd[3]),
        sub(even[0], odd[0]),
    ]
}

/// The inverse of the cosine transform. The result is 16 times too large.
pub fn transform(values: &mut [i16; 64]) {
    for row in values.as_chunks_mut::<8>().0 {
        if *row != [0; 8] {
            *row = transform_row(*row);
        }
    }
    let rows = values.as_chunks_mut::<8>().0;
    for x in 0..8 {
        let column = transform_row(std::array::from_fn(|y| rows[y][x]));
        for (row, value) in rows.iter_mut().zip(column) {
            row[x] = value;
        }
    }
}

/// Makes the edges of coded blocks smoother. Each depends on those before it.
fn filter(job: &Job, plane: &mut Plane<u8>) {
    let (width, height) = (job.layout.width, job.layout.height);
    let stride = plane.width;
    let samples = &mut plane.samples[..];
    let is_copy = |index: usize| job.blocks.blocks[index].reference == Reference::Copy;
    for index in 0..job.blocks.blocks.len() {
        if is_copy(index) {
            continue;
        }
        let (x, y) = position(index, job.layout);
        let start = y * stride + x;
        if x > 0 {
            filter_across::<8>(samples, start, stride, job.limit);
        }
        if y > 0 {
            filter_down::<8>(samples, start, stride, job.limit);
        }
        // The other two edges only if no other block comes to them.
        if x + 8 < 8 * width && is_copy(index + 1) {
            filter_across::<8>(samples, start + 8, stride, job.limit);
        }
        if y + 8 < 8 * height && is_copy(index + width) {
            filter_down::<8>(samples, start + 8 * stride, stride, job.limit);
        }
    }
}

/// How much to change the two samples next to an edge.
#[inline(always)]
fn change([a, b, c, d]: [u8; 4], limit: i32) -> i32 {
    let [a, b, c, d] = [a, b, c, d].map(i32::from);
    let change = (a - d + 3 * (c - b) + 4) >> 3;
    // Large differences are part of the picture.
    let size = change.abs().min((2 * limit - change.abs()).max(0));
    size * change.signum()
}

/// Makes an edge smoother that goes along this many rows. `start` is the first sample to the
/// right of it.
pub fn filter_across<const N: usize>(samples: &mut [u8], start: usize, stride: usize, limit: i32) {
    for row in samples[start - 2..].chunks_mut(stride).take(N) {
        let change = change([row[0], row[1], row[2], row[3]], limit) as i16;
        row[1] = add(row[1], change);
        row[2] = add(row[2], -change);
    }
}

/// The same between two rows. `start` is the first sample of the row after it.
pub fn filter_down<const N: usize>(samples: &mut [u8], start: usize, stride: usize, limit: i32) {
    let rows = &mut samples[start - 2 * stride..];
    let (a, rows) = rows.split_at_mut(stride);
    let (b, rows) = rows.split_at_mut(stride);
    let (c, d) = rows.split_at_mut(stride);
    let above = a[..N].iter().zip(&mut b[..N]);
    let below = c[..N].iter_mut().zip(&d[..N]);
    for ((&a, b), (c, &d)) in above.zip(below) {
        let change = change([a, *b, *c, d], limit) as i16;
        *b = add(*b, change);
        *c = add(*c, -change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The short way for blocks with a single coefficient gives about the same as the whole
    /// transform, but not always exactly.
    #[test]
    fn short_way_for_flat_blocks() {
        for first in -8000..8000i16 {
            let mut values = [0; 64];
            values[0] = first;
            transform(&mut values);
            let expected = (i32::from(first) + 15) >> 5;
            let is_close = |&v: &i16| (((i32::from(v) + 8) >> 4) - expected).abs() <= 1;
            assert!(values.iter().all(is_close), "{first}");
        }
    }
}
