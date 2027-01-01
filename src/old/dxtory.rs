//! Dxtory, which records games. Each picture stands on its own. Its samples are either plain or
//! have short codes if they are the same as one of the last few.

use std::sync::Arc;

use super::Bytes;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::inflate::Bits;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
}

/// Where samples come from.
trait Source {
    /// Whether there can be so many more samples.
    fn has(&self, samples: usize) -> bool;

    /// The next sample of one of the three colors.
    fn next(&mut self, color: usize) -> Result<u8>;
}

/// One byte for each sample.
struct Plain<'a>(Bytes<'a>);

impl Source for Plain<'_> {
    fn has(&self, samples: usize) -> bool {
        self.0.0.len() >= samples
    }

    #[inline(always)]
    fn next(&mut self, _: usize) -> Result<u8> {
        self.0.byte()
    }
}

/// Two bytes for the three colors of each pixel.
struct Words<'a> {
    data: Bytes<'a>,
    has_six: bool,
    word: u16,
}

impl Source for Words<'_> {
    fn has(&self, samples: usize) -> bool {
        self.data.0.len() >= 2 * (samples / 3)
    }

    #[inline(always)]
    fn next(&mut self, color: usize) -> Result<u8> {
        if color == 0 {
            self.word = self.data.small_word()?;
        }
        let size = if self.has_six && color == 1 { 6 } else { 5 };
        let value = self.word & ((1 << size) - 1);
        self.word >>= size;
        Ok(stretch(value as u8, size))
    }
}

/// Makes 8 bits out of 5 or 6.
#[inline(always)]
fn stretch(value: u8, size: u32) -> u8 {
    (value << (8 - size)) | (value >> (2 * size - 8))
}

/// Codes for samples.
struct Coded<'a> {
    bits: Bits<'a>,
    /// How many bits the samples of each color have.
    sizes: [u32; 3],
    /// The last values of each color. The newest one is the first.
    last: [[u8; 8]; 3],
}

impl<'a> Coded<'a> {
    fn new(data: &'a [u8], sizes: [u32; 3]) -> Coded<'a> {
        Coded {
            bits: Bits::new(data),
            sizes,
            last: sizes.map(|size| match size {
                5 => [0, 0x08, 0x10, 0x18, 0x1f, 0, 0, 0],
                6 => [0, 0x08, 0x10, 0x20, 0x30, 0x3f, 0, 0],
                _ => [0, 0x20, 0x40, 0x60, 0x80, 0xa0, 0xc0, 0xff],
            }),
        }
    }
}

impl Source for Coded<'_> {
    fn has(&self, samples: usize) -> bool {
        // Each code has at least two bits, but this is what the format goes by.
        self.bits.left() >= samples
    }

    #[inline(always)]
    fn next(&mut self, color: usize) -> Result<u8> {
        let size = self.sizes[color];
        let last = &mut self.last[color];
        let place = self.bits.ones(size)? as usize;
        let (value, count) = match place {
            0 => (self.bits.number(size)? as u8, size as usize),
            _ => (last[place - 1], place),
        };
        last[..count].rotate_right(1);
        last[0] = value;
        Ok(if size == 8 {
            value
        } else {
            stretch(value, size)
        })
    }
}

/// Reads rows of blocks from the row `from` on, as long as there can be another one. In each block
/// are all samples of luma, and then the two of chroma. Returns the row after the last one.
fn read_rows(
    mut source: impl Source,
    picture: &mut Picture<u8>,
    from: usize,
    is_rgb: bool,
) -> Result<usize> {
    let (shift_x, shift_y) = picture.chroma.shifts(1);
    let (width, height) = (picture.planes[0].width, picture.planes[0].height);
    // RGB starts with blue, and the first plane is green.
    let order = if is_rgb { [1, 0, 2] } else { [0, 1, 2] };
    let middle = if is_rgb { 0 } else { 0x80 };
    let blocks = width >> shift_x;
    let samples = blocks * ((1 << (shift_x + shift_y)) + 2);
    let mut planes = picture.planes.iter_mut();
    let planes = [(); 3].map(|_| &mut planes.next().unwrap().samples[..]);
    for y in (from..height).step_by(1 << shift_y) {
        if !source.has(samples) {
            return Ok(y);
        }
        for block in 0..blocks {
            for row in y..y + (1 << shift_y) {
                let start = row * width + (block << shift_x);
                for sample in &mut planes[order[0]][start..start + (1 << shift_x)] {
                    *sample = source.next(0)?;
                }
            }
            for color in 1..3 {
                planes[order[color]][(y >> shift_y) * blocks + block] =
                    source.next(color)? ^ middle;
            }
        }
    }
    Ok(height)
}

/// Reads parts that have codes. Each one has as many rows as there is data for. The result
/// tells whether all of them were there.
fn read_parts(
    data: &[u8],
    picture: &mut Picture<u8>,
    sizes: [u32; 3],
    is_rgb: bool,
) -> Result<Result<()>> {
    let count = usize::from(Bytes(data).small_word()?);
    let lengths = data.get(2..2 + 4 * count).ok_or(Error::UnexpectedEnd)?;
    let mut at = (2 + 4 * count).next_multiple_of(16);
    let mut from = 0;
    for &length in lengths.as_chunks().0 {
        let length = u32::from_le_bytes(length) as usize;
        let part = data.get(at..).and_then(|data| data.get(..length));
        // The length comes again, and then there is a gap.
        let Some(part) = part.and_then(|part| part.get(16..)) else {
            return Ok(Err(Error::UnexpectedEnd));
        };
        match read_rows(Coded::new(part, sizes), picture, from, is_rgb) {
            Ok(next) => from = next,
            Err(error) => return Ok(Err(error)),
        }
        at += length;
    }
    match from < picture.planes[0].height {
        true => Ok(Err(Error::UnexpectedEnd)),
        false => Ok(Ok(())),
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        let (start, data) = data.split_first_chunk::<16>().ok_or(Error::UnexpectedEnd)?;
        let unknown = Err(Error::Unsupported("this variant of Dxtory"));
        let &[colors, 0, 0, flags, ..] = start else {
            return unknown;
        };
        let (is_coded, is_upside_down) = (flags & 8 > 0, flags & 0x20 > 0);
        if flags & !0x28 != 1 {
            return unknown;
        }
        let (chroma, sizes) = match colors {
            1 | 4 => (ChromaFormat::Yuv444, [8; 3]),
            2 => (ChromaFormat::Yuv420, [8; 3]),
            3 => (ChromaFormat::Yuv410, [8; 3]),
            0x17 => (ChromaFormat::Yuv444, [5, 6, 5]),
            0x18 | 0x19 => (ChromaFormat::Yuv444, [5; 3]),
            _ => return unknown,
        };
        let is_rgb = !matches!(colors, 2..=4);
        let (shift_x, shift_y) = chroma.shifts(1);
        if width % (1 << shift_x) > 0 || height % (1 << shift_y) > 0 {
            return Err(Error::Unsupported("sizes that do not fit the chroma"));
        }
        // Each sample has at least two bits.
        check_size(width, height)?;
        if data.len() < width * height / 4 {
            return Err(Error::UnexpectedEnd);
        }
        let mut picture = Picture::tight(width, height, chroma, 3, 0)?;
        let result = match (is_coded, sizes) {
            (true, _) => read_parts(data, &mut picture, sizes, is_rgb)?,
            (_, [8, ..]) => read_all(Plain(Bytes(data)), &mut picture, is_rgb),
            _ => {
                let words = Words {
                    data: Bytes(data),
                    has_six: sizes[1] == 6,
                    word: 0,
                };
                read_all(words, &mut picture, is_rgb)
            }
        };
        if is_upside_down {
            for plane in &mut picture.planes {
                let mut rows = plane.samples.chunks_exact_mut(plane.width);
                while let (Some(first), Some(last)) = (rows.next(), rows.next_back()) {
                    first.swap_with_slice(last);
                }
            }
        }
        let mut info = FrameInfo::new(width, height, timestamp);
        if is_rgb {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}

/// Reads samples without codes.
fn read_all(source: impl Source, picture: &mut Picture<u8>, is_rgb: bool) -> Result<()> {
    match read_rows(source, picture, 0, is_rgb)? < picture.planes[0].height {
        true => Err(Error::UnexpectedEnd),
        false => Ok(()),
    }
}
