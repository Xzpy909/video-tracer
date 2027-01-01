//! ViewQuest VQC. Four rows of pixels at a time go through wavelets, and the coefficients come
//! from lists that depend on the picture.

use super::*;
use crate::bits::BitReader;
use crate::picture::{ChromaFormat, Plane};
use crate::vlc::Vlc;

/// How many coefficients 16x2 pixels have.
const COUNT: usize = 32;

/// What the codes stand for that are not coefficients.
const SKIPS: [u16; 4] = [0x100, 0x101, 0x102, 0x103];
const LONG: u16 = 0x104;
const SHORT: u16 = 0x105;
const END: u16 = 0x106;

/// The codes: the bits, the length and the meaning.
pub(super) const CODES: [(u32, u8, u16); 16] = [
    (0, 2, 0),
    (4, 4, SKIPS[0]),
    (5, 4, SKIPS[1]),
    (6, 4, SKIPS[2]),
    (7, 4, SKIPS[3]),
    (2, 2, END),
    (12, 4, 1),
    (13, 4, 0xff),
    (56, 6, 2),
    (57, 6, 3),
    (58, 6, 4),
    (59, 6, LONG),
    (60, 6, 0xfe),
    (61, 6, 0xfd),
    (62, 6, 0xfc),
    (63, 6, SHORT),
];

/// Reads the number of each coefficient in its list.
fn read_numbers(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let codes = Vlc::new(CODES);
    let bits = &mut BitReader::new(data);
    let mut numbers = vec![0; size];
    for start in (0..size).step_by(COUNT) {
        // This can go beyond the next ones, which are written later.
        let mut at = start;
        let mut put = |at: &mut usize, value: u32| {
            if let Some(number) = numbers.get_mut(*at) {
                *number = value as u8;
            }
            *at += 1;
        };
        put(&mut at, bits.take(8));
        put(&mut at, bits.take(8));
        loop {
            if at >= size - 1 && bits.peek(2) != 2 {
                return Ok(numbers);
            }
            match codes.read(bits)? {
                END => break,
                LONG => put(&mut at, bits.take(8)),
                SHORT => put(&mut at, bits.take_signed(6) as u32),
                skip @ 0x100.. => at += usize::from(skip - SKIPS[0]) + 3,
                value => put(&mut at, value.into()),
            }
        }
        bits.check()?;
    }
    Ok(numbers)
}

/// The four lists of coefficients.
type Lists = [[i16; 256]; 4];

fn read_lists(seed: u32) -> Lists {
    let field = |at: u32| seed >> at & 7;
    let step = |at| {
        if let size @ 1..=4 = field(at) {
            1 << size
        } else {
            1
        }
    };
    let bias = |at| {
        if let size @ 1..=5 = field(at) {
            1 << size
        } else {
            0
        }
    };
    let list = |step: i32, bias: i32| {
        std::array::from_fn(|number| {
            let value = i32::from(number as u8 as i8) * step;
            (value + value.signum() * bias) as i16
        })
    };
    [
        list(2 * step(19), 0),
        list(step(16), bias(7)),
        list(step(13), bias(4)),
        list(step(10), bias(1)),
    ]
}

/// Puts values and the differences between them together, which gives twice as many.
fn join(values: &[i16], changes: &[i16]) -> Vec<i32> {
    let last = values.len() - 1;
    let value = |at: usize| i32::from(values[at]);
    let change = |at: usize| i32::from(changes[at]);
    let mut joined = Vec::with_capacity(2 * values.len());
    let mut next = value(0) + (change(0) >> 1);
    for at in 0..last {
        let this = next;
        next = value(at + 1) + ((change(at) + change(at + 1)) >> 1);
        joined.extend([this, ((this + next) >> 1) - 2 * change(at)]);
    }
    // For the smallest pictures, FFmpeg takes this from the values too.
    let before = if last > 0 { change(last - 1) } else { value(0) };
    let end = value(last) + ((before - 2 * change(last)) >> 2) - change(last);
    joined.extend([next, end]);
    joined
}

/// Draws two rows.
fn draw(rows: &mut [u8], width: usize, numbers: &[u8], lists: &Lists) {
    let mut halves = [vec![0i16; width], vec![0i16; width]];
    for (block, numbers) in numbers.as_chunks::<COUNT>().0.iter().enumerate() {
        // Both rows have as many from each list.
        for (half, start) in [(0, 0), (1, 1)] {
            for (list, count, place) in [(0, 2, 0), (1, 2, 4), (2, 4, 8), (3, 8, 16)] {
                // The lists are for an eighth, an eighth, a quarter and a half of the row.
                let from = place + start * count;
                let to = [0, width / 8, width / 4, width / 2][list] + block * count;
                for (to, &number) in halves[half][to..][..count].iter_mut().zip(&numbers[from..]) {
                    *to = lists[list][usize::from(number)];
                }
            }
        }
    }
    let (first, second) = halves.split_at_mut(1);
    for (a, b) in first[0].iter_mut().zip(&mut second[0]) {
        (*a, *b) = (a.wrapping_sub(*b), a.wrapping_add(*b));
    }
    for (row, half) in rows.chunks_exact_mut(width).zip(&halves) {
        let short = |values: Vec<i32>| values.iter().map(|&value| value as i16).collect::<Vec<_>>();
        let values = short(join(&half[..width / 8], &half[width / 8..width / 4]));
        let values = short(join(&values, &half[width / 4..width / 2]));
        let values = join(&values, &half[width / 2..]);
        for (at, (sample, value)) in row.iter_mut().zip(values).enumerate() {
            *sample = match value {
                // The last two are limited in another way.
                128.. if at + 2 >= width => 0,
                ..-128 if at + 2 >= width => 255,
                _ => (value + 128).clamp(0, 255) as u8,
            };
        }
    }
}

pub(super) fn decode(
    data: &[u8],
    (width, height): (usize, usize),
) -> Result<(Picture<u8>, Result<()>)> {
    if width % 16 != 0 {
        return Err(Error::Unsupported("sizes that are not a multiple of 16"));
    }
    let (header, rest) = data.split_first_chunk::<7>().ok_or(Error::UnexpectedEnd)?;
    if header[0] >> 1 & 7 != 5 {
        return Err(Error::Unsupported("this version"));
    }
    let lists = read_lists(u32::from_le_bytes([header[4], header[5], header[6], 0]));
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv420, 3, 0)?;
    // Luma, Cb, luma and Cr.
    let size = 6 * width;
    let numbers = read_numbers(rest, size * height / 4)?;
    for (row, numbers) in numbers.chunks_exact(size).enumerate() {
        let mut place = 0;
        for (index, shift, y) in [
            (0, 0, 4 * row),
            (1, 1, 2 * row),
            (0, 0, 4 * row + 2),
            (2, 1, 2 * row),
        ] {
            let Plane { samples, width, .. } = &mut picture.planes[index];
            let count = (2 * size / 6) >> shift;
            draw(
                &mut samples[y * *width..][..2 * *width],
                *width,
                &numbers[place..][..count],
                &lists,
            );
            place += count;
        }
    }
    Ok((picture, Ok(())))
}
