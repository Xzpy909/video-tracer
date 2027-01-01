//! What AVS3 does differently from AVS2 when it predicts blocks from the samples around them.

use crate::avs2::intra::{self, Around, DC, Neighbours, PLANE, SMOOTH};
use crate::picture::Sample;

/// The samples are in the stream as they are. This comes after the other modes.
pub const RAW: u8 = intra::MODES;

/// How the filter for the edges weighs the samples around a block, by their distance. Each
/// size of a side has its own.
const EDGE_WEIGHTS: [[u8; 10]; 4] = [
    [24, 6, 2, 0, 0, 0, 0, 0, 0, 0],
    [44, 25, 14, 8, 4, 2, 1, 1, 0, 0],
    [40, 27, 19, 13, 9, 6, 4, 3, 2, 1],
    [36, 27, 21, 16, 12, 9, 7, 5, 4, 3],
];
const LARGEST_EDGE_WEIGHTS: [u8; 10] = [52, 44, 37, 31, 26, 22, 18, 15, 13, 11];

/// How to predict a block.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub size: (usize, usize),
    pub mode: u8,
    /// Whether samples near the edges are mixed with those outside.
    pub has_edge_filter: bool,
    /// Only the left and the top matter.
    pub has: Neighbours,
    pub bits: u32,
}

/// Predicts a block.
pub fn predict<S: Sample>(
    target: &mut [S],
    stride: usize,
    plan: Plan,
    around: &Around,
    room: &mut [i32; 64 * 64],
) {
    let Plan {
        size: (width, height),
        mode,
        has,
        bits,
        ..
    } = plan;
    let size = plan.size;
    let limit = (1 << bits) - 1;
    if mode == DC && has.top && has.left {
        // The mean is a bit more exact than in AVS2.
        let count = (width + height) as i32;
        let top: i32 = (1..=width).map(|x| around.top(x)).sum();
        let left: i32 = (1..=height).map(|y| around.left(y)).sum();
        let value = ((top + left + count / 2) * (4096 / count)) >> 12;
        for row in target.chunks_mut(stride).take(height) {
            row[..width].fill(S::from_word(value as u16));
        }
    } else if matches!(mode, PLANE | SMOOTH) && plan.has_edge_filter {
        // These are only limited after the filter.
        intra::predict_values(room, width, size, mode, around, has, bits, |value| {
            i32::from(value as i16)
        });
        let rows = target.chunks_mut(stride).zip(room.chunks_exact(width));
        for (y, (row, source)) in rows.take(height).enumerate() {
            filter_edges(row, source, around, y, plan, limit);
        }
        return;
    } else {
        intra::predict(target, stride, size, mode, around, has, bits);
    }
    if plan.has_edge_filter {
        for (y, row) in target.chunks_mut(stride).take(height).enumerate() {
            let source = &mut room[..width];
            for (source, sample) in source.iter_mut().zip(&*row) {
                *source = sample.to_word().into();
            }
            filter_edges(row, source, around, y, plan, limit);
        }
    }
}

/// Mixes one row of a block with the samples around it.
fn filter_edges<S: Sample>(
    row: &mut [S],
    source: &[i32],
    around: &Around,
    y: usize,
    plan: Plan,
    limit: i32,
) {
    let (width, height) = plan.size;
    let weights = |size: usize, is_used: bool| match size {
        64 if is_used => &LARGEST_EDGE_WEIGHTS,
        _ if is_used => &EDGE_WEIGHTS[size.ilog2() as usize - 2],
        _ => &[0; 10],
    };
    // Modes with a direction only use the side that they do not come from.
    let beside = weights(width, plan.mode <= 18);
    let above = weights(height, !matches!(plan.mode, 3..=18));
    let top_weight = above.get(y).map_or(0, |&weight| i32::from(weight));
    let left = around.left(y + 1);
    for (x, (target, &value)) in row.iter_mut().zip(source).take(width).enumerate() {
        let left_weight = beside.get(x).map_or(0, |&weight| i32::from(weight));
        let own_weight = 64 - left_weight - top_weight;
        let sum = left_weight * left + top_weight * around.top(x + 1) + own_weight * value;
        *target = S::from_word(((sum + 32) >> 6).clamp(0, limit) as u16);
    }
}

/// How chroma follows from luma: a factor, a shift and what is added.
#[derive(Debug, Clone, Copy)]
pub struct Line {
    factor: i32,
    shift: u32,
    start: i32,
}

/// Finds out how chroma follows from luma around a block of chroma. `chroma` has the samples
/// around the block for Cb and Cr.
pub fn find_lines(
    luma: &Around,
    chroma: [&Around; 2],
    (width, height): (usize, usize),
    has: Neighbours,
    bits: u32,
) -> [Line; 2] {
    // The values of luma, Cb and Cr at four places.
    let mut points = [[0; 3]; 4];
    let above = |x: usize| {
        let sample = |x: usize| luma.top(x + 1);
        let value = if x == 0 && !has.left {
            (3 * sample(0) + sample(1) + 2) >> 2
        } else {
            (2 * sample(x) + luma.top(x) + sample(x + 1) + 2) >> 2
        };
        [value, chroma[0].top(x / 2 + 1), chroma[1].top(x / 2 + 1)]
    };
    let beside = |y: usize| {
        let value = (luma.left(y + 1) + luma.left(y + 2) + 1) >> 1;
        [value, chroma[0].left(y / 2 + 1), chroma[1].left(y / 2 + 1)]
    };
    match (has.top, has.left) {
        (true, true) => {
            let steps = width.min(height);
            points[0] = above(0);
            points[1] = above(2 * ((steps - 1) * width / steps));
            points[2] = beside(0);
            points[3] = beside(2 * ((steps - 1) * height / steps));
        }
        (true, false) => points = [0, 1, 2, 3].map(|step| above(step * width / 2)),
        (false, true) => points = [0, 1, 2, 3].map(|step| beside(step * height / 2)),
        (false, false) => {
            return [Line {
                factor: 0,
                shift: 0,
                start: 1 << (bits - 1),
            }; 2];
        }
    }
    // The two with the least luma, and the two with the most.
    let (mut low, mut high) = ([0, 2], [1, 3]);
    if points[low[0]][0] > points[low[1]][0] {
        low.swap(0, 1);
    }
    if points[high[0]][0] > points[high[1]][0] {
        high.swap(0, 1);
    }
    if points[low[0]][0] > points[high[1]][0] {
        std::mem::swap(&mut low, &mut high);
    }
    if points[low[1]][0] > points[high[0]][0] {
        std::mem::swap(&mut low[1], &mut high[0]);
    }
    let mean =
        |pair: [usize; 2], part: usize| (points[pair[0]][part] + points[pair[1]][part] + 1) >> 1;
    let start = mean(low, 0);
    let mut distance = mean(high, 0) - start;
    let (mut shift, mut half) = (0, 0);
    if distance > 64 {
        shift = if bits > 8 { bits - 6 } else { 2 };
        half = 1 << (shift - 1);
        distance = (distance + half) >> shift;
    }
    [1, 2].map(|part| {
        let first = mean(low, part);
        let factor = match distance {
            1.. => ((mean(high, part) - first) * (65536 / distance) + half) >> shift,
            _ => 0,
        };
        Line {
            factor,
            shift: 16,
            start: first - ((i64::from(factor) * i64::from(start)) >> 16) as i32,
        }
    })
}

/// Predicts a block of chroma from the luma at the same place.
pub fn predict_from_luma<S: Sample>(
    target: &mut [S],
    stride: usize,
    (width, height): (usize, usize),
    luma: &[S],
    luma_stride: usize,
    line: Line,
    bits: u32,
) {
    let limit = (1 << bits) - 1;
    let change = |sample: S| {
        let product = i64::from(line.factor) * i64::from(sample.to_word());
        ((product >> line.shift) as i32 + line.start).clamp(0, limit)
    };
    for (row, pair) in target
        .chunks_mut(stride)
        .zip(luma.chunks(2 * luma_stride))
        .take(height)
    {
        let (one, other) = pair.split_at(luma_stride);
        let at = |x: usize| change(one[x]) + change(other[x]);
        row[0] = S::from_word(((at(0) + 1) >> 1) as u16);
        for (x, target) in row[..width].iter_mut().enumerate().skip(1) {
            let sum = 2 * at(2 * x) + at(2 * x + 1) + at(2 * x - 1);
            *target = S::from_word(((sum + 4) >> 3) as u16);
        }
    }
}
