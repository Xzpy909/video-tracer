//! MidiVid 3.0, with blocks of 8x8 samples as in JPEG, and motion.

use std::num::Wrapping;

use super::*;
use crate::bits::BitReader;
use crate::picture::{ChromaFormat, Plane};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

#[rustfmt::skip]
const WEIGHTS: [[i32; 64]; 2] = [
    [
        12, 12, 15, 19, 25, 34, 40, 48,
        12, 12, 18, 22, 27, 44, 47, 46,
        17, 18, 21, 26, 35, 46, 52, 47,
        18, 20, 24, 28, 40, 61, 59, 51,
        20, 24, 32, 43, 50, 72, 72, 63,
        25, 31, 42, 48, 58, 72, 81, 75,
        38, 46, 54, 61, 71, 84, 88, 85,
        50, 61, 65, 68, 79, 78, 86, 91,
    ],
    [
        12, 16, 24, 47, 99, 99, 99, 99,
        16, 21, 26, 66, 99, 99, 99, 99,
        24, 26, 56, 99, 99, 99, 99, 99,
        47, 66, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

/// The transform needs these factors, which have 28 bits after the point.
const FACTORS: [i64; 8] = [
    268_435_456,
    372_330_673,
    350_727_825,
    315_646_704,
    268_435_456,
    210_908_384,
    145_276_222,
    74_061_176,
];

/// The order of the coefficients, which is not quite the usual one.
const ORDER: [u8; 64] = {
    let mut order = ZIGZAG;
    order.swap(3, 4);
    order
};

/// How many bits the size of a number has. The sizes are 0 to 11, and smaller ones come first.
const LENGTHS: [u8; 12] = [2, 2, 3, 3, 3, 4, 5, 6, 7, 8, 9, 9];

/// The codes for the sizes: the bits, the length and the size.
pub(super) fn codes() -> Vec<(u32, u8, u16)> {
    let mut next = 0;
    let codes = LENGTHS.iter().enumerate().map(|(size, &length)| {
        let code = next >> (9 - length);
        next += 1 << (9 - length);
        (code, length, size as u16)
    });
    codes.collect()
}

pub(super) fn weights(quality: i32) -> [[i32; 64]; 2] {
    let scale = match quality {
        ..50 => 5000 / quality.max(1),
        _ => 200 - 2 * quality.min(100),
    };
    let factor = |at: usize| ((FACTORS[at % 8] * FACTORS[at / 8] + (1 << 41)) >> 42) as i32;
    WEIGHTS.map(|weights| {
        std::array::from_fn(|at| {
            let weight = ((weights[at] * scale + 50) / 100).clamp(1, 0x7fff);
            ((factor(at) * weight + 0x800) >> 12) as i16 as i32
        })
    })
}

/// Transforms eight numbers.
fn transform(block: &mut [i32; 64], start: usize, step: usize) {
    let [a, b, c, d, e, f, g, h] = std::array::from_fn(|at| Wrapping(block[start + at * step]));
    let scale = |value: Wrapping<i32>, by: i32| (value * Wrapping(by)) >> 8;
    let (sum, difference, outer) = (a + e, a - e, c + g);
    let inner = scale(c - g, 362) - outer;
    let even = [
        sum + outer,
        difference + inner,
        difference - inner,
        sum - outer,
    ];
    let (middle, sides) = (f + d, b + h);
    let turned = scale(b - h + f - d, 473);
    let first = middle + sides;
    let second = scale(f - d, -669) - first + turned;
    let third = scale(sides - middle, 362) - second;
    let fourth = turned - scale(b - h, 277) - third;
    let odd = [first, second, third, fourth];
    for (at, (even, odd)) in even.into_iter().zip(odd).enumerate() {
        block[start + at * step] = (even + odd).0;
        block[start + (7 - at) * step] = (even - odd).0;
    }
}

/// Reads a list of numbers. Zeros can be left out.
fn read_numbers(bits: &mut BitReader, codes: &Vlc, count: usize) -> Result<Vec<i32>> {
    let mut numbers = vec![0; count];
    let mut at = 0;
    while at < count {
        let size = codes.read(bits)?;
        if size == 0 {
            at += match bits.flag() {
                true => bits.take(6) as usize + 9,
                false => bits.take(3) as usize + 1,
            };
            continue;
        }
        // The first bit is the sign, and the highest bit is not stored.
        let size = u32::from(size) - 1;
        let is_negative = bits.flag();
        let value = (1 << size | bits.take(size)) as i32;
        numbers[at] = if is_negative { -value } else { value };
        at += 1;
        bits.check()?;
    }
    Ok(numbers)
}

/// Draws a block of a plane over what is there. The numbers are for this row of macroblocks.
fn draw(
    plane: &mut Plane<u8>,
    (x, y): (usize, usize),
    kind: u32,
    numbers: &mut impl Iterator<Item = i32>,
    weights: &[i32; 64],
    first: &mut i32,
) -> Result<()> {
    if kind == 0 {
        return Ok(());
    }
    let mut next = || numbers.next().ok_or(Error::UnexpectedEnd);
    *first = first.wrapping_add(next()?);
    let mut block = [0; 64];
    block[0] = first.wrapping_mul(weights[0]);
    let places = match kind {
        1 => &[][..],
        2 => &[1, 8, 9],
        _ => &ORDER[1..],
    };
    for &place in places {
        let place = usize::from(place);
        block[place] = next()? * weights[place];
    }
    if kind > 1 {
        (0..8).for_each(|x| transform(&mut block, x, 8));
        (0..8).for_each(|y| transform(&mut block, 8 * y, 1));
    } else {
        block = [block[0]; 64];
    }
    for (row, changes) in block.as_chunks::<8>().0.iter().enumerate() {
        let samples = &mut plane.samples[(y + row) * plane.width + x..][..8];
        for (sample, change) in samples.iter_mut().zip(changes) {
            *sample = (i32::from(*sample) + (change >> 5)).clamp(0, 255) as u8;
        }
    }
    Ok(())
}

/// Where the six blocks of a macroblock are: the plane and the place in it.
fn places(x: usize, y: usize) -> [(usize, usize, usize); 6] {
    [
        (0, x, y),
        (0, x + 8, y),
        (0, x, y + 8),
        (0, x + 8, y + 8),
        (1, x / 2, y / 2),
        (2, x / 2, y / 2),
    ]
}

pub(crate) struct MidiVid3 {
    codes: Vlc,
}

impl Default for MidiVid3 {
    fn default() -> MidiVid3 {
        MidiVid3 {
            codes: Vlc::new(codes()),
        }
    }
}

impl Change for MidiVid3 {
    const IS_FULL_RANGE: bool = true;

    fn start(&mut self, (width, height): (usize, usize)) -> Result<Picture<u8>> {
        let size = [width, height].map(|size| size.next_multiple_of(16));
        Picture::new(size[0], size[1], ChromaFormat::Yuv420, 3, 0)
    }

    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        (width, height): (usize, usize),
    ) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        let [quality, more] = bytes.array()?;
        let intra = weights(quality.into());
        let inter = weights(i32::from(quality) + i32::from(more as i8));
        let is_key = bytes.small_word()? == 0;
        let size = usize::from(bytes.small_word()?);
        // The flags of four macroblocks are in each byte, first whether they move, and then whether
        // nothing else changes.
        let (mut flags, mut vectors) = (&[][..], 0);
        if !is_key {
            vectors = usize::from(bytes.small_word()?);
            flags = bytes.0;
            bytes.take((width / 16 * (height / 16) * 2).div_ceil(8))?;
        }
        // Two bits for each block.
        let kinds = bytes.take(size)?;
        let mut kinds = (kinds.iter()).flat_map(|&byte| (0..4).map(move |at| byte >> (2 * at) & 3));
        let bits = &mut BitReader::new(bytes.0);
        let vectors = read_numbers(bits, &self.codes, 2 * vectors)?;
        let mut vectors = vectors.as_chunks::<2>().0.iter();
        let last = (!is_key).then(|| picture.clone());
        let mut number = 0;
        for y in (0..height).step_by(16) {
            let count = bits.take(16) as usize;
            if !is_key {
                bits.skip(8);
            }
            bits.check()?;
            let numbers = read_numbers(bits, &self.codes, count)?;
            let mut numbers = numbers.into_iter();
            // The first coefficient of the last block in each plane.
            let mut firsts = [0; 3];
            for x in (0..width).step_by(16) {
                let mut flag = 0;
                if !is_key {
                    let eight = flags.get(number / 4).ok_or(Error::UnexpectedEnd)?;
                    flag = eight >> (number % 4) & 17;
                    number += 1;
                }
                let places = places(x, y);
                if let (1, Some(last)) = (flag & 1, &last) {
                    let &[right, down] = vectors.next().ok_or(Error::UnexpectedEnd)?;
                    let from = |at: usize, by: i32, size: usize| {
                        let from = at.checked_add_signed(by as isize);
                        let from = from.filter(|from| from + 16 <= size.next_multiple_of(16));
                        from.ok_or(Error::Invalid("a copy from outside the picture"))
                    };
                    let from = self::places(from(x, right, width)?, from(y, down, height)?);
                    for ((index, x, y), (_, left, top)) in places.into_iter().zip(from) {
                        let (to, from) = (&mut picture.planes[index], &last.planes[index]);
                        for row in 0..8 {
                            let from = &from.samples[(top + row) * from.width + left..][..8];
                            to.samples[(y + row) * to.width + x..][..8].copy_from_slice(from);
                        }
                    }
                } else {
                    for (index, x, y) in places {
                        let plane = &mut picture.planes[index];
                        for row in 0..8 {
                            plane.samples[(y + row) * plane.width + x..][..8].fill(128);
                        }
                    }
                }
                if flag == 17 {
                    continue;
                }
                let weights = if flag == 1 { &inter } else { &intra };
                for (index, x, y) in places {
                    let kind = kinds.next().ok_or(Error::UnexpectedEnd)?;
                    draw(
                        &mut picture.planes[index],
                        (x, y),
                        kind.into(),
                        &mut numbers,
                        &weights[index.min(1)],
                        &mut firsts[index],
                    )?;
                }
            }
        }
        Ok(is_key)
    }
}
