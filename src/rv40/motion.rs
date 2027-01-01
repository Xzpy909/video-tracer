//! Prediction from other pictures.
//!
//! Vectors are in thirds of a sample in RealVideo 3, and in quarters in RealVideo 4.

use crate::picture::{Lines, Picture};

/// What a macroblock is predicted as, for Y, Cb and Cr. Each row has 16 samples, and for Cb and
/// Cr only the first eight count.
pub type Prediction = [[u8; 256]; 3];

/// The factors for the samples from the one before on, in sixteenths, by the fraction.
const THIRDS: [[i32; 4]; 3] = [[0, 16, 0, 0], [-1, 12, 6, -1], [-1, 6, 12, -1]];

/// The same where both fractions are two thirds.
const TWO_THIRDS: [i32; 4] = [0, 6, 9, 1];

/// The factors for the samples from two before on, by the fraction, and the shift.
const QUARTERS: [([i32; 6], u32); 4] = [
    ([0, 0, 1, 0, 0, 0], 0),
    ([1, -5, 52, 20, -5, 1], 6),
    ([1, -5, 20, 20, -5, 1], 5),
    ([1, -5, 20, 52, -5, 1], 6),
];

/// What is added before the shift for Cb and Cr in RealVideo 4, by the quarters down and right.
const ROUNDS: [[i32; 4]; 4] = [
    [0, 16, 32, 16],
    [32, 28, 32, 28],
    [0, 32, 16, 32],
    [32, 28, 32, 28],
];

/// Predicts a part of a macroblock. `place` is where it is in the picture, `part` where it is in
/// the macroblock, and `size` is 8 or 16 both ways.
pub fn predict(
    target: &mut Prediction,
    source: &Picture<u8>,
    (x, y): (usize, usize),
    part: (usize, usize),
    size: (usize, usize),
    vector: [i16; 2],
    has_thirds: bool,
) {
    let vector = vector.map(i32::from);
    let (whole, fraction, chroma_whole, chroma_fraction, round);
    if has_thirds {
        let chroma = vector.map(|value| value / 2);
        whole = vector.map(|value| value.div_euclid(3));
        fraction = vector.map(|value| value.rem_euclid(3) as usize);
        chroma_whole = chroma.map(|value| value.div_euclid(3));
        chroma_fraction = chroma.map(|value| [0, 3, 5][value.rem_euclid(3) as usize]);
        round = 32;
    } else {
        let chroma = vector.map(|value| value / 2);
        whole = vector.map(|value| value >> 2);
        fraction = vector.map(|value| (value & 3) as usize);
        chroma_whole = chroma.map(|value| value >> 2);
        let quarters = chroma.map(|value| value & 3);
        // Two fractions have the same samples.
        let quarters = if quarters == [3; 2] { [2; 2] } else { quarters };
        chroma_fraction = quarters.map(|value| 2 * value);
        round = ROUNDS[quarters[1] as usize][quarters[0] as usize];
    }
    let place = [
        (x + part.0) as i32 + whole[0],
        (y + part.1) as i32 + whole[1],
    ];
    let at = 16 * part.1 + part.0;
    let view = source.planes[0].view(Lines::All);
    if fraction == [0; 2] {
        let mut room = [0; 256];
        let (block, stride) = view.block(place[0], place[1], size.0, size.1, &mut room);
        let rows = target[0][at..].chunks_mut(16).zip(block.chunks(stride));
        rows.take(size.1)
            .for_each(|(row, block)| row[..size.0].copy_from_slice(&block[..size.0]));
    } else if has_thirds {
        let mut room = [0; 19 * 19];
        let (left, top) = (place[0] - 1, place[1] - 1);
        let (width, height) = (size.0 + 3, size.1 + 3);
        let (block, stride) = view.block(left, top, width, height, &mut room);
        let [right, down] = match fraction {
            [2, 2] => [TWO_THIRDS; 2],
            _ => fraction.map(|fraction| THIRDS[fraction]),
        };
        let mut sums = [[0; 16]; 19];
        for (row, block) in sums.iter_mut().zip(block.chunks(stride)).take(height) {
            for (sum, samples) in row.iter_mut().zip(block.windows(4)).take(size.0) {
                *sum = (0..4).map(|i| right[i] * i32::from(samples[i])).sum();
            }
        }
        let rows = target[0][at..].chunks_mut(16).zip(sums.windows(4));
        for (row, sums) in rows.take(size.1) {
            for (x, sample) in row.iter_mut().enumerate().take(size.0) {
                let sum: i32 = (0..4).map(|i| down[i] * sums[i][x]).sum();
                *sample = ((sum + 128) >> 8).clamp(0, 255) as u8;
            }
        }
    } else {
        let mut room = [0; 21 * 21];
        let (left, top) = (place[0] - 2, place[1] - 2);
        let (width, height) = (size.0 + 5, size.1 + 5);
        let (block, stride) = view.block(left, top, width, height, &mut room);
        predict_quarters(&mut target[0][at..], (block, stride), size, fraction);
    }
    let size = (size.0 / 2, size.1 / 2);
    let part = (part.0 / 2, part.1 / 2);
    let left = (x / 2 + part.0) as i32 + chroma_whole[0];
    let top = (y / 2 + part.1) as i32 + chroma_whole[1];
    let [right, down] = chroma_fraction;
    let factors = [
        (8 - right) * (8 - down),
        right * (8 - down),
        (8 - right) * down,
        right * down,
    ];
    for (target, plane) in target[1..].iter_mut().zip(&source.planes[1..]) {
        let view = plane.view(Lines::All);
        let mut room = [0; 9 * 9];
        let (block, stride) = view.block(left, top, size.0 + 1, size.1 + 1, &mut room);
        let rows = target[16 * part.1 + part.0..].chunks_mut(16).take(size.1);
        for (y, row) in rows.enumerate() {
            let above = &block[y * stride..][..size.0 + 1];
            let below = &block[(y + 1) * stride..][..size.0 + 1];
            for (x, sample) in row.iter_mut().enumerate().take(size.0) {
                let sum = factors[0] * i32::from(above[x])
                    + factors[1] * i32::from(above[x + 1])
                    + factors[2] * i32::from(below[x])
                    + factors[3] * i32::from(below[x + 1]);
                *sample = ((sum + round) >> 6) as u8;
            }
        }
    }
}

/// The source starts two rows above the block, and two samples to the left.
fn predict_quarters(
    target: &mut [u8],
    (source, stride): (&[u8], usize),
    (width, height): (usize, usize),
    fraction: [usize; 2],
) {
    if fraction == [3; 2] {
        let rows = target.chunks_mut(16).take(height);
        for (y, row) in rows.enumerate() {
            let above = &source[(y + 2) * stride + 2..][..width + 1];
            let below = &source[(y + 3) * stride + 2..][..width + 1];
            for (x, sample) in row.iter_mut().enumerate().take(width) {
                let sum = [above[x], above[x + 1], below[x], below[x + 1]].map(u32::from);
                *sample = ((sum.iter().sum::<u32>() + 2) >> 2) as u8;
            }
        }
        return;
    }
    let mixed = |samples: [u8; 6], (factors, shift): ([i32; 6], u32)| -> u8 {
        let sum: i32 = (0..6).map(|i| factors[i] * i32::from(samples[i])).sum();
        ((sum + (1 << shift >> 1)) >> shift).clamp(0, 255) as u8
    };
    let (right, down) = (QUARTERS[fraction[0]], QUARTERS[fraction[1]]);
    let mut rows = [[0; 16]; 21];
    for (row, source) in rows.iter_mut().zip(source.chunks(stride)).take(height + 5) {
        if fraction[0] == 0 {
            row[..width].copy_from_slice(&source[2..][..width]);
            continue;
        }
        for (sample, samples) in row.iter_mut().zip(source.windows(6)).take(width) {
            *sample = mixed(samples.try_into().unwrap(), right);
        }
    }
    for (row, rows) in target.chunks_mut(16).zip(rows.windows(6)).take(height) {
        if fraction[1] == 0 {
            row[..width].copy_from_slice(&rows[2][..width]);
            continue;
        }
        for (x, sample) in row.iter_mut().enumerate().take(width) {
            *sample = mixed(std::array::from_fn(|i| rows[i][x]), down);
        }
    }
}

/// How two predictions are mixed: the factors for both, in units of 1/16384.
pub fn mix(a: &mut Prediction, b: &Prediction, weights: Option<[u32; 2]>) {
    for (a, b) in a.iter_mut().flatten().zip(b.iter().flatten()) {
        let (first, second) = (u32::from(*a), u32::from(*b));
        *a = match weights {
            None => (first + second + 1) >> 1,
            // With factors that can be divided by 512, nothing is lost before the sum.
            Some([x, y]) if (x | y) & 511 == 0 => {
                (x >> 9)
                    .wrapping_mul(first)
                    .wrapping_add((y >> 9).wrapping_mul(second))
                    .wrapping_add(16)
                    >> 5
            }
            Some([x, y]) => {
                ((x.wrapping_mul(first) >> 9) + (y.wrapping_mul(second) >> 9) + 16) >> 5
            }
        } as u8;
    }
}

/// Puts a macroblock into the picture.
pub fn store(picture: &mut Picture<u8>, (x, y): (usize, usize), prediction: &Prediction) {
    for (index, (plane, source)) in picture.planes.iter_mut().zip(prediction).enumerate() {
        let size = if index == 0 { 16 } else { 8 };
        let first = y * size * plane.width + x * size;
        let rows = plane.samples[first..].chunks_mut(plane.width);
        for (row, source) in rows.zip(source.chunks(16)).take(size) {
            row[..size].copy_from_slice(&source[..size]);
        }
    }
}
