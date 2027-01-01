//! The filter for the edges of EVC blocks.

use super::block::{Canvas, LEFT_EDGE, TOP_EDGE, Unit};
use crate::avs2::motion::{NOTHING, Vector};
use crate::picture::{Plane, Sample};

/// How strong it is next to intra blocks, by quantizer.
#[rustfmt::skip]
pub const STRENGTHS: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 12, 12, 12, 12,
];

/// What a picture needs for it.
pub struct Settings<'a> {
    /// The quantizers of Cb and Cr by that of luma.
    pub chroma: [&'a [i32]; 2],
    pub bits: u32,
}

/// Filters all edges, first those between columns and then those between rows.
pub fn filter<S: Sample>(canvas: &mut Canvas<S>, settings: &Settings) {
    for (edge, is_row) in [(LEFT_EDGE, false), (TOP_EDGE, true)] {
        let columns = canvas.columns;
        for (at, unit) in canvas.units.iter().enumerate() {
            if unit.edges & edge == 0 {
                continue;
            }
            let other = &canvas.units[at - if is_row { columns } else { 1 }];
            let Some(less) = weakness(unit, other) else {
                continue;
            };
            let strength = |quantizer: i32| {
                let strength = STRENGTHS[quantizer.clamp(0, 51) as usize].saturating_sub(less);
                i32::from(strength) << (settings.bits - 8)
            };
            let (x, y) = (at % columns, at / columns);
            for (number, plane) in canvas.picture.planes.iter_mut().enumerate() {
                let (quantizer, size) = match number {
                    0 => (unit.quantizer.into(), 4),
                    _ => (settings.chroma[number - 1][usize::from(unit.quantizer)], 2),
                };
                let strength = strength(quantizer);
                if strength > 0 {
                    let place = (x * size, y * size);
                    smooth(plane, place, size, is_row, strength, settings.bits);
                }
            }
        }
    }
}

/// How much weaker the filter is than next to intra blocks, or nothing if it is off.
fn weakness(unit: &Unit, other: &Unit) -> Option<u8> {
    if unit.is_intra || other.is_intra {
        return Some(0);
    }
    if unit.is_coded || other.is_coded {
        return Some(1);
    }
    let (a, b) = (unit, other);
    debug_assert!(a.sources != [NOTHING; 2]);
    let is_far = if a.sources == b.sources {
        far(a.vectors[0], b.vectors[0]) || far(a.vectors[1], b.vectors[1])
    } else if a.sources == [b.sources[1], b.sources[0]] {
        far(a.vectors[0], b.vectors[1]) || far(a.vectors[1], b.vectors[0])
    } else {
        true
    };
    is_far.then_some(2)
}

/// Whether two vectors differ by a whole sample or more.
pub fn far(a: Vector, b: Vector) -> bool {
    i32::from(a.x).abs_diff(b.x.into()) >= 4 || i32::from(a.y).abs_diff(b.y.into()) >= 4
}

/// Filters `size` rows or columns. Luma has blocks with four samples, where two samples change
/// on each side, and chroma has one sample.
#[inline]
pub fn smooth<S: Sample>(
    plane: &mut Plane<S>,
    (x, y): (usize, usize),
    size: usize,
    is_row: bool,
    strength: i32,
    bits: u32,
) {
    let (step, next) = match is_row {
        true => (plane.width, 1),
        false => (1, plane.width),
    };
    let start = y * plane.width + x - 2 * step;
    for i in 0..size {
        let samples = &mut plane.samples[start + i * next..];
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| i32::from(samples[i * step].to_word()));
        let change = (a - 4 * b + 4 * c - d) / 8;
        // Large differences are no mistakes of the encoder.
        let limit = change.abs().min(2 * strength - change.abs()).max(0);
        let change = limit * change.signum();
        let mut set = |i: usize, value: i32| {
            samples[i * step] = S::from_word(value.clamp(0, (1 << bits) - 1) as u16);
        };
        set(1, b + change);
        set(2, c - change);
        if size == 4 {
            let outer = ((a - d) / 4).clamp(-(limit >> 1), limit >> 1);
            set(0, a - outer);
            set(3, d + outer);
        }
    }
}
