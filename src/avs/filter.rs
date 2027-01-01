//! Smooths the edges of blocks.

use super::Macroblock;
use super::motion::{INTRA, Vector};
use super::tables::{ALPHA, BETA, CHROMA_QUANTIZERS, MOST_CHANGE};
use crate::picture::Picture;

/// Limits for what is smoothed.
#[derive(Debug, Clone, Copy)]
struct Limits {
    alpha: i32,
    beta: i32,
    change: i32,
}

impl Limits {
    fn new(quantizer: i32, offsets: [i32; 2]) -> Limits {
        let [first, second] = offsets.map(|offset| (quantizer + offset).clamp(0, 63) as usize);
        Limits {
            alpha: ALPHA[first].into(),
            beta: BETA[second].into(),
            change: MOST_CHANGE[first].into(),
        }
    }
}

/// How much to smooth between two blocks.
fn strength(a: [Vector; 2], b: [Vector; 2], is_b: bool) -> u8 {
    if a[0].source == INTRA || b[0].source == INTRA {
        return 2;
    }
    let differs = |a: Vector, b: Vector| {
        a.source != b.source
            || (i32::from(a.x) - i32::from(b.x)).abs() >= 4
            || (i32::from(a.y) - i32::from(b.y)).abs() >= 4
    };
    u8::from(differs(a[0], b[0]) || is_b && differs(a[1], b[1]))
}

/// Smooths all macroblocks. `width` is how many there are in a row.
pub fn filter(
    picture: &mut Picture<u8>,
    macroblocks: &[Macroblock],
    width: usize,
    offsets: [i32; 2],
    is_b: bool,
) {
    for (index, this) in macroblocks.iter().enumerate() {
        let (x, y) = (index % width, index / width);
        let block = |macroblock: &Macroblock, block: usize| {
            [macroblock.vectors[0][block], macroblock.vectors[1][block]]
        };
        let between = |a: usize, b: usize, is_split: bool| match (this.is_intra(), is_split) {
            (true, _) => 2,
            (false, true) => strength(block(this, a), block(this, b), is_b),
            (false, false) => 0,
        };
        let edge = |other: &Macroblock, from: [usize; 2], to: [usize; 2]| {
            [0, 1].map(|i| strength(block(other, from[i]), block(this, to[i]), is_b))
        };
        let place = (x, y);
        if x > 0 {
            let left = &macroblocks[index - 1];
            let strengths = edge(left, [1, 3], [0, 2]);
            smooth_outer(picture, place, [left, this], false, strengths, offsets);
        }
        let limits = Limits::new(this.quantizer.into(), offsets);
        let strengths = [
            between(0, 1, this.is_split[0]),
            between(2, 3, this.is_split[0]),
        ];
        smooth(picture, 0, (16 * x + 8, 16 * y), false, strengths, limits);
        let strengths = [
            between(0, 2, this.is_split[1]),
            between(1, 3, this.is_split[1]),
        ];
        smooth(picture, 0, (16 * x, 16 * y + 8), true, strengths, limits);
        if this.has_top {
            let top = &macroblocks[index - width];
            let strengths = edge(top, [2, 3], [0, 1]);
            smooth_outer(picture, place, [top, this], true, strengths, offsets);
        }
    }
}

/// Smooths the edge between two macroblocks. `x` and `y` are the place of the second one.
fn smooth_outer(
    picture: &mut Picture<u8>,
    (x, y): (usize, usize),
    macroblocks: [&Macroblock; 2],
    is_down: bool,
    strengths: [u8; 2],
    offsets: [i32; 2],
) {
    let quantizers = macroblocks.map(|macroblock| macroblock.quantizer);
    let chroma = quantizers.map(|quantizer| CHROMA_QUANTIZERS[usize::from(quantizer)]);
    for plane in 0..3 {
        let (size, [a, b]) = match plane {
            0 => (16, quantizers),
            _ => (8, chroma),
        };
        let limits = Limits::new((i32::from(a) + i32::from(b) + 1) >> 1, offsets);
        let place = (size * x, size * y);
        smooth(picture, plane, place, is_down, strengths, limits);
    }
}

/// Smooths one edge, between columns or between rows. Each half of it has its own strength.
fn smooth(
    picture: &mut Picture<u8>,
    plane: usize,
    (x, y): (usize, usize),
    is_down: bool,
    strengths: [u8; 2],
    limits: Limits,
) {
    if strengths == [0; 2] || limits.alpha == 0 || limits.beta == 0 {
        return;
    }
    let is_luma = plane == 0;
    let plane = &mut picture.planes[plane];
    let (along, across) = match is_down {
        true => (1, plane.width),
        false => (plane.width, 1),
    };
    let size = if is_luma { 8 } else { 4 };
    let start = y * plane.width + x;
    for (half, strength) in strengths.into_iter().enumerate() {
        let places = (0..size).map(|i| start + (half * size + i) * along);
        match strength {
            0 => {}
            1 => places.for_each(|at| weak(&mut plane.samples, at, across, limits, is_luma)),
            _ => places.for_each(|at| strong(&mut plane.samples, at, across, limits, is_luma)),
        }
    }
}

/// The three samples on both sides of an edge, those next to it first. Gives nothing if the
/// edge belongs to the picture.
#[inline(always)]
fn around(samples: &[u8], at: usize, step: usize, limits: Limits) -> Option<[[i32; 3]; 2]> {
    let samples = &samples[at - 3 * step..][..5 * step + 1];
    let p: [i32; 3] = std::array::from_fn(|i| samples[(2 - i) * step].into());
    let q: [i32; 3] = std::array::from_fn(|i| samples[(3 + i) * step].into());
    let is_smoothed = (p[0] - q[0]).abs() < limits.alpha
        && (p[1] - p[0]).abs() < limits.beta
        && (q[1] - q[0]).abs() < limits.beta;
    is_smoothed.then_some([p, q])
}

#[inline(always)]
fn strong(samples: &mut [u8], at: usize, step: usize, limits: Limits, is_luma: bool) {
    let Some([p, q]) = around(samples, at, step, limits) else {
        return;
    };
    let sum = p[0] + q[0] + 2;
    let is_flat = (p[0] - q[0]).abs() < (limits.alpha >> 2) + 2;
    let side = |s: [i32; 3]| match is_flat && (s[2] - s[0]).abs() < limits.beta {
        true => (
            ((s[1] + s[0] + sum) >> 2) as u8,
            Some(((2 * s[1] + sum) >> 2) as u8),
        ),
        false => (((2 * s[1] + sum) >> 2) as u8, None),
    };
    let (first, second) = side(p);
    samples[at - step] = first;
    if let (Some(second), true) = (second, is_luma) {
        samples[at - 2 * step] = second;
    }
    let (first, second) = side(q);
    samples[at] = first;
    if let (Some(second), true) = (second, is_luma) {
        samples[at + step] = second;
    }
}

#[inline(always)]
fn weak(samples: &mut [u8], at: usize, step: usize, limits: Limits, is_luma: bool) {
    let Some([p, q]) = around(samples, at, step, limits) else {
        return;
    };
    let most = limits.change;
    let change = ((3 * (q[0] - p[0]) + p[1] - q[1] + 4) >> 3).clamp(-most, most);
    let first = [(p[0] + change).clamp(0, 255), (q[0] - change).clamp(0, 255)];
    samples[at - step] = first[0] as u8;
    samples[at] = first[1] as u8;
    if !is_luma {
        return;
    }
    if (p[2] - p[0]).abs() < limits.beta {
        let change = (3 * (first[0] - p[1]) + p[2] - first[1] + 4) >> 3;
        samples[at - 2 * step] = (p[1] + change.clamp(-most, most)).clamp(0, 255) as u8;
    }
    if (q[2] - q[0]).abs() < limits.beta {
        let change = (3 * (q[1] - first[1]) + first[0] - q[2] + 4) >> 3;
        samples[at + step] = (q[1] - change.clamp(-most, most)).clamp(0, 255) as u8;
    }
}
