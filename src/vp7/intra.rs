//! Prediction from the samples around a block. Outside of the picture, they all count as 128.

use crate::picture::Plane;

use super::modes::Mode;

/// Predicts a whole block of luma with 16 samples each way, or one of chroma with 8.
pub fn predict<const N: usize>(plane: &mut Plane<u8>, x: usize, y: usize, mode: Mode) {
    let stride = plane.width;
    let first = y * stride + x;
    let samples = &mut plane.samples;
    let mut above = [128; N];
    let mut left = [128; N];
    let mut corner = 128;
    if y > 0 {
        above.copy_from_slice(&samples[first - stride..][..N]);
    }
    if x > 0 {
        left = std::array::from_fn(|row| samples[first + row * stride - 1]);
    }
    if x > 0 && y > 0 {
        corner = samples[first - stride - 1];
    }
    let sum = |line: &[u8; N]| line.iter().map(|&sample| u32::from(sample)).sum::<u32>();
    let half = N as u32 / 2;
    let mean = match (y > 0, x > 0) {
        (true, true) => (sum(&above) + sum(&left) + 2 * half) / (4 * half),
        (true, false) => (sum(&above) + half) / (2 * half),
        (false, true) => (sum(&left) + half) / (2 * half),
        (false, false) => 128,
    };
    for (row, left) in samples[first..].chunks_mut(stride).zip(left) {
        let row: &mut [u8; N] = row.first_chunk_mut().unwrap();
        *row = match mode {
            Mode::Mean => [mean as u8; N],
            Mode::Left => [left; N],
            Mode::Above => above,
            Mode::Gradient => {
                let change = i16::from(left) - i16::from(corner);
                above.map(|above| (i16::from(above) + change).clamp(0, 255) as u8)
            }
        };
    }
}

/// Predicts 4x4 samples. `right` has those above, but to the right of the block.
pub fn predict_small(plane: &mut Plane<u8>, x: usize, y: usize, mode: u8, right: [u8; 4]) {
    let stride = plane.width;
    let first = y * stride + x;
    let samples = &mut plane.samples;
    // From the last row on the left up to the corner, and then to the right.
    let mut line = [128; 13];
    if x > 0 {
        for (row, sample) in line[..4].iter_mut().rev().enumerate() {
            *sample = samples[first + row * stride - 1].into();
        }
    }
    if x > 0 && y > 0 {
        line[4] = samples[first - stride - 1].into();
    }
    if y > 0 {
        for (sample, &above) in line[5..9].iter_mut().zip(&samples[first - stride..]) {
            *sample = above.into();
        }
    }
    for (sample, right) in line[9..].iter_mut().zip(right) {
        *sample = right.into();
    }

    // The means of two and of three samples, from the first of them on.
    let two = |i: usize| (line[i] + line[i + 1] + 1) >> 1;
    let three = |i: usize| (line[i] + 2 * line[i + 1] + line[i + 2] + 2) >> 2;
    let value = |x: usize, y: usize| -> u16 {
        match mode {
            0 => three(4 + x),
            1 => match y {
                3 => (line[1] + 3 * line[0] + 2) >> 2,
                _ => three(2 - y),
            },
            2 => (line[..4].iter().sum::<u16>() + line[5..9].iter().sum::<u16>() + 4) >> 3,
            3 => match x + y {
                6 => (line[11] + 3 * line[12] + 2) >> 2,
                i => three(5 + i),
            },
            4 => three(3 + x - y),
            5 => match (x, y) {
                (0, 2) => three(2),
                (0, 3) => three(1),
                _ if y.is_multiple_of(2) => two(4 + x - y / 2),
                _ => three(3 + x - y / 2),
            },
            6 => match (y, x) {
                (0, 2) => three(4),
                (0, 3) => three(5),
                _ if x.is_multiple_of(2) => two(3 + x / 2 - y),
                _ => three(3 + x / 2 - y),
            },
            7 => match (x, y) {
                (3, 2) => three(9),
                (3, 3) => three(10),
                _ if y.is_multiple_of(2) => two(5 + x + y / 2),
                _ => three(5 + x + y / 2),
            },
            8 => match x + 2 * y {
                i @ (0 | 2 | 4) => two(2 - i / 2),
                i @ (1 | 3) => three(1 - i / 2),
                5 => (line[1] + 3 * line[0] + 2) >> 2,
                _ => line[0],
            },
            _ => (line[5 + x] + line[3 - y]).saturating_sub(line[4]).min(255),
        }
    };
    let rows: [[u8; 4]; 4] = std::array::from_fn(|y| std::array::from_fn(|x| value(x, y) as u8));
    for (row, values) in samples[first..].chunks_mut(stride).zip(rows) {
        row[..4].copy_from_slice(&values);
    }
}
