//! Formats where each sample has a few bits, most of them for the difference to the sample before.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::{ChromaFormat, Picture};

use super::{LowBits, LowCodes};

type Size = (usize, usize);
type Decoded = Result<(Picture<u8>, Result<()>)>;

/// The samples of a row in each plane.
fn rows(picture: &mut Picture<u8>, y: usize) -> [&mut [u8]; 3] {
    let chroma = y >> picture.chroma.shifts(1).1;
    let [luma, cb, cr] = &mut picture.planes[..] else {
        unreachable!("there are three planes");
    };
    [(luma, y), (cb, chroma), (cr, chroma)]
        .map(|(plane, y)| &mut plane.samples[y * plane.width..][..plane.width])
}

fn check(is_large_enough: bool) -> Result<()> {
    match is_large_enough {
        true => Ok(()),
        false => Err(Error::UnexpectedEnd),
    }
}

fn check_width(width: usize, multiple: usize) -> Result<()> {
    match width.is_multiple_of(multiple) {
        true => Ok(()),
        false => Err(Error::Unsupported("this width")),
    }
}

/// A sample that the next differences are added to.
struct Sum<'a> {
    value: u8,
    steps: &'a [u8],
}

impl Sum<'_> {
    /// Adds the difference with the number in the lowest four bits.
    #[inline(always)]
    fn add(&mut self, number: u8) -> u8 {
        self.value = self
            .value
            .wrapping_add(self.steps[usize::from(number & 15)]);
        self.value
    }
}

/// ATI VCR1, where luma has 4 bits. Each 4x4 samples of luma have one of Cb and Cr.
pub(super) fn vcr1(data: &[u8], (width, height): Size) -> Decoded {
    check_width(width, 8)?;
    if !height.is_multiple_of(4) {
        return Err(Error::Unsupported("this height"));
    }
    check(data.len() >= 32 + height + width * height * 5 / 8)?;
    let steps: [u8; 16] = std::array::from_fn(|at| data[2 * at]);
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv410, 3, 0)?;
    let mut rest = &data[32..];
    let mut take = |count: usize| {
        let (first, others) = rest.split_at(count);
        rest = others;
        first
    };
    for y in (0..height).step_by(4) {
        let first = take(4);
        let [luma, cb, cr] = rows(&mut picture, y);
        let data = take(width).as_chunks::<4>().0;
        let mut sum = Sum {
            value: first[0].wrapping_sub(steps[usize::from(data[0][2] & 15)]),
            steps: &steps,
        };
        for (at, [a, b, c, d]) in data.iter().enumerate() {
            let samples = [*c, c >> 4, *a, a >> 4].map(|number| sum.add(number));
            luma[4 * at..][..4].copy_from_slice(&samples);
            (cb[at], cr[at]) = (*d, *b);
        }
        for (row, &first) in (1..4).zip(&first[1..]) {
            let data = take(width / 2).as_chunks::<4>().0;
            sum.value = first.wrapping_sub(steps[usize::from(data[0][2] & 15)]);
            let [luma, ..] = rows(&mut picture, y + row);
            for (luma, [a, b, c, d]) in luma.as_chunks_mut::<8>().0.iter_mut().zip(data) {
                let bytes = [c, c, d, d, a, a, b, b];
                for (at, (sample, byte)) in luma.iter_mut().zip(bytes).enumerate() {
                    *sample = sum.add(byte >> (4 * (at % 2)));
                }
            }
        }
    }
    Ok((picture, Ok(())))
}

/// Auravision Aura 2.
pub(super) fn aura2(data: &[u8], (width, height): Size) -> Decoded {
    check_width(width, 4)?;
    check(data.len() >= 48 + width * height)?;
    let steps = &data[16..32];
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv422, 3, 0)?;
    for (y, data) in data[48..].chunks_exact(width).take(height).enumerate() {
        let [luma, cb, cr] = rows(&mut picture, y);
        let mut sums = [0; 3].map(|value| Sum { value, steps });
        for (x, &[a, b]) in data.as_chunks::<2>().0.iter().enumerate() {
            if x == 0 {
                // The first values are stored as they are.
                sums[0].value = a << 4;
                sums[1].value = a & 0xf0;
                sums[2].value = b & 0xf0;
            } else {
                sums[0].add(a);
                sums[1].add(a >> 4);
                sums[2].add(b >> 4);
            }
            (luma[2 * x], cb[x], cr[x]) = (sums[0].value, sums[1].value, sums[2].value);
            luma[2 * x + 1] = sums[0].add(b);
        }
    }
    Ok((picture, Ok(())))
}

/// `tables` has the places of the differences for Y, Cb and Cr.
fn differences_411(data: &[u8], (width, height): Size, tables: [usize; 3]) -> Decoded {
    check_width(width, 4)?;
    if data.len() == 2 * width * height {
        return unpacked(data, (width, height));
    }
    let row_size = width / 4 * 3;
    if data.len() != 48 + row_size * height {
        return Err(Error::Invalid("the size of a packet"));
    }
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv411, 3, 0)?;
    for (y, row) in data[48..].chunks_exact(row_size).enumerate() {
        let [luma, cb, cr] = rows(&mut picture, y);
        let mut sums = tables.map(|at| Sum {
            value: 0,
            steps: &data[at..at + 16],
        });
        for (x, &[a, b, c]) in row.as_chunks::<3>().0.iter().enumerate() {
            if x == 0 {
                // The first values are stored as they are.
                sums[0].value = a << 4;
                sums[1].value = a & 0xf0;
                sums[2].value = b & 0xf0;
            } else {
                sums[0].add(a);
                sums[1].add(a >> 4);
                sums[2].add(b >> 4);
            }
            (cb[x], cr[x]) = (sums[1].value, sums[2].value);
            let first = sums[0].value;
            let others = [b, c, c >> 4].map(|number| sums[0].add(number));
            luma[4 * x] = first;
            luma[4 * x + 1..][..3].copy_from_slice(&others);
        }
    }
    Ok((picture, Ok(())))
}

/// Cb, Y, Cr and Y, with the last row first.
fn unpacked(data: &[u8], (width, height): Size) -> Decoded {
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv422, 3, 0)?;
    for (data, y) in data.chunks_exact(2 * width).zip((0..height).rev()) {
        let [luma, cb, cr] = rows(&mut picture, y);
        for (x, &[u, first, v, second]) in data.as_chunks().0.iter().enumerate() {
            (cb[x], cr[x]) = (u, v);
            luma[2 * x..][..2].copy_from_slice(&[first, second]);
        }
    }
    Ok((picture, Ok(())))
}

pub(super) fn creative_yuv(data: &[u8], size: Size) -> Decoded {
    differences_411(data, size, [0, 16, 32])
}

/// Auravision Aura.
pub(super) fn aura1(data: &[u8], size: Size) -> Decoded {
    differences_411(data, size, [16, 32, 32])
}

/// Cirrus Logic AccuPak. Four pixels have 32 bits: 5 for each luma, and 6 for Cb and Cr.
pub(super) fn accupak(data: &[u8], (width, height): Size) -> Decoded {
    check(data.len() >= width.next_multiple_of(4) * height)?;
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv411, 3, 0)?;
    let bits = &mut BitReader::new(data);
    for y in 0..height {
        let [luma, cb, cr] = rows(&mut picture, y);
        for ((luma, cb), cr) in luma.chunks_mut(4).zip(cb).zip(cr) {
            let mut values = [(); 4].map(|()| ((bits.take(5) * 33) >> 2) as u8);
            values.reverse();
            luma.copy_from_slice(&values[..luma.len()]);
            *cb = (bits.take(6) << 2) as u8;
            *cr = (bits.take(6) << 2) as u8;
        }
    }
    Ok((picture, Ok(())))
}

/// Miro VideoXL, with 5 bits for each sample. Everything in a row is stored from right to left.
pub(super) fn video_xl(data: &[u8], (width, height): Size) -> Decoded {
    const STEPS: [u8; 32] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 20, 25, 34, 46, 64, 82, 94, 103, 108, 113, 116, 119,
        120, 121, 122, 123, 124, 125, 126, 127,
    ];
    check_width(width, 4)?;
    check(data.len() >= width * height)?;
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv411, 3, 0)?;
    for (y, data) in data.chunks_exact(width).take(height).enumerate() {
        let [luma, cb, cr] = rows(&mut picture, y);
        // They have 7 bits.
        let mut sums = [0u8; 3];
        for (x, &[a, b, c, d]) in data.as_chunks().0.iter().rev().enumerate() {
            let words = [[c, d], [a, b]].map(u16::from_le_bytes);
            let number = |word: usize, shift: u32| usize::from(words[word] >> shift & 31);
            let add = |sum: &mut u8, number: usize| {
                *sum = sum.wrapping_add(STEPS[number]);
                *sum << 1
            };
            let numbers = [number(0, 0), number(1, 5), number(1, 10)];
            if x == 0 {
                sums = numbers.map(|number| (number << 2) as u8);
            } else {
                for (sum, number) in sums.iter_mut().zip(numbers) {
                    add(sum, number);
                }
            }
            (cb[x], cr[x]) = (sums[1] << 1, sums[2] << 1);
            luma[4 * x] = sums[0] << 1;
            let others = [number(0, 5), number(0, 10), number(1, 0)];
            for (sample, number) in luma[4 * x + 1..][..3].iter_mut().zip(others) {
                *sample = add(&mut sums[0], number);
            }
        }
    }
    Ok((picture, Ok(())))
}

/// The codes of Winnov WNV1, for differences from -7 to 7 and for a sample without one.
const WINNOV_CODES: [(u32, u32); 16] = [
    (0x17f, 9),
    (0x0bf, 8),
    (0x05f, 7),
    (0x02f, 6),
    (0x017, 5),
    (0x00b, 4),
    (0x005, 3),
    (0x000, 1),
    (0x001, 3),
    (0x003, 4),
    (0x007, 5),
    (0x00f, 6),
    (0x01f, 7),
    (0x03f, 8),
    (0x07f, 9),
    (0x0ff, 8),
];

/// Winnov WNV1.
pub(super) fn winnov(data: &[u8], (width, height): Size) -> Decoded {
    check(data.len() >= 8 + height * (width / 2) / 8)?;
    let shift = match data[2] >> 4 {
        6 => 2,
        kind => (8 - i32::from(kind)).clamp(1, 4) as u32,
    };
    let codes = LowCodes::new(WINNOV_CODES, 9);
    let bits = &mut LowBits::new(&data[8..]);
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv422, 3, 0)?;
    let mut last = [0u8; 3];
    for y in 0..height {
        let [luma, cb, cr] = rows(&mut picture, y);
        let mut next = |plane: usize| -> Result<u8> {
            last[plane] = match codes.read(bits)? {
                15 => (bits.take(8 - shift) << shift) as u8,
                value => last[plane].wrapping_add((value.wrapping_sub(7)) << shift),
            };
            Ok(last[plane])
        };
        for x in 0..width / 2 {
            luma[2 * x] = next(0)?;
            cb[x] = next(1)?;
            luma[2 * x + 1] = next(0)?;
            cr[x] = next(2)?;
        }
    }
    let result = bits.check();
    Ok((picture, result))
}
