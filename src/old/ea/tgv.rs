//! TGV. Key frames are packed like text. Other frames consist of blocks of 4x4 pixels that come
//! from the last picture or from a list.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::{PREAMBLE, copy_block, read_colors};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::{Bits, copy};
use crate::output::Output;
use crate::picture::check_size;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    palette: Box<Palette>,
    last: Option<Canvas>,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            palette: Box::new([[0; 3]; 256]),
            last: None,
        }
    }
}

/// Unpacks data that repeats parts of what came before. `most` is how much is needed.
fn unpack(data: &[u8], most: usize) -> (Vec<u8>, Result<()>) {
    let mut output = Vec::new();
    let mut read = || {
        let mut bytes = Bytes(data);
        let kind = bytes.array::<2>()?[0];
        if kind & 1 > 0 {
            // Another size.
            bytes.take(3)?;
        }
        bytes.take(3)?;
        while output.len() < most {
            let first = bytes.byte()?;
            let number = usize::from(first);
            let mut next = || bytes.byte().map(usize::from);
            let (new, distance, length) = match first {
                0..0x80 => (
                    number & 3,
                    (number & 0x60) << 3 | next()?,
                    (number >> 2 & 7) + 3,
                ),
                0x80..0xc0 => {
                    let second = next()?;
                    (
                        second >> 6,
                        (second & 0x3f) << 8 | next()?,
                        (number & 0x3f) + 4,
                    )
                }
                0xc0..0xe0 => {
                    let distance = (number & 0x10) << 12 | next()? << 8 | next()?;
                    (number & 3, distance, ((number & 12) << 6 | next()?) + 5)
                }
                0xe0..0xfc => (4 * (number & 31) + 4, 0, 0),
                0xfc.. => (number & 3, 0, 0),
            };
            output.extend(bytes.take(new)?);
            if length > 0 {
                copy(&mut output, distance + 1, length)?;
            } else if first >= 0xfc {
                break;
            }
        }
        match output.len() < most {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        }
    };
    let result = read();
    (output, result)
}

/// Reads a picture that depends on the last one, and starts as a copy of it. Returns whether all
/// vectors were inside of it.
fn read_blocks(data: &[u8], last: &Canvas, canvas: &mut Canvas) -> Result<bool> {
    let mut bytes = Bytes(data);
    let mut next = || bytes.small_word().map(usize::from);
    let (vector_count, new_count, packed_count) = (next()?, next()?, next()?);
    let size = next()? as u32;
    if !(1..=25).contains(&size) {
        return Err(Error::Invalid("the size of the numbers"));
    }
    bytes.take(4)?;
    let vectors = bytes.take((20 * vector_count).div_ceil(32) * 4)?;
    let mut bits = Bits::new(vectors);
    let vectors: Vec<_> = (0..vector_count)
        .map(|_| {
            let mut next = || {
                let value = bits.number(10)? as i32;
                Ok::<_, Error>(if value > 511 { value - 1024 } else { value })
            };
            Ok((next()?, next()?))
        })
        .collect::<Result<_>>()?;
    let mut blocks = bytes.take(16 * new_count)?.as_chunks::<16>().0.to_vec();
    for packed in bytes.take(8 * packed_count)?.as_chunks::<8>().0 {
        // Four colors, and two bits for each pixel. The last one comes first.
        let (colors, numbers) = packed.split_at(4);
        let pixel = |at: usize| colors[usize::from(numbers[at / 4] >> (2 * (at % 4)) & 3)];
        blocks.push(std::array::from_fn(|at| pixel(15 - at)));
    }
    let mut bits = Bits::new(bytes.0);
    let mut is_complete = true;
    for y in 0..canvas.height / 4 {
        for x in 0..canvas.width / 4 {
            let low = bits.number(size.min(16))?;
            let number = low | bits.number(size.saturating_sub(16))? << 16;
            if let Some(&vector) = vectors.get(number) {
                is_complete &= copy_block(canvas, last, (4 * x, 4 * y), vector, false);
            } else if let Some(block) = blocks.get(number - vector_count) {
                canvas.block(4 * x, 4 * y, |at| block[at].into());
            } else {
                is_complete = false;
            }
        }
    }
    Ok(is_complete)
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let is_key = data.starts_with(b"kVGT");
        let mut bytes = Bytes(data);
        bytes.take(PREAMBLE)?;
        let (size, canvas, result);
        if is_key {
            size = (bytes.small_word()?.into(), bytes.small_word()?.into());
            check_size(size.0, size.1)?;
            bytes.take(2)?;
            let count = bytes.small_word()?;
            bytes.take(4)?;
            read_colors(&mut bytes, &mut self.palette, 0, count.into());
            // What is missing stays as it was.
            let old = self.last.take().filter(|_| self.size == Some(size));
            let mut new = old.unwrap_or_else(|| Canvas::new(size.0, size.1));
            let (pixels, read) = unpack(bytes.0, size.0 * size.1);
            let pairs = new.pixels.iter_mut().zip(pixels);
            pairs.for_each(|(pixel, new)| *pixel = new.into());
            self.size = Some(size);
            (canvas, result) = (new, read.map(|()| true));
        } else {
            let missing = Error::Missing("the picture before");
            let last = self.last.as_ref().ok_or(missing)?;
            size = (last.width, last.height);
            let mut new = last.clone();
            result = read_blocks(bytes.0, last, &mut new);
            canvas = new;
        }
        let flags = (is_key, result != Ok(true));
        let kind = Pixels::Numbers;
        canvas.show(size, kind, &self.palette, timestamp, flags, output)?;
        self.last = Some(canvas);
        match result? {
            true => Ok(()),
            false => Err(Error::Invalid("a block that does not exist")),
        }
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
