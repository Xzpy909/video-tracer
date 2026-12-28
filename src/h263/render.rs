//! What pictures need after their macroblocks were read, and MPEG-4 does not have:
//! prediction with the vectors of neighbors, and a filter for the edges of blocks.

use super::tables::FILTER_STRENGTHS;
use crate::motion::{self, Mode, Target};
use crate::mpeg4::macroblocks::{Macroblock, Motion, Vector};
use crate::mpeg4::render::{Context, Row, limit};
use crate::picture::{Lines, Picture};

/// How much the samples of a block count that were predicted with its own vector, that of
/// the block above or below, and that of the one to the left or right.
#[rustfmt::skip]
const OWN: [[u8; 8]; 8] = [
    [4, 5, 5, 5, 5, 5, 5, 4],
    [5, 5, 5, 5, 5, 5, 5, 5],
    [5, 5, 6, 6, 6, 6, 5, 5],
    [5, 5, 6, 6, 6, 6, 5, 5],
    [5, 5, 6, 6, 6, 6, 5, 5],
    [5, 5, 6, 6, 6, 6, 5, 5],
    [5, 5, 5, 5, 5, 5, 5, 5],
    [4, 5, 5, 5, 5, 5, 5, 4],
];
#[rustfmt::skip]
const ABOVE_OR_BELOW: [[u8; 8]; 8] = [
    [2, 2, 2, 2, 2, 2, 2, 2],
    [1, 1, 2, 2, 2, 2, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 2, 2, 2, 2, 1, 1],
    [2, 2, 2, 2, 2, 2, 2, 2],
];

/// Predicts the luma of a macroblock with overlapping blocks (Annex F).
pub fn predict_overlapped(
    context: &Context,
    row: &mut Row,
    column: usize,
    macroblocks: &[Macroblock],
) {
    let Some(reference) = context.references[0] else {
        return;
    };
    let view = reference.planes[0].view(Lines::All);
    let columns = row.macroblocks.len();
    let index = row.number * columns + column;
    let own = macroblocks[index].vectors[0];
    let other = |is_inside: bool, distance: isize| {
        let place = index.checked_add_signed(distance).filter(|_| is_inside)?;
        let other = &macroblocks[place];
        (other.motion != Motion::Intra).then_some(other.vectors[0])
    };
    let left = other(column > 0, -1);
    let right = other(column + 1 < columns, 1);
    let above = other(row.number > 0, -(columns as isize));
    let mode = match context.rounds_down {
        true => Mode::PutDown,
        false => Mode::Put,
    };
    for part in 0..4 {
        let (is_right, is_lower) = (part & 1, part >> 1);
        let corner = [16 * column + 8 * is_right, 16 * row.number + 8 * is_lower];
        let predict = |vector: Vector| {
            let [x, y] = [0, 1].map(|axis| {
                let size = [context.width, context.height][axis] as i32;
                let place = corner[axis] as i32;
                2 * place + limit(vector[axis].into(), place, 1, 16, size)
            });
            let mut samples = [0; 64];
            let target = Target {
                samples: &mut samples,
                stride: 8,
                width: 8,
                height: 8,
            };
            motion::predict(target, view, x, y, mode);
            samples
        };
        // The blocks on the other sides of this one. Those outside of the macroblock can
        // be missing, and what is below is not known yet.
        let across = part ^ 1;
        let sides = match is_right {
            0 => [left.map_or(own[part], |left| left[across]), own[across]],
            _ => [own[across], right.map_or(own[part], |right| right[across])],
        };
        let along = part ^ 2;
        let ends = match is_lower {
            0 => [above.map_or(own[part], |above| above[along]), own[along]],
            _ => [own[along], own[part]],
        };
        let middle = predict(own[part]);
        let predict = |vector: Vector| match vector == own[part] {
            true => middle,
            false => predict(vector),
        };
        let (sides, ends) = (sides.map(predict), ends.map(predict));
        let stride = 16 * columns;
        let start = 8 * is_lower * stride + 16 * column + 8 * is_right;
        let lines = row.planes[0][start..].chunks_mut(stride);
        for (y, line) in lines.take(8).enumerate() {
            for (x, sample) in line[..8].iter_mut().enumerate() {
                let at = 8 * y + x;
                let (a, b) = (OWN[y][x], ABOVE_OR_BELOW[y][x]);
                let sum = u16::from(a) * u16::from(middle[at])
                    + u16::from(b) * u16::from(ends[y / 4][at])
                    + u16::from(8 - a - b) * u16::from(sides[x / 4][at]);
                *sample = ((sum + 4) >> 3) as u8;
            }
        }
    }
}

/// Smooths the edges of all blocks (Annex J). Quantisers are 0 for macroblocks that are only
/// copies. `quant_chroma` changes them for Cb and Cr.
pub fn filter(
    picture: &mut Picture<u8>,
    columns: usize,
    quants: &[u8],
    quant_chroma: impl Fn(u8) -> u8,
) {
    let rows = quants.len() / columns;
    let mut edges = Edges { picture };
    // The order makes a difference: what is on the left or above is finished only after all
    // edges around it were seen.
    for (index, &own) in quants.iter().enumerate() {
        let (column, row) = (index % columns, index / columns);
        let (x, y) = (16 * column, 16 * row);
        let is_last = row + 1 == rows;
        let left = if column > 0 { quants[index - 1] } else { 0 };
        for x in [x, x + 8] {
            edges.horizontal(0, x, y + 8, own);
        }
        if row > 0 {
            let above = quants[index - columns];
            let both = if own > 0 { own } else { above };
            for x in [x, x + 8] {
                edges.horizontal(0, x, y, both);
            }
            for plane in 1..3 {
                edges.horizontal(plane, x / 2, y / 2, quant_chroma(both));
            }
            edges.vertical(0, x + 8, y - 8, above);
            if column > 0 {
                let corner = quants[index - columns - 1];
                let both = if above > 0 { above } else { corner };
                edges.vertical(0, x, y - 8, both);
                for plane in 1..3 {
                    edges.vertical(plane, x / 2, y / 2 - 8, quant_chroma(both));
                }
            }
        }
        edges.vertical(0, x + 8, y, own);
        if is_last {
            edges.vertical(0, x + 8, y + 8, own);
        }
        if column > 0 {
            let both = if own > 0 { own } else { left };
            edges.vertical(0, x, y, both);
            if is_last {
                edges.vertical(0, x, y + 8, both);
                for plane in 1..3 {
                    edges.vertical(plane, x / 2, y / 2, quant_chroma(both));
                }
            }
        }
    }
}

struct Edges<'a> {
    picture: &'a mut Picture<u8>,
}

impl Edges<'_> {
    /// Filters 8 columns across the edge above the given place.
    fn horizontal(&mut self, plane: usize, x: usize, y: usize, quant: u8) {
        if quant > 0 {
            let plane = &mut self.picture.planes[plane];
            let start = (y - 2) * plane.width + x;
            let (first, rest) = plane.samples[start..].split_at_mut(plane.width);
            let (second, rest) = rest.split_at_mut(plane.width);
            let (third, fourth) = rest.split_at_mut(plane.width);
            for i in 0..8 {
                let samples = [&mut first[i], &mut second[i], &mut third[i], &mut fourth[i]];
                smooth(samples, quant);
            }
        }
    }

    /// Filters 8 rows across the edge to the left of the given place.
    fn vertical(&mut self, plane: usize, x: usize, y: usize, quant: u8) {
        if quant > 0 {
            let plane = &mut self.picture.planes[plane];
            let start = y * plane.width + x - 2;
            for row in plane.samples[start..].chunks_mut(plane.width).take(8) {
                let [a, b, c, d, ..] = row else {
                    unreachable!("the edge is inside of the picture");
                };
                smooth([a, b, c, d], quant);
            }
        }
    }
}

/// Changes two samples on each side of an edge.
#[inline]
fn smooth(samples: [&mut u8; 4], quant: u8) {
    let strength = i32::from(FILTER_STRENGTHS[usize::from(quant)]);
    let [a, b, c, d] = samples.each_ref().map(|sample| i32::from(**sample));
    let difference = (a - d + 4 * (c - b)) / 8;
    // Large differences are part of the picture.
    let size = difference.abs();
    let size = size.min(2 * strength - size).max(0);
    let change = size * difference.signum();
    let other = ((a - d) / 4).clamp(-size / 2, size / 2);
    let changed = [a - other, b + change, c - change, d + other];
    for (sample, value) in samples.into_iter().zip(changed) {
        *sample = value.clamp(0, 255) as u8;
    }
}
