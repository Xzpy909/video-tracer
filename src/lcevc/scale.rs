//! Makes pictures larger and sharper.

use super::header::{Scale, Settings};
use crate::picture::Plane;

/// Samples have 15 bits while they are worked on, and this stands for the middle of them.
pub const MIDDLE: i32 = 0x4000;

/// Makes a plane larger. Samples outside of it are the same as the nearest ones.
pub fn enlarge(source: &Plane<i16>, scale: Scale, settings: &Settings) -> Plane<i16> {
    let [near, nearest, next, far] = settings.filter.map(i32::from);
    let filter = [-near, nearest, next, -far];
    let (width, height) = (source.width, source.height);
    let count = if scale == Scale::Both { 2 } else { 1 };
    let mut samples = vec![0; 2 * width * count * height];
    // A row of the source with two more samples on each side.
    let mut padded = vec![0; width + 4];
    let mut columns = [vec![0; width], vec![0; width]];
    let rows = samples.chunks_exact_mut(2 * width * count);
    for (y, target) in rows.enumerate() {
        let rows = [-2, -1, 0, 1, 2].map(|change| {
            let y = y.saturating_add_signed(change).min(height - 1);
            &source.samples[y * width..][..width]
        });
        let (first, second) = target.split_at_mut(2 * width);
        if count == 1 {
            padded[2..width + 2].copy_from_slice(rows[2]);
            widen(&mut padded, first, filter, &mut columns);
        } else {
            let [a, b, c, d, e] = rows;
            blend(&mut padded[2..width + 2], [d, c, b, a], filter);
            widen(&mut padded, first, filter, &mut columns);
            blend(&mut padded[2..width + 2], [b, c, d, e], filter);
            widen(&mut padded, second, filter, &mut columns);
        }
        if settings.keeps_mean {
            keep_mean(rows[2], first, second);
        }
    }
    Plane {
        samples,
        width: 2 * width,
        height: count * height,
    }
}

/// Weighs the samples of four rows.
fn blend(target: &mut [i16], rows: [&[i16]; 4], filter: [i32; 4]) {
    let [a, b, c, d] = rows.map(|row| &row[..target.len()]);
    // Only filters that streams bring along can need more bits.
    if filter.iter().map(|factor| factor.abs()).sum::<i32>() >= 1 << 15 {
        for (x, target) in target.iter_mut().enumerate() {
            let samples = [a[x], b[x], c[x], d[x]].map(i64::from);
            let sum: i64 = (0..4).map(|i| i64::from(filter[i]) * samples[i]).sum();
            let limits = (-i64::from(MIDDLE), i64::from(MIDDLE) - 1);
            *target = ((sum + (1 << 13)) >> 14).clamp(limits.0, limits.1) as i16;
        }
        return;
    }
    // Processors multiply numbers with 16 bits much faster.
    let filter = filter.map(|factor| factor as i16);
    let multiply = |i: usize, sample: i16| i32::from(filter[i]) * i32::from(sample);
    for (x, target) in target.iter_mut().enumerate() {
        let sum = multiply(0, a[x]) + multiply(1, b[x]) + multiply(2, c[x]) + multiply(3, d[x]);
        *target = ((sum + (1 << 13)) >> 14).clamp(-MIDDLE, MIDDLE - 1) as i16;
    }
}

/// Doubles the width of a row. `columns` is space for the even and the odd samples.
fn widen(
    padded: &mut [i16],
    target: &mut [i16],
    filter: [i32; 4],
    [even, odd]: &mut [Vec<i16>; 2],
) {
    let end = padded.len() - 2;
    let edges = (padded[2], padded[end - 1]);
    padded[..2].fill(edges.0);
    padded[end..].fill(edges.1);
    let [a, b, c, d, e] = [0, 1, 2, 3, 4].map(|start| &padded[start..]);
    blend(even, [d, c, b, a], filter);
    blend(odd, [b, c, d, e], filter);
    let samples = even.iter().zip(&*odd);
    for (pair, (even, odd)) in target.as_chunks_mut().0.iter_mut().zip(samples) {
        *pair = [*even, *odd];
    }
}

/// Moves the samples that come from the same one, so that their mean is that one.
fn keep_mean(source: &[i16], first: &mut [i16], second: &mut [i16]) {
    let add = |sample: &mut i16, change: i32| {
        *sample = (i32::from(*sample) + change).clamp(-32768, 32767) as i16;
    };
    for (x, sample) in source.iter().enumerate() {
        let sum = |row: &[i16]| i32::from(row[2 * x]) + i32::from(row[2 * x + 1]);
        let mean = match second.is_empty() {
            true => (sum(first) + 1) >> 1,
            false => (sum(first) + sum(second) + 2) >> 2,
        };
        let change = i32::from(*sample) - mean;
        add(&mut first[2 * x], change);
        add(&mut first[2 * x + 1], change);
        if !second.is_empty() {
            add(&mut second[2 * x], change);
            add(&mut second[2 * x + 1], change);
        }
    }
}

/// Makes the differences between neighbors larger, by some hundredths. Samples at the edges
/// stay as they are.
pub fn sharpen(plane: &mut Plane<u16>, hundredths: u32, bits: u32) {
    let (width, height) = (plane.width, plane.height);
    if width < 3 || height < 3 {
        return;
    }
    let strength = (hundredths as f32 * 0.01 * 65535.0) as i32;
    let most = (1 << bits) - 1;
    let mut above = plane.samples[..width].to_vec();
    for y in 1..height - 1 {
        let (row, below) = plane.samples[y * width..].split_at_mut(width);
        let old = row.to_vec();
        for (x, near) in old.windows(3).enumerate() {
            let [left, sample, right] = [near[0], near[1], near[2]].map(i32::from);
            let others = left + right + i32::from(above[x + 1]) + i32::from(below[x + 1]);
            let change = (strength * (4 * sample - others) + (1 << 15)) >> 16;
            row[x + 1] = (sample + change).clamp(0, most) as u16;
        }
        above = old;
    }
}
