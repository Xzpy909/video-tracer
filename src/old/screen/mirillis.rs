//! FIC, which the recorders of Mirillis write. Each slice has the blocks of Y, then those of Cb
//! and Cr. A block either stays the same or is there on its own. The mouse is drawn on top.

use std::num::Wrapping;

use super::*;
use crate::bits::BitReader;
use crate::scan::ZIGZAG;

/// What coefficients are multiplied by if the quality is high.
#[rustfmt::skip]
const HIGH_QUALITY: [i32; 64] = [
    1, 2, 2, 2, 3, 3, 3, 4,
    2, 2, 2, 3, 3, 3, 4, 4,
    2, 2, 3, 3, 3, 4, 4, 4,
    2, 2, 3, 3, 3, 4, 4, 5,
    2, 3, 3, 3, 4, 4, 5, 6,
    3, 3, 3, 4, 4, 5, 6, 7,
    3, 3, 3, 4, 4, 5, 7, 7,
    3, 3, 4, 4, 5, 7, 7, 7,
];

#[rustfmt::skip]
const LOW_QUALITY: [i32; 64] = [
    1, 5, 6, 7, 8, 9, 9, 11,
    5, 5, 7, 8, 9, 9, 11, 12,
    6, 7, 8, 9, 9, 11, 11, 12,
    7, 7, 8, 9, 9, 11, 12, 13,
    7, 8, 9, 9, 10, 11, 13, 16,
    8, 9, 9, 10, 11, 13, 16, 19,
    8, 9, 9, 11, 12, 15, 18, 23,
    9, 9, 11, 12, 15, 18, 23, 27,
];

/// Turns eight coefficients into samples.
fn transform(values: [i16; 8], shift: usize, round: i32) -> [i16; 8] {
    let [a, b, c, d, e, f, g, h] = values.map(|value| Wrapping(i32::from(value)));
    let n = Wrapping;
    let round_off = |value: Wrapping<i32>| (value + n(0x800)) >> 12;
    let t0 = n(27246) * d + n(18405) * f;
    let t1 = n(27246) * f - n(18405) * d;
    let t2 = n(6393) * h + n(32139) * b;
    let t3 = n(6393) * b - n(32139) * h;
    let t4 = n(5793) * round_off(t2 + t0);
    let t5 = n(5793) * round_off(t3 + t1);
    let (t6, t7) = (t2 - t0, t3 - t1);
    let t8 = n(17734) * c - n(42813) * g;
    // This is not the same number, but all programs have to use it.
    let t9 = n(17734) * g + n(42814) * c;
    let low = (a - e) * n(32768) + n(round);
    let high = (a + e) * n(32768) + n(round);
    [
        t4 + t9 + high,
        t6 + t7 + t8 + low,
        t6 - t7 - t8 + low,
        t5 - t9 + high,
        -t5 - t9 + high,
        t7 - t6 - t8 + low,
        -t6 - t7 + t8 + low,
        -t4 + t9 + high,
    ]
    .map(|value| (value >> shift).0 as i16)
}

/// Reads a number with a sign in Exp-Golomb code.
fn number(bits: &mut BitReader) -> Result<i32> {
    let zeros = bits.peek(32).leading_zeros();
    if zeros > 12 {
        return Err(Error::Invalid("the code of a coefficient"));
    }
    bits.skip(zeros);
    let code = bits.take(zeros + 1) as i32;
    Ok(if code & 1 == 1 {
        -(code >> 1)
    } else {
        code >> 1
    })
}

/// Reads a block. Returns whether it is there at all.
fn read_block(
    bits: &mut BitReader,
    weights: &[i32; 64],
    samples: &mut [u8],
    stride: usize,
) -> Result<bool> {
    if bits.flag() {
        return bits.check().map(|()| false);
    }
    let count = bits.take(7) as usize;
    let mut block = [[0i16; 8]; 8];
    for &place in ZIGZAG
        .get(..count)
        .ok_or(Error::Invalid("the coefficients"))?
    {
        let place = usize::from(place);
        block[place / 8][place % 8] = (number(bits)? * weights[place]) as i16;
    }
    bits.check()?;
    for x in 0..8 {
        // The first column rounds all rows too.
        let round = 1 << 12 | if x == 0 { 1 << 17 } else { 0 };
        let column = transform(std::array::from_fn(|y| block[y][x]), 13, round);
        (0..8).for_each(|y| block[y][x] = column[y]);
    }
    for (row, values) in samples.chunks_mut(stride).zip(block) {
        for (sample, value) in row.iter_mut().zip(transform(values, 20, 0)) {
            *sample = value.clamp(0, 255) as u8;
        }
    }
    Ok(true)
}

const SIDE: usize = 32;

/// The picture of the mouse, which always has the same size.
struct Cursor<'a> {
    x: usize,
    y: usize,
    /// Blue, green, red and how opaque the pixel is.
    colors: &'a [[u8; 4]],
}

impl Cursor<'_> {
    fn read(data: &[u8]) -> Option<Cursor<'_>> {
        let word = |at| usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
        let colors = data.get(59..59 + 4 * SIDE * SIDE)?.as_chunks().0;
        (word(37) == SIDE && word(39) == SIDE).then(|| Cursor {
            x: word(33),
            y: word(35),
            colors,
        })
    }

    fn draw(&self, picture: &mut Picture<u8>, (width, height): (usize, usize)) {
        if self.x > width || self.y > height {
            return;
        }
        let part = |index: usize, at: usize| {
            let [blue, green, red, alpha] = self.colors[at].map(i32::from);
            let value = match index {
                0 => (25 * blue + 129 * green + 66 * red) / 255 + 16,
                1 => (-38 * blue + 112 * green - 74 * red) / 255 + 128,
                2 => (-18 * blue + 112 * green - 94 * red) / 255 + 128,
                _ => alpha,
            };
            i32::from(value as u8)
        };
        // The rows come in pairs.
        let size = (SIDE.min(width - self.x), SIDE.min(height - self.y) & !1);
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let shift = usize::from(index > 0);
            let (left, top) = ((self.x >> shift) + shift, self.y >> shift);
            let columns = (size.0 >> shift).min(plane.width - left.min(plane.width));
            for y in 0..size.1 >> shift {
                let row = &mut plane.samples[(top + y) * plane.width + left..][..columns];
                for (x, sample) in row.iter_mut().enumerate() {
                    let value = |index| {
                        let at = (y << shift) * SIDE + (x << shift);
                        match shift {
                            0 => part(index, at),
                            _ => {
                                let four = [at, at + 1, at + SIDE, at + SIDE + 1];
                                four.map(|at| part(index, at)).iter().sum::<i32>() / 4
                            }
                        }
                    };
                    let old = i32::from(*sample);
                    *sample = (old + (((value(index) - old) * value(3)) >> 8)) as u8;
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Mirillis {
    size: Option<(usize, usize)>,
    /// The picture without the mouse.
    picture: Option<Picture<u8>>,
    /// What was shown.
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

/// Reads all slices. Returns whether nothing of the last picture is left.
fn read(data: &[u8], picture: &mut Picture<u8>, height: usize) -> Result<IsWhole> {
    let long = |data: &[u8], at: usize| {
        let bytes = data.get(at..at + 4).ok_or(Error::UnexpectedEnd)?;
        Ok(u32::from_be_bytes(bytes.try_into().unwrap()) as usize)
    };
    let weights = match data[23] {
        0 => &LOW_QUALITY,
        _ => &HIGH_QUALITY,
    };
    let count = usize::from(data[13]);
    if count == 0 {
        return Err(Error::Invalid("the number of slices"));
    }
    let data = data.get(27 + (long(data, 23)? & 0xff_ffff)..);
    let data = data.ok_or(Error::UnexpectedEnd)?;
    let slices = data.get(4 * count..).ok_or(Error::UnexpectedEnd)?;
    let rows = picture.planes[0].height / count / 16 * 16;
    let mut is_whole = true;
    let mut result = Ok(());
    for slice in 0..count {
        let (top, start) = (slice * rows, long(data, 4 * slice)?);
        let (end, rows) = match slice + 1 == count {
            true => (slices.len(), (height - top).next_multiple_of(16)),
            false => (long(data, 4 * slice + 4)?, rows),
        };
        let Some(slice) = slices.get(start..end) else {
            result = Err(Error::UnexpectedEnd);
            continue;
        };
        let read = read_slice(slice, weights, picture, top..top + rows);
        is_whole &= read == Ok(true);
        result = result.and(read.map(|_| ()));
    }
    result.map(|()| is_whole)
}

fn read_slice(
    data: &[u8],
    weights: &[i32; 64],
    picture: &mut Picture<u8>,
    rows: Range<usize>,
) -> Result<IsWhole> {
    let bits = &mut BitReader::new(data);
    let mut is_whole = true;
    for (index, plane) in picture.planes.iter_mut().enumerate() {
        let shift = usize::from(index > 0);
        for y in (rows.start >> shift..rows.end >> shift).step_by(8) {
            for x in (0..plane.width).step_by(8) {
                let samples = &mut plane.samples[y * plane.width + x..];
                is_whole &= read_block(bits, weights, samples, plane.width)?;
            }
        }
    }
    Ok(is_whole)
}

impl Format for Mirillis {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() < 27 {
            return Err(Error::UnexpectedEnd);
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = false;
        let mut result = Ok(());
        let last = match &self.last {
            // Nothing has changed.
            _ if data[17] > 0 => self.last.clone().ok_or(Error::Missing("a key frame"))?,
            _ => {
                let (width, height) = (size.0.next_multiple_of(16), size.1.next_multiple_of(16));
                check_size(width, height)?;
                let mut picture = match self.picture.take() {
                    Some(picture) => picture,
                    None => Picture::new(width, height, ChromaFormat::Yuv420, 3, 0)?,
                };
                let read = read(data, &mut picture, size.1);
                info.is_key = read == Ok(true);
                result = read.map(|_| ());
                self.is_damaged = result.is_err() || self.is_damaged && !info.is_key;
                let mut shown = picture.clone();
                self.picture = Some(picture);
                if let Some(cursor) = Cursor::read(data) {
                    cursor.draw(&mut shown, size);
                }
                Arc::new(shown)
            }
        };
        info.is_damaged = self.is_damaged;
        self.last = Some(last.clone());
        let samples = Samples::Bytes(last);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.picture = None;
        self.last = None;
        self.is_damaged = false;
    }
}
