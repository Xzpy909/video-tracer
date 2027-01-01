//! Pictures of `SANM` files, which have 16 bits per pixel.

use super::super::super::Bytes;
use super::tables::VECTORS;
use super::{Frames, copy, glyph, offset, rows, unpack};
use crate::error::{Error, Result};
use crate::picture::check_size;

/// The header of a picture.
const HEADER: usize = 560;

/// What a block needs besides the new picture.
struct Old<'a> {
    last: &'a [u16],
    other: &'a [u16],
    stride: usize,
    /// Four colors that are used often.
    colors: [u16; 4],
    palette: &'a [u16; 256],
}

impl Old<'_> {
    /// Takes a color, or its number in the palette.
    fn color(&self, bytes: &mut Bytes, has_palette: bool) -> Result<u16> {
        match has_palette {
            true => Ok(self.palette[usize::from(bytes.byte()?)]),
            false => bytes.small_word(),
        }
    }

    fn read(&self, bytes: &mut Bytes, new: &mut [u16], at: usize, size: usize) -> Result<()> {
        let stride = self.stride;
        let code = bytes.byte()?;
        let mut fill = |color: u16| rows(new, at, stride, size).for_each(|row| row.fill(color));
        match code {
            0xff if size > 2 => {
                let half = size / 2;
                for at in [at, at + half, at + half * stride, at + half * stride + half] {
                    self.read(bytes, new, at, half)?;
                }
            }
            0xf7 | 0xf8 | 0xff if size == 2 => {
                for pixel in rows(new, at, stride, 2).flatten() {
                    *pixel = self.color(bytes, code == 0xf7)?;
                }
            }
            0xfe => fill(bytes.small_word()?),
            0xfd => fill(self.color(bytes, true)?),
            0xf9..0xfd => fill(self.colors[usize::from(code - 0xf9)]),
            0xf7.. => {
                let mut bits = glyph(bytes.byte()?, size).iter();
                let first = self.color(bytes, code == 0xf7)?;
                let second = self.color(bytes, code == 0xf7)?;
                for pixel in rows(new, at, stride, size).flatten() {
                    let is_first = bits.next().is_some_and(|bit| *bit);
                    *pixel = if is_first { first } else { second };
                }
            }
            0xf6 => {
                copy(new, self.last, (at, 0), stride, size);
            }
            _ => {
                let offset = match code {
                    0xf5 => (bytes.small_word()? as i16).into(),
                    _ => offset(VECTORS[usize::from(code)], stride),
                };
                // Blocks from outside stay as they are, here and in the games.
                copy(new, self.other, (at, offset), stride, size);
            }
        }
        Ok(())
    }
}

/// Reads a picture. Returns which of the old ones it becomes, and whether all of it is new.
#[allow(clippy::type_complexity)]
pub(super) fn read(
    data: &[u8],
    frames: Option<Frames<u16>>,
) -> Result<(Frames<u16>, u8, Result<bool>)> {
    let (header, rest) = data
        .split_first_chunk::<HEADER>()
        .ok_or(Error::UnexpectedEnd)?;
    let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let size = |at: usize| usize::from(word(at)) | usize::from(word(at + 2)) << 16;
    let size = (size(8), size(12));
    check_size(size.0, size.1)?;
    let frames = frames.filter(|frames| frames.size == size);
    let has_last = frames.is_some();
    let mut frames = frames.unwrap_or_else(|| Frames::new(size));
    let (width, pixels) = (size.0, size.0 * size.1);
    let (is_first, kind, rotation) = (word(16) == 0, header[18], header[19]);
    let [new, last, other] = &mut frames.frames;
    if is_first {
        last[..pixels].fill(word(32));
        other[..pixels].fill(word(32));
    }
    let palette = std::array::from_fn(|at| word(40 + 2 * at));
    let old = Old {
        last,
        other,
        stride: width,
        colors: std::array::from_fn(|at| word(24 + 2 * at)),
        palette: &palette,
    };
    let mut bytes = Bytes(rest);
    let mut read = || {
        let numbers;
        let packed = match kind {
            0 => {
                let words = bytes.take(2 * pixels)?.as_chunks().0;
                let pairs = new.iter_mut().zip(words);
                pairs.for_each(|(pixel, word)| *pixel = u16::from_le_bytes(*word));
                return Ok(true);
            }
            2 => {
                for y in (0..size.1).step_by(8) {
                    for x in (0..width).step_by(8) {
                        old.read(&mut bytes, new, y * width + x, 8)?;
                    }
                }
                return Ok(false);
            }
            3 => {
                new.copy_from_slice(old.other);
                return Ok(false);
            }
            4 => {
                new.copy_from_slice(old.last);
                return Ok(false);
            }
            5 => {
                let mut words = vec![0; 2 * new.len()];
                unpack(&mut bytes, &mut words)?;
                let pairs = new.iter_mut().zip(words.as_chunks().0);
                pairs.for_each(|(pixel, word)| *pixel = u16::from_le_bytes(*word));
                return Ok(true);
            }
            6 => bytes.take(pixels)?,
            8 => {
                let mut all = vec![0; pixels];
                unpack(&mut bytes, &mut all)?;
                numbers = all;
                &numbers
            }
            _ => return Err(Error::Unsupported("this kind of picture")),
        };
        for (pixel, &number) in new.iter_mut().zip(packed) {
            *pixel = palette[usize::from(number)];
        }
        Ok(true)
    };
    let result = match read() {
        Ok(false) if !is_first && !has_last => Err(Error::Missing("the picture before")),
        result => result.map(|is_new| is_new || is_first),
    };
    Ok((frames, rotation, result))
}
