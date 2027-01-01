//! Prediction of AVS3 blocks from other pictures.

use super::vectors::Precise;
use crate::avs2::motion::{CHROMA, LUMA, ROOM, Vector, interpolate};
use crate::picture::{Plane, Sample};

/// Filters for vectors with sixteenths of a sample.
const PRECISE_LUMA: [[i32; 8]; 16] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [0, 1, -3, 63, 4, -2, 1, 0],
    [-1, 2, -5, 62, 8, -3, 1, 0],
    [-1, 3, -8, 60, 13, -4, 1, 0],
    [-1, 4, -10, 58, 17, -5, 1, 0],
    [-1, 4, -11, 52, 26, -8, 3, -1],
    [-1, 3, -9, 47, 31, -10, 4, -1],
    [-1, 4, -11, 45, 34, -10, 4, -1],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [-1, 4, -10, 34, 45, -11, 4, -1],
    [-1, 4, -10, 31, 47, -9, 3, -1],
    [-1, 3, -8, 26, 52, -11, 4, -1],
    [0, 1, -5, 17, 58, -10, 4, -1],
    [0, 1, -4, 13, 60, -8, 3, -1],
    [0, 1, -3, 8, 62, -5, 2, -1],
    [0, 1, -2, 4, 63, -3, 1, 0],
];

/// The same for chroma, with half as many samples.
const PRECISE_CHROMA: [[i32; 4]; 32] = [
    [0, 64, 0, 0],
    [-1, 63, 2, 0],
    [-2, 62, 4, 0],
    [-2, 60, 7, -1],
    [-2, 58, 10, -2],
    [-3, 57, 12, -2],
    [-4, 56, 14, -2],
    [-4, 55, 15, -2],
    [-4, 54, 16, -2],
    [-5, 53, 18, -2],
    [-6, 52, 20, -2],
    [-6, 49, 24, -3],
    [-6, 46, 28, -4],
    [-5, 44, 29, -4],
    [-4, 42, 30, -4],
    [-4, 39, 33, -4],
    [-4, 36, 36, -4],
    [-4, 33, 39, -4],
    [-4, 30, 42, -4],
    [-4, 29, 44, -5],
    [-4, 28, 46, -6],
    [-3, 24, 49, -6],
    [-2, 20, 52, -6],
    [-2, 18, 53, -5],
    [-2, 16, 54, -4],
    [-2, 15, 55, -4],
    [-2, 14, 56, -4],
    [-2, 12, 57, -3],
    [-2, 10, 58, -2],
    [-1, 7, 60, -2],
    [0, 4, 62, -2],
    [0, 2, 63, -1],
];

/// The most rows and columns that are predicted at once.
const TILE: usize = 64;

/// Memory for the prediction.
pub struct Room {
    samples: [i32; ROOM],
    tile: [u16; TILE * TILE],
}

impl Room {
    pub fn new() -> Room {
        Room {
            samples: [0; ROOM],
            tile: [0; TILE * TILE],
        }
    }
}

/// A part of a plane.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Predicts a block of a plane that moves as a whole. There are no gaps between the rows of the
/// target.
pub fn predict<S: Sample>(
    target: &mut [u16],
    room: &mut Room,
    plane: &Plane<S>,
    is_chroma: bool,
    place: Place,
    vector: Vector,
    bits: u32,
) {
    for top in (0..place.height).step_by(TILE) {
        for left in (0..place.width).step_by(TILE) {
            let size = (
                (place.width - left).min(TILE),
                (place.height - top).min(TILE),
            );
            let shift = 2 + u32::from(is_chroma);
            let x = (((place.x + left) as i32) << shift) + i32::from(vector.x);
            let y = (((place.y + top) as i32) << shift) + i32::from(vector.y);
            let whole = (x >> shift, y >> shift);
            let mask = (1 << shift) - 1;
            let parts = (x & mask, y & mask);
            let Room { samples, tile } = room;
            if is_chroma {
                let filters = (&CHROMA[parts.0 as usize], &CHROMA[parts.1 as usize]);
                interpolate(tile, samples, plane, whole, parts, filters, size, bits);
            } else {
                let filters = (&LUMA[parts.0 as usize], &LUMA[parts.1 as usize]);
                interpolate(tile, samples, plane, whole, parts, filters, size, bits);
            }
            copy(target, place.width, (left, top), tile, size);
        }
    }
}

fn copy(
    target: &mut [u16],
    stride: usize,
    (left, top): (usize, usize),
    tile: &[u16],
    (width, height): (usize, usize),
) {
    let rows = target[top * stride..].chunks_mut(stride).take(height);
    for (row, source) in rows.zip(tile.chunks_exact(width)) {
        row[left..][..width].copy_from_slice(source);
    }
}

/// Predicts a block of a plane where parts with `part` samples in each direction of luma move in
/// their own ways. `place` counts samples of the plane.
pub fn predict_parts<S: Sample>(
    target: &mut [u16],
    room: &mut Room,
    plane: &Plane<S>,
    is_chroma: bool,
    place: Place,
    (vectors, part): (&[Precise], usize),
    bits: u32,
) {
    let Room { samples, tile } = room;
    if !is_chroma {
        let columns = place.width / part;
        for (index, vector) in vectors.iter().enumerate() {
            let (left, top) = (index % columns * part, index / columns * part);
            let x = (((place.x + left) as i32) << 4) + vector.x;
            let y = (((place.y + top) as i32) << 4) + vector.y;
            let (whole, parts) = ((x >> 4, y >> 4), (x & 15, y & 15));
            let filters = (
                &PRECISE_LUMA[parts.0 as usize],
                &PRECISE_LUMA[parts.1 as usize],
            );
            let size = (part, part);
            interpolate(tile, samples, plane, whole, parts, filters, size, bits);
            copy(target, place.width, (left, top), tile, size);
        }
        return;
    }
    // Here the parts always have 4x4 samples.
    let columns = place.width / 4;
    for top in 0..place.height / 4 {
        for left in 0..columns {
            let vector = if part == 8 {
                vectors[top * columns + left]
            } else {
                let at = 2 * top * 2 * columns + 2 * left;
                let four = [at, at + 1, at + 2 * columns, at + 2 * columns + 1];
                let mean = |value: fn(Precise) -> i32| {
                    let sum: i32 = four.iter().map(|&at| value(vectors[at])).sum();
                    (sum + 2) >> 2
                };
                Precise {
                    x: mean(|vector| vector.x),
                    y: mean(|vector| vector.y),
                }
            };
            let x = (((place.x + 4 * left) as i32) << 5) + vector.x;
            let y = (((place.y + 4 * top) as i32) << 5) + vector.y;
            let (whole, parts) = ((x >> 5, y >> 5), (x & 31, y & 31));
            let filters = (
                &PRECISE_CHROMA[parts.0 as usize],
                &PRECISE_CHROMA[parts.1 as usize],
            );
            let size = (4, 4);
            interpolate(tile, samples, plane, whole, parts, filters, size, bits);
            copy(target, place.width, (4 * left, 4 * top), tile, size);
        }
    }
}
