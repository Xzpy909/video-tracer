//! Prediction from other pictures, the transform, and the filter for edges.

use crate::picture::{Lines, Picture, Plane};

use super::header::Filter;
use super::modes::Vector;
use super::tables::FILTERS;

/// Predicts a block of `N` samples both ways. The vector is in eighths of a sample.
pub fn predict<const N: usize>(
    source: &Plane<u8>,
    target: &mut Plane<u8>,
    (x, y): (usize, usize),
    vector: [i32; 2],
) {
    let [across, down] = vector.map(|part| (part & 7) as usize);
    let (left, above) = (x as i32 + (vector[0] >> 3), y as i32 + (vector[1] >> 3));
    let mut room = [0; 21 * 21];
    let view = source.view(Lines::All);
    let (source, source_stride) = view.block(left - 2, above - 2, N + 5, N + 5, &mut room);
    let stride = target.width;
    let target = target.samples[y * stride + x..].chunks_mut(stride);

    // All rows that are needed, with those around.
    let mut rows = [[0; N]; 21];
    let filter = &FILTERS[across];
    for (row, source) in rows[..N + 5].iter_mut().zip(source.chunks(source_stride)) {
        if across == 0 {
            row.copy_from_slice(&source[2..][..N]);
        } else {
            let source = &source[..N + 5];
            *row = std::array::from_fn(|x| mix(std::array::from_fn(|i| source[x + i]), filter));
        }
    }
    let filter = &FILTERS[down];
    for (target, rows) in target.zip(rows[..N + 5].windows(6)) {
        let row = match down {
            0 => rows[2],
            _ => std::array::from_fn(|x| mix(std::array::from_fn(|i| rows[i][x]), filter)),
        };
        target[..N].copy_from_slice(&row);
    }
}

#[inline(always)]
fn mix(samples: [u8; 6], filter: &[i16; 6]) -> u8 {
    let products = samples.iter().zip(filter);
    let sum: i32 = products.map(|(&s, &f)| i32::from(s) * i32::from(f)).sum();
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

/// Predicts a macroblock with a vector for each 4x4 block.
pub fn predict_all(
    source: &Picture<u8>,
    target: &mut Picture<u8>,
    (column, row): (usize, usize),
    vectors: &[Vector; 16],
    is_split: bool,
) {
    let place = |size: usize, x: usize, y: usize| (size * column + x, size * row + y);
    let [luma, chroma @ ..] = &mut target.planes[..] else {
        return;
    };
    let chroma = chroma.iter_mut().zip(&source.planes[1..]);
    let vectors = vectors.map(|vector| vector.map(i32::from));
    if !is_split {
        let vector = vectors[0];
        let twice = vector.map(|part| 2 * part);
        predict::<16>(&source.planes[0], luma, place(16, 0, 0), twice);
        for (target, source) in chroma {
            predict::<8>(source, target, place(8, 0, 0), vector);
        }
        return;
    }
    for (index, vector) in vectors.iter().enumerate() {
        let place = place(16, index % 4 * 4, index / 4 * 4);
        predict::<4>(&source.planes[0], luma, place, vector.map(|part| 2 * part));
    }
    for (target, source) in chroma {
        for index in 0..4 {
            let (x, y) = (index % 2, index / 2);
            let first = 8 * y + 2 * x;
            let vector = [0, 1].map(|part| {
                let sum: i32 = [0, 1, 4, 5].map(|i| vectors[first + i][part]).iter().sum();
                // Halves are rounded away from zero.
                (sum + 2 - i32::from(sum < 0)) >> 2
            });
            predict::<4>(source, target, place(8, 4 * x, 4 * y), vector);
        }
    }
}

/// One direction of the transform.
fn transform_line([a, b, c, d]: [i32; 4], round: i32, shift: u32) -> [i32; 4] {
    // Sensible streams do not need more than 32 bits.
    let even = [a.wrapping_add(c), a.wrapping_sub(c)]
        .map(|sum| sum.wrapping_mul(23170).wrapping_add(round));
    let odd = [
        b.wrapping_mul(30274).wrapping_add(d.wrapping_mul(12540)),
        b.wrapping_mul(12540).wrapping_sub(d.wrapping_mul(30274)),
    ];
    let result = [
        even[0].wrapping_add(odd[0]),
        even[1].wrapping_add(odd[1]),
        even[1].wrapping_sub(odd[1]),
        even[0].wrapping_sub(odd[0]),
    ];
    result.map(|value| value >> shift)
}

#[cfg(test)]
thread_local! {
    /// Whether anything needed more than 16 bits between both directions of the transform.
    pub static HAS_OVERFLOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Both directions of the transform.
pub fn transform(block: &[i16; 16]) -> [i16; 16] {
    let mut rows = [[0; 4]; 4];
    for (row, values) in rows.iter_mut().zip(block.as_chunks::<4>().0) {
        *row = transform_line(values.map(i32::from), 0, 14);
        #[cfg(test)]
        if row.iter().any(|&value| i16::try_from(value).is_err()) {
            HAS_OVERFLOW.set(true);
        }
    }
    let columns: [[i32; 4]; 4] =
        std::array::from_fn(|x| transform_line(rows.map(|row| row[x]), 0x20000, 18));
    std::array::from_fn(|index| columns[index % 4][index / 4] as i16)
}

/// Adds the coefficients to 4x4 samples.
pub fn add(plane: &mut Plane<u8>, x: usize, y: usize, block: &[i16; 16]) {
    let rows = plane.samples[y * plane.width + x..].chunks_mut(plane.width);
    for (row, values) in rows.zip(transform(block).as_chunks::<4>().0) {
        for (sample, &value) in row.iter_mut().zip(values) {
            *sample = (i32::from(*sample) + i32::from(value)).clamp(0, 255) as u8;
        }
    }
}

/// Makes luma lighter or darker.
pub fn fade(plane: &mut Plane<u8>, [more, factor]: [i32; 2]) {
    let values: [u8; 256] = std::array::from_fn(|sample| {
        let sample = sample as i32;
        (sample + ((sample * factor) >> 8) + more).clamp(0, 255) as u8
    });
    for sample in &mut plane.samples {
        *sample = values[usize::from(*sample)];
    }
}

/// How much samples may differ at an edge.
#[derive(Clone, Copy)]
struct Limits {
    /// Right at the edge.
    edge: i32,
    /// Between the others.
    inner: i32,
    /// More than this is a strong change, where fewer samples are smoothed.
    strong: i32,
}

/// Smooths all edges of a picture.
pub fn smooth(picture: &mut Picture<u8>, filter: Filter, is_key: bool) {
    let level = i32::from(filter.level);
    if level == 0 {
        return;
    }
    let sharpness = i32::from(filter.sharpness);
    let mut inner = level;
    if sharpness > 0 {
        inner = (inner >> ((sharpness + 3) >> 2)).min(9 - sharpness);
    }
    let inner = inner.max(1);
    let strong = match (level, is_key) {
        (..15, _) => 0,
        (..20, _) => 1,
        (..40, true) => 1,
        (..40, false) | (_, true) => 2,
        (_, false) => 3,
    };
    let limits = |edge: i32| Limits {
        edge,
        inner,
        strong,
    };
    let columns = picture.planes[0].width / 16;
    let rows = picture.planes[0].height / 16;
    for index in 0..columns * rows {
        let (column, row) = (index % columns, index / columns);
        for (number, plane) in picture.planes.iter_mut().enumerate() {
            let size = if number == 0 { 16 } else { 8 };
            let stride = plane.width;
            let first = size * (row * stride + column);
            let samples = &mut plane.samples[..];
            if filter.is_simple {
                if number > 0 {
                    continue;
                }
                let small = 2 * level + inner;
                let mut edge = |start: usize, across: usize, along: usize, limit: i32| {
                    for i in 0..16 {
                        smooth_simple(samples, start + i * along, across, limit);
                    }
                };
                for (across, along, is_there) in [(1, stride, column > 0), (stride, 1, row > 0)] {
                    if is_there {
                        edge(first, across, along, small + 4);
                    }
                    for place in [4, 8, 12] {
                        edge(first + place * across, across, along, small);
                    }
                }
                continue;
            }
            let between = limits(level + 2);
            let within = limits(if number == 0 { level } else { 2 * level });
            let mut edge = |start: usize, across: usize, along: usize, limits, is_within| {
                for i in 0..size {
                    smooth_line(samples, start + i * along, across, limits, is_within);
                }
            };
            if column > 0 {
                edge(first, 1, stride, between, false);
            }
            if row > 0 {
                edge(first, stride, 1, between, false);
            }
            for (across, along) in [(stride, 1), (1, stride)] {
                for place in (4..size).step_by(4) {
                    edge(first + place * across, across, along, within, true);
                }
            }
        }
    }
}

fn clip(value: i32) -> i32 {
    value.clamp(-128, 127)
}

/// Smooths the samples right at an edge, and returns by how much the one after it changed.
#[inline(always)]
fn change(samples: &mut [u8], start: usize, step: usize, is_strong: bool) -> i32 {
    let get = |samples: &[u8], place: usize| i32::from(samples[place]);
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| get(samples, start + i * step - 2 * step));
    let mut difference = 3 * (c - b);
    if is_strong {
        difference += clip(a - d);
    }
    let difference = clip(difference);
    let after = (difference + 4).min(127) >> 3;
    let before = after - i32::from(difference & 7 == 4);
    samples[start - step] = (b + before).clamp(0, 255) as u8;
    samples[start] = (c - after).clamp(0, 255) as u8;
    after
}

fn smooth_simple(samples: &mut [u8], start: usize, step: usize, limit: i32) {
    if samples[start].abs_diff(samples[start - step]) as i32 <= limit {
        change(samples, start, step, true);
    }
}

/// Smooths the samples across an edge. `start` is the first one after it.
#[inline(always)]
fn smooth_line(samples: &mut [u8], start: usize, step: usize, limits: Limits, is_within: bool) {
    let line: [i32; 8] = std::array::from_fn(|i| samples[start + i * step - 4 * step].into());
    let differs = |i: usize| (line[i + 1] - line[i]).abs();
    if differs(3) > limits.edge
        || [0, 1, 2, 4, 5, 6]
            .iter()
            .any(|&i| differs(i) > limits.inner)
    {
        return;
    }
    let is_strong = differs(2) > limits.strong || differs(4) > limits.strong;
    if is_strong {
        change(samples, start, step, true);
    } else if is_within {
        let after = change(samples, start, step, false);
        let more = (after + 1) >> 1;
        samples[start - 2 * step] = (line[2] + more).clamp(0, 255) as u8;
        samples[start + step] = (line[5] - more).clamp(0, 255) as u8;
    } else {
        let difference = clip(clip(line[2] - line[5]) + 3 * (line[4] - line[3]));
        for (distance, factor) in [27, 18, 9].into_iter().enumerate() {
            let change = (factor * difference + 63) >> 7;
            let (before, after) = (3 - distance, 4 + distance);
            samples[start - (distance + 1) * step] = (line[before] + change).clamp(0, 255) as u8;
            samples[start + distance * step] = (line[after] - change).clamp(0, 255) as u8;
        }
    }
}
