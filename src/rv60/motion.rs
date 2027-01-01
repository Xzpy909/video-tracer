//! Vectors, and prediction from other pictures.

use std::array;

use crate::picture::{Lines, Picture, View};

pub type Vector = [i16; 2];

/// Which pictures a block is predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    #[default]
    None,
    /// The last one, or the one before in B pictures.
    First,
    /// The one before the last. Not in B pictures.
    Older,
    /// The one that is shown later.
    Later,
    Both,
}

impl Source {
    fn is_first(self) -> bool {
        matches!(self, Source::First | Source::Both)
    }

    pub fn has(self, direction: usize) -> bool {
        match self {
            Source::None => false,
            Source::First | Source::Older => direction == 0,
            Source::Later => direction == 1,
            Source::Both => true,
        }
    }

    /// Whether the vector of another block helps to predict one of this kind.
    fn fits(self, other: Source, direction: usize) -> bool {
        match direction {
            0 => self == other || self.is_first() && other.is_first(),
            _ => other.has(1),
        }
    }
}

/// How a block is predicted. The second vector is for the later picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Motion {
    pub source: Source,
    pub vectors: [Vector; 2],
}

impl Motion {
    /// Adds the vectors that are expected after those nearby.
    pub fn predict<'a>(self, near: impl Iterator<Item = &'a Motion> + Clone) -> Motion {
        let vectors = array::from_fn(|direction| {
            let vector = self.vectors[direction];
            if !self.source.has(direction) {
                return vector;
            }
            let mut found = [[0; 2]; 3];
            let mut count = 0;
            for other in near.clone() {
                if self.source.fits(other.source, direction) {
                    found[count] = other.vectors[direction];
                    count += 1;
                }
            }
            array::from_fn(|i| {
                let [a, b, c] = found.map(|vector| vector[i]);
                let expected = match count {
                    2 => ((i32::from(a) + i32::from(b)) >> 1) as i16,
                    3 => a.max(b).min(a.min(b).max(c)),
                    _ => a,
                };
                vector[i].wrapping_add(expected)
            })
        });
        Motion { vectors, ..self }
    }

    /// Whether there is an edge between two blocks that the filter has to smooth.
    pub fn is_far_from(&self, other: &Motion) -> bool {
        if self.source != other.source {
            return true;
        }
        let directions = (0..2).filter(|&direction| self.source.has(direction));
        let differences = directions.flat_map(|direction| {
            let [a, b] = [self, other].map(|motion| motion.vectors[direction]);
            [0, 1].map(|i| (i32::from(a[i]) - i32::from(b[i])).abs())
        });
        differences.sum::<i32>() > 4
    }
}

/// The weights for a quarter, a half and three quarters, and how many bits their sum has.
const WEIGHTS: [([i32; 6], u32); 3] = [
    ([1, -5, 52, 20, -5, 1], 6),
    ([1, -5, 20, 20, -5, 1], 5),
    ([1, -5, 20, 52, -5, 1], 6),
];

/// Filters along a row or column. `source` starts two samples before the first one.
#[inline(always)]
fn filter<const WIDTH: usize>(
    output: &mut [[u8; WIDTH]],
    (source, stride): (&[u8], usize),
    step: usize,
    part: usize,
    width: usize,
) {
    let (weights, shift) = WEIGHTS[part - 1];
    for (y, row) in output.iter_mut().enumerate() {
        let source = &source[y * stride..];
        let lines: [&[u8]; 6] = array::from_fn(|i| &source[i * step..][..width]);
        for (x, sample) in row[..width].iter_mut().enumerate() {
            let sum: i32 = (0..6).map(|i| weights[i] * i32::from(lines[i][x])).sum();
            *sample = ((sum + (1 << (shift - 1))) >> shift).clamp(0, 255) as u8;
        }
    }
}

/// A block that was predicted, with up to 64x64 samples.
type Room = [[u8; 64]; 69];

#[inline(always)]
fn luma(
    source: View,
    (x, y): (usize, usize),
    (width, height): (usize, usize),
    vector: Vector,
    output: &mut Room,
) {
    let [right, down] = vector.map(|part| (part & 3) as usize);
    let mut room = [0; 69 * 69];
    let (block, stride) = source.block(
        x as i32 + i32::from(vector[0] >> 2) - 2,
        y as i32 + i32::from(vector[1] >> 2) - 2,
        width + 5,
        height + 5,
        &mut room,
    );
    match (right, down) {
        (0, 0) => {
            let rows = block[2 * stride + 2..].chunks(stride);
            for (output, row) in output[..height].iter_mut().zip(rows) {
                output[..width].copy_from_slice(&row[..width]);
            }
        }
        (_, 0) => filter(
            &mut output[..height],
            (&block[2 * stride..], stride),
            1,
            right,
            width,
        ),
        (0, _) => filter(
            &mut output[..height],
            (&block[2..], stride),
            stride,
            down,
            width,
        ),
        (3, 3) => {
            let rows = block[2 * stride + 2..].chunks(stride);
            let pairs = rows.clone().zip(rows.skip(1));
            for (output, (row, below)) in output[..height].iter_mut().zip(pairs) {
                for (x, sample) in output[..width].iter_mut().enumerate() {
                    let sum = [row[x], row[x + 1], below[x], below[x + 1]].map(u16::from);
                    *sample = ((sum.iter().sum::<u16>() + 2) >> 2) as u8;
                }
            }
        }
        _ => {
            let mut rows: Room = [[0; 64]; 69];
            filter(&mut rows[..height + 5], (block, stride), 1, right, width);
            filter(
                &mut output[..height],
                (rows.as_flattened(), 64),
                64,
                down,
                width,
            );
        }
    }
}

#[inline(always)]
fn chroma(
    source: View,
    (x, y): (usize, usize),
    (width, height): (usize, usize),
    vector: Vector,
    output: &mut Room,
) {
    let vector = vector.map(|part| part / 2);
    let [right, mut down] = vector.map(|part| (part & 3) as u16);
    if (right, down) == (3, 3) {
        // All decoders do this, although it is not what one would expect.
        down = 2;
    }
    let mut room = [0; 33 * 33];
    let (block, stride) = source.block(
        x as i32 + i32::from(vector[0] >> 2),
        y as i32 + i32::from(vector[1] >> 2),
        width + 1,
        height + 1,
        &mut room,
    );
    let weights = [
        (4 - right) * (4 - down),
        right * (4 - down),
        (4 - right) * down,
        right * down,
    ];
    let rows = block.chunks(stride);
    for (output, (row, below)) in output[..height]
        .iter_mut()
        .zip(rows.clone().zip(rows.skip(1)))
    {
        let row = &row[..=width];
        let below = &below[..=width];
        for (x, sample) in output[..width].iter_mut().enumerate() {
            let samples = [row[x], row[x + 1], below[x], below[x + 1]].map(u16::from);
            let sum: u16 = (0..4).map(|i| weights[i] * samples[i]).sum();
            *sample = ((sum + 8) >> 4) as u8;
        }
    }
}

/// Predicts a block of all planes. The place and the size are those in luma. With `is_second`
/// the block becomes the mean of this one and what was there.
pub fn predict(
    picture: &mut Picture<u8>,
    source: &Picture<u8>,
    place: (usize, usize),
    size: (usize, usize),
    vector: Vector,
    is_second: bool,
) {
    let mut room: Room = [[0; 64]; 69];
    for (index, (plane, source)) in picture.planes.iter_mut().zip(&source.planes).enumerate() {
        let shift = usize::from(index > 0);
        let (x, y) = (place.0 >> shift, place.1 >> shift);
        let (width, height) = (size.0 >> shift, size.1 >> shift);
        let source = source.view(Lines::All);
        match index {
            0 => luma(source, (x, y), (width, height), vector, &mut room),
            _ => chroma(source, (x, y), (width, height), vector, &mut room),
        }
        let rows = plane.samples[y * plane.width + x..].chunks_mut(plane.width);
        for (row, predicted) in rows.zip(&room[..height]) {
            let row = &mut row[..width];
            let predicted = &predicted[..width];
            if !is_second {
                row.copy_from_slice(predicted);
                continue;
            }
            for (sample, &other) in row.iter_mut().zip(predicted) {
                *sample = ((u16::from(*sample) + u16::from(other)) >> 1) as u8;
            }
        }
    }
}
