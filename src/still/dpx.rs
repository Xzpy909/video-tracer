//! DPX (SMPTE ST 268), which has film as it was scanned. Nothing is compressed.

use std::borrow::Cow;

use super::{Contents, Image, Numbers, Order, Rows, Store};
use crate::error::{Error, Result};
use crate::frame::reduce;
use crate::picture::{ChromaFormat, Picture, check_size};

const LAYOUT: Error = Error::Unsupported("this layout of pixels");

/// What a pixel has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image(Order),
    /// Cb, Y and Cr for each pixel, or Cb and Cr for two of them.
    Yuv(ChromaFormat),
}

/// Takes numbers with 10 bits out of words with three of them.
fn tens(data: &[u8], is_big: bool, is_gray: bool, skip: u32, output: &mut Vec<u8>) {
    for &word in data.as_chunks().0 {
        let word = match is_big {
            true => u32::from_be_bytes(word),
            false => u32::from_le_bytes(word),
        };
        // Gray has the first one in the lowest bits.
        let shifts = if is_gray { [0, 10, 20] } else { [20, 10, 0] };
        let [first, second, third] = shifts.map(|shift| (word >> (shift + skip)) as u16 & 0x3ff);
        let ([a, b], [c, d]) = (first.to_le_bytes(), second.to_le_bytes());
        let [e, f] = third.to_le_bytes();
        output.extend([a, b, c, d, e, f]);
    }
}

/// Takes numbers with 12 bits out of words without gaps, from the lowest bits on.
fn twelves(data: &[u8], is_big: bool, output: &mut Vec<u8>) {
    let (mut buffer, mut count) = (0, 0);
    for &word in data.as_chunks().0 {
        let word = match is_big {
            true => u32::from_be_bytes(word),
            false => u32::from_le_bytes(word),
        };
        buffer |= u64::from(word) << count;
        count += 32;
        while count >= 12 {
            output.extend((buffer as u16 & 0xfff).to_le_bytes());
            buffer >>= 12;
            count -= 12;
        }
    }
}

pub(super) fn read(data: &[u8]) -> Result<Image<'_>> {
    let is_big = match data.first_chunk() {
        Some(b"SDPX") => true,
        Some(b"XPDS") => false,
        _ => return Err(Error::Invalid("the start of the image")),
    };
    let numbers = Numbers { data, is_big };
    if data.len() < 1664 {
        return Err(Error::UnexpectedEnd);
    }
    let start = numbers.long(4) as usize;
    let (width, height) = (numbers.long(772) as usize, numbers.long(776) as usize);
    check_size(width, height)?;
    let [kind, transfer, primaries, bits] = numbers.bytes(800);
    let (packing, encoding) = (numbers.short(804), numbers.short(806));
    if encoding != 0 {
        return Err(Error::Unsupported("compressed DPX"));
    }
    let (kind, channels) = match kind {
        1..=4 | 6 => (Kind::Image(Order::Gray), 1),
        50 => (Kind::Image(Order::Rgb), 3),
        51 => (Kind::Image(Order::Rgb), 4),
        52 if bits == 8 => (Kind::Image(Order::Abgr), 4),
        100 if bits == 8 => (Kind::Yuv(ChromaFormat::Yuv422), 2),
        102 if bits == 8 => (Kind::Yuv(ChromaFormat::Yuv444), 3),
        103 if bits == 8 => (Kind::Yuv(ChromaFormat::Yuv444), 4),
        _ => return Err(LAYOUT),
    };
    let samples = width * channels;
    let row_size = match bits {
        8 => samples,
        10 if packing > 0 => samples.div_ceil(3) * 4,
        12 if packing > 0 => 2 * samples,
        12 => (3 * samples).div_ceil(8) * 4,
        16 => 2 * samples,
        32 | 64 => return Err(Error::Unsupported("floating point samples")),
        _ => return Err(LAYOUT),
    };
    let pixels = data.get(start..).ok_or(Error::UnexpectedEnd)?;
    let is_by = |at: usize, name: &[u8]| data[at..].starts_with(name);
    // Some scanners do not start a new word for each row.
    let is_dense = bits == 10 && (is_by(160, b"Lasergraphics Inc.") || is_by(1556, b"Scanity"));
    let (stride, needed) = match row_size.next_multiple_of(4) {
        _ if is_dense => (row_size, (samples * height).div_ceil(3) * 4),
        stride if stride * height <= pixels.len() => (stride, stride * height),
        // Some programs leave out what should fill the last word.
        _ => (row_size, row_size * height),
    };
    let pixels = pixels.get(..needed).ok_or(Error::UnexpectedEnd)?;
    let is_gray = kind == Kind::Image(Order::Gray);
    let mut words = Vec::new();
    match bits {
        10 => {
            let skip = if packing == 1 { 2 } else { 0 };
            let rows = if is_dense { needed } else { stride };
            for row in pixels.chunks_exact(rows) {
                let first = words.len();
                tens(row, is_big, is_gray, skip, &mut words);
                if !is_dense {
                    words.truncate(first + 2 * samples);
                }
            }
        }
        12 if packing == 0 => {
            for row in pixels.chunks_exact(stride) {
                let first = words.len();
                twelves(row, is_big, &mut words);
                words.truncate(first + 2 * samples);
            }
        }
        12 => {
            let shift = if packing == 1 { 4 } else { 0 };
            for row in pixels.chunks_exact(stride) {
                words.extend(row[..2 * samples].as_chunks().0.iter().flat_map(|&pair| {
                    let value = match is_big {
                        true => u16::from_be_bytes(pair),
                        false => u16::from_le_bytes(pair),
                    };
                    (value >> shift).to_le_bytes()
                }));
            }
        }
        _ => {}
    }
    let (data, stride) = match words.is_empty() {
        true => (Cow::Borrowed(pixels), stride),
        false => (Cow::Owned(words), 2 * samples),
    };
    let store = match bits {
        8 => Store::Packed(8),
        16 => Store::Words { is_big, depth: 16 },
        depth => Store::Words {
            is_big: false,
            depth,
        },
    };
    let size = (width, height);
    let mut image = match kind {
        Kind::Image(order) => {
            let rows = Rows::new(data, stride, store, channels);
            Image::new(size, Rows { order, ..rows })
        }
        Kind::Yuv(chroma) => {
            let rows = Rows::new(Cow::Borrowed(&[]), stride, store, 1);
            let mut image = Image::new(size, rows);
            image.contents = Contents::Yuv(yuv(&data, stride, size, chroma, channels)?);
            image.color.full_range = None;
            image
        }
    };
    image.color.transfer = match transfer {
        2 => 8,
        5 | 6 => 1,
        7..=9 => 6,
        10 => 5,
        _ => 2,
    };
    image.color.primaries = match primaries {
        5 | 6 => 1,
        7 | 10 => 5,
        8 | 9 => 6,
        _ => 2,
    };
    if matches!(kind, Kind::Yuv(_)) {
        image.color.matrix = image.color.primaries;
    }
    if start >= 1968 {
        let [black, white] = [1952, 1964].map(|at| f32::from_bits(numbers.long(at)));
        let scale = f32::from(1u16 << (bits - 8));
        if black == 0.0 && white == 256.0 * scale - 1.0 {
            image.color.full_range = Some(true);
        } else if black == 16.0 * scale && white == 235.0 * scale {
            image.color.full_range = Some(false);
        }
    }
    let aspect = [numbers.long(1628), numbers.long(1632)];
    if aspect.iter().all(|&side| side > 0 && side < u32::MAX) {
        image.pixel_aspect = Some(reduce(aspect[0], aspect[1]));
    }
    Ok(image)
}

fn yuv(
    data: &[u8],
    stride: usize,
    (width, height): (usize, usize),
    chroma: ChromaFormat,
    channels: usize,
) -> Result<Picture<u8>> {
    let planes = if channels == 4 { 4 } else { 3 };
    let mut picture = Picture::tight(width, height, chroma, planes, 0)?;
    for (y, row) in data.chunks_exact(stride).take(height).enumerate() {
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            // Where the first sample is, and how far away the next one.
            let (first, step) = match (chroma, index) {
                (ChromaFormat::Yuv422, 0) => (1, 2),
                (ChromaFormat::Yuv422, _) => (2 * index - 2, 4),
                _ => ([1, 0, 2, 3][index], channels),
            };
            let samples = plane.samples[y * plane.width..][..plane.width].iter_mut();
            let values = row.iter().skip(first).step_by(step);
            samples
                .zip(values)
                .for_each(|(sample, &value)| *sample = value);
        }
    }
    Ok(picture)
}
