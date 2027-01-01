//! Prediction of EVC blocks from other pictures.

use crate::avs2::motion::Vector;
use crate::picture::{Plane, Sample};

/// Filters for quarters of a sample.
const LUMA: [[i32; 6]; 4] = [
    [0, 0, 64, 0, 0, 0],
    [1, -5, 52, 20, -5, 1],
    [2, -10, 40, 40, -10, 2],
    [1, -5, 20, 52, -5, 1],
];

/// Filters for eighths of a sample.
const CHROMA: [[i32; 4]; 8] = [
    [0, 64, 0, 0],
    [-2, 58, 10, -2],
    [-4, 52, 20, -4],
    [-6, 46, 30, -6],
    [-8, 40, 40, -8],
    [-6, 30, 46, -6],
    [-4, 20, 52, -4],
    [-2, 10, 58, -2],
];

/// A predicted block without gaps between the rows.
pub type Prediction = [u16; 64 * 64];

/// Room for the samples that are needed for it.
pub type Room = [i32; (64 + 5) * (64 + 5)];

/// A block of luma samples.
#[derive(Clone, Copy)]
pub struct Place {
    pub x: usize,
    pub y: usize,
    pub size: usize,
}

/// Where a vector leads, in quarters of a sample. Blocks do not go further than 128 samples away
/// from the picture.
pub fn limit(place: Place, vector: Vector, picture: (usize, usize)) -> (i32, i32) {
    let limit = |start: usize, distance: i16, end: usize| {
        let at = 4 * start as i32 + i32::from(distance);
        at.clamp(-512, 4 * (end + 128 - place.size) as i32)
    };
    let x = limit(place.x, vector.x, picture.0);
    (x, limit(place.y, vector.y, picture.1))
}

/// Predicts a block of one plane. `place` and `picture` count luma samples in any case.
#[allow(clippy::too_many_arguments)]
pub fn predict<S: Sample>(
    target: &mut Prediction,
    room: &mut Room,
    plane: &Plane<S>,
    is_chroma: bool,
    place: Place,
    vector: Vector,
    picture: (usize, usize),
    bits: u32,
) {
    let (x, y) = limit(place, vector, picture);
    // If a limit takes away the parts of samples, the other direction is still rounded as if both
    // had a filter.
    let parts = [(x, vector.x), (y, vector.y)];
    if is_chroma {
        let filters = parts.map(|(at, v)| (v & 7 != 0).then(|| &CHROMA[at as usize & 7]));
        interpolate(
            target,
            room,
            plane,
            (x >> 3, y >> 3),
            filters,
            place.size / 2,
            bits,
        );
    } else {
        let filters = parts.map(|(at, v)| (v & 3 != 0).then(|| &LUMA[at as usize & 3]));
        interpolate(
            target,
            room,
            plane,
            (x >> 2, y >> 2),
            filters,
            place.size,
            bits,
        );
    }
}

fn interpolate<S: Sample, const TAPS: usize>(
    target: &mut Prediction,
    room: &mut Room,
    plane: &Plane<S>,
    (x, y): (i32, i32),
    [across, down]: [Option<&[i32; TAPS]>; 2],
    size: usize,
    bits: u32,
) {
    let most = (1 << bits) - 1;
    // With filters in both directions, the first one keeps more bits.
    let (first, half, second) = match across.is_some() && down.is_some() {
        true => (
            (bits - 8).min(4),
            1 << ((20 - bits).max(8) - 1),
            (20 - bits).max(8),
        ),
        false => (6, 0, 6),
    };
    let before = |filter: bool| if filter { TAPS as i32 / 2 - 1 } else { 0 };
    let (left, top) = (x - before(across.is_some()), y - before(down.is_some()));
    let width = size + if across.is_some() { TAPS - 1 } else { 0 };
    let height = size + if down.is_some() { TAPS - 1 } else { 0 };
    let mut line = [0i32; 64 + 8];
    for (number, row) in room.chunks_exact_mut(size).take(height).enumerate() {
        let source = (top + number as i32).clamp(0, plane.height as i32 - 1) as usize;
        let source = &plane.samples[source * plane.width..][..plane.width];
        let samples = match usize::try_from(left)
            .ok()
            .and_then(|left| source.get(left..left + width))
        {
            Some(samples) => samples.iter().map(|sample| sample.to_word().into()),
            None => {
                for (i, sample) in line[..width].iter_mut().enumerate() {
                    let at = (left + i as i32).clamp(0, plane.width as i32 - 1);
                    *sample = source[at as usize].to_word().into();
                }
                filter_row(row, &line[..width], across, first, most, down.is_some());
                continue;
            }
        };
        line.iter_mut()
            .zip(samples)
            .for_each(|(target, sample)| *target = sample);
        filter_row(row, &line[..width], across, first, most, down.is_some());
    }
    let Some(down) = down else {
        for (target, sample) in target.iter_mut().zip(&room[..size * size]) {
            *target = *sample as u16;
        }
        return;
    };
    for (number, target) in target.chunks_exact_mut(size).take(size).enumerate() {
        let rows: [&[i32]; TAPS] = std::array::from_fn(|i| &room[(number + i) * size..][..size]);
        for (x, target) in target.iter_mut().enumerate() {
            let sum: i32 = rows
                .iter()
                .zip(down)
                .map(|(row, factor)| row[x] * factor)
                .sum();
            *target = ((sum + half) >> second).clamp(0, most) as u16;
        }
    }
}

/// Filters a row, unless there is nothing to do in this direction.
#[inline(always)]
fn filter_row<const TAPS: usize>(
    target: &mut [i32],
    source: &[i32],
    filter: Option<&[i32; TAPS]>,
    shift: u32,
    most: i32,
    has_more: bool,
) {
    let Some(filter) = filter else {
        return target.copy_from_slice(source);
    };
    for (target, window) in target.iter_mut().zip(source.windows(TAPS)) {
        let sum: i32 = window
            .iter()
            .zip(filter)
            .map(|(sample, factor)| sample * factor)
            .sum();
        *target = sum >> shift;
        if !has_more {
            *target = (*target).clamp(0, most);
        }
    }
}

/// The mean of two predictions.
pub fn join(target: &mut [u16], other: &[u16]) {
    for (target, other) in target.iter_mut().zip(other) {
        *target = (*target + other + 1) >> 1;
    }
}
