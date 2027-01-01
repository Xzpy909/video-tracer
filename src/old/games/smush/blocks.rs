//! Pictures of `ANIM` files with blocks that come from earlier ones.

use super::super::super::Bytes;
use super::tables::{SMALL_VECTORS, VECTORS};
use super::{Object, Small, copy, glyph, offset, rows, unpack};
use crate::error::{Error, Result};

const BAD_VECTOR: Error = Error::Invalid("a block from outside of the picture");

/// Gives the color between each two others.
type Between = [[u8; 256]; 256];

fn read_between(bytes: &mut Bytes, between: &mut Between) -> Result<()> {
    let data = bytes.take(256 * 257 / 2)?;
    let mut data = data.iter();
    for first in 0..256 {
        for (second, &color) in (first..256).zip(&mut data) {
            between[first][second] = color;
            between[second][first] = color;
        }
    }
    Ok(())
}

/// A picture with half of the width and height. The other pixels are between these.
fn read_half(
    bytes: &mut Bytes,
    new: &mut [u8],
    (width, height): (usize, usize),
    between: &Between,
) -> Result<()> {
    let color = |a: u8, b: u8| between[usize::from(a)][usize::from(b)];
    let count = width.div_ceil(2);
    let data = bytes.take(count * height.div_ceil(2))?;
    for (pair, data) in new.chunks_mut(2 * width).zip(data.chunks_exact(count)) {
        let mut last = data[0];
        for (pixels, &next) in pair[width..].chunks_mut(2).zip(data) {
            // The last column has no pair if the width is odd.
            pixels[0] = if pixels.len() > 1 {
                color(last, next)
            } else {
                next
            };
            pixels[pixels.len() - 1] = next;
            last = next;
        }
        pair[width] = data[0];
    }
    new.copy_within(width..2 * width, 0);
    for y in (2..height - 1).step_by(2) {
        for at in y * width..(y + 1) * width {
            new[at] = color(new[at - width], new[at + width]);
        }
    }
    Ok(())
}

/// Takes bytes from runs.
struct Runs<'a, 'b> {
    bytes: &'b mut Bytes<'a>,
    left: usize,
    /// The byte that is repeated.
    value: Option<u8>,
}

impl Runs<'_, '_> {
    fn next(&mut self) -> Result<u8> {
        if self.left == 0 {
            let code = self.bytes.byte()?;
            self.left = usize::from(code >> 1) + 1;
            self.value = (code & 1 == 1).then(|| self.bytes.byte()).transpose()?;
        }
        self.left -= 1;
        self.value.map_or_else(|| self.bytes.byte(), Ok)
    }
}

/// Copies a block of 4x4 pixels. What is above or below the old picture is 0.
fn copy_small(new: &mut [u8], old: &[u8], at: usize, offset: isize, stride: usize) {
    for (row, pixels) in rows(new, at, stride, 4).enumerate() {
        for (column, pixel) in pixels.iter_mut().enumerate() {
            let from = (at + row * stride + column).checked_add_signed(offset);
            *pixel = from.and_then(|from| old.get(from)).copied().unwrap_or(0);
        }
    }
}

/// Fills a block with pixels that are twice as large.
fn fill_double(new: &mut [u8], at: usize, stride: usize, colors: &[u8; 16]) {
    for (y, row) in rows(new, at, stride, 8).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            *pixel = colors[y / 2 * 4 + x / 2];
        }
    }
}

/// What a block of version 47 needs besides the new picture.
struct Old<'a> {
    last: &'a [u8],
    other: &'a [u8],
    stride: usize,
    /// Four colors that are used often.
    colors: [u8; 4],
}

impl Old<'_> {
    fn read(&self, bytes: &mut Bytes, new: &mut [u8], at: usize, size: usize) -> Result<()> {
        let stride = self.stride;
        let code = bytes.byte()?;
        let mut fill = |color: u8| rows(new, at, stride, size).for_each(|row| row.fill(color));
        match code {
            0xff if size == 2 => {
                for row in rows(new, at, stride, 2) {
                    row.copy_from_slice(bytes.take(2)?);
                }
            }
            0xff => {
                let half = size / 2;
                for at in [at, at + half, at + half * stride, at + half * stride + half] {
                    self.read(bytes, new, at, half)?;
                }
            }
            0xfe => fill(bytes.byte()?),
            0xfd => {
                let [number, first, second] = bytes.array()?;
                let mut bits = glyph(number, size).iter();
                for pixel in rows(new, at, stride, size).flatten() {
                    let is_first = bits.next().is_some_and(|bit| *bit);
                    *pixel = if is_first { first } else { second };
                }
            }
            0xfc => {
                copy(new, self.last, (at, 0), stride, size);
            }
            0xf8.. => fill(self.colors[usize::from(code & 7)]),
            _ => {
                let offset = offset(VECTORS[usize::from(code)], stride);
                if !copy(new, self.other, (at, offset), stride, size) {
                    return Err(BAD_VECTOR);
                }
            }
        }
        Ok(())
    }
}

/// Reads a block of version 48.
fn read_48(bytes: &mut Bytes, new: &mut [u8], old: &[u8], at: usize, stride: usize) -> Result<()> {
    let vector = |code: u8| {
        // The last one is not in the table.
        let vector = SMALL_VECTORS[0].get(usize::from(code));
        // It has 16 bits.
        offset(vector.copied().unwrap_or((0, 0)), stride) as i16
    };
    let code = bytes.byte()?;
    // Copies all parts of the block.
    let (size, has_bytes) = match code {
        0xff => {
            fill_double(new, at, stride, &[bytes.byte()?; 16]);
            return Ok(());
        }
        0xfd => {
            let colors: [u8; 4] = bytes.array()?;
            let colors = std::array::from_fn(|at| colors[at / 8 * 2 + at % 4 / 2]);
            fill_double(new, at, stride, &colors);
            return Ok(());
        }
        0xfa => {
            fill_double(new, at, stride, &bytes.array()?);
            return Ok(());
        }
        0xf7 => {
            for row in rows(new, at, stride, 8) {
                row.copy_from_slice(&bytes.take(8)?[..row.len()]);
            }
            return Ok(());
        }
        0xfe => (8, false),
        0xfc => (4, true),
        0xfb => (4, false),
        0xf9 => (2, true),
        0xf8 => (2, false),
        _ => {
            return match copy(new, old, (at, vector(code).into()), stride, 8) {
                true => Ok(()),
                false => Err(BAD_VECTOR),
            };
        }
    };
    for y in (0..8).step_by(size) {
        for x in (0..8).step_by(size) {
            let offset = match has_bytes {
                true => vector(bytes.byte()?),
                false => bytes.small_word()? as i16,
            };
            let at = at + y * stride + x;
            if !copy(new, old, (at, offset.into()), stride, size) {
                return Err(BAD_VECTOR);
            }
        }
    }
    Ok(())
}

impl Small {
    /// Reads a picture and copies it to the screen. Returns whether all of it is new.
    pub fn read_blocks(&mut self, bytes: &mut Bytes, object: &Object) -> Result<bool> {
        // How to keep the picture for later ones.
        let (is_new, kind) = match object.kind {
            37 => (self.read_37(bytes, object.size)?, 0),
            47 => self.read_47(bytes, object.size)?,
            _ => (self.read_48(bytes, object.size)?, 1),
        };
        let has_last = is_new || self.has_blocks;
        self.has_blocks = has_last;
        let (width, height) = self.frames.size;
        let new = &self.frames.frames[0];
        if object.size == self.frames.size {
            self.screen.copy_from_slice(new);
        } else if let (Ok(left), Ok(top)) = (object.place.0.try_into(), object.place.1.try_into()) {
            let (left, top): (usize, usize) = (left, top);
            let count = object.size.0.min(width.saturating_sub(left));
            let rows = self.screen[..width * height].chunks_mut(width).skip(top);
            for (row, new) in rows.zip(new.chunks(object.size.0)).take(object.size.1) {
                row[left..left + count].copy_from_slice(&new[..count]);
            }
        }
        self.frames.rotate(kind);
        match has_last {
            true => Ok(is_new),
            false => Err(Error::Missing("the picture before")),
        }
    }

    fn read_37(&mut self, bytes: &mut Bytes, (width, height): (usize, usize)) -> Result<bool> {
        let [kind, vectors] = bytes.array()?;
        let number = bytes.small_word()?;
        let count = u32::from_le_bytes(bytes.array()?) as usize;
        bytes.take(4)?;
        let flags = bytes.byte()?;
        bytes.take(3)?;
        if (number & 1 != 0 || flags & 1 == 0) && !matches!(kind, 0 | 2) {
            self.frames.frames.swap(0, 2);
        }
        let vectors = SMALL_VECTORS.get(usize::from(vectors));
        let vectors = vectors.ok_or(Error::Invalid("the number of a table with vectors"))?;
        // The last one is not in the table.
        let vector = |code: u8| {
            let vector = vectors.get(usize::from(code));
            offset(vector.copied().unwrap_or((0, 0)), width)
        };
        let [new, _, old] = &mut self.frames.frames;
        let pixels = width * height;
        let places = (0..height.div_ceil(4)).flat_map(|y| {
            let start = 4 * y * width;
            (start..start + width).step_by(4)
        });
        match kind {
            0 => {
                new[..pixels].copy_from_slice(bytes.take(pixels)?);
                old.fill(0);
                Ok(true)
            }
            2 => {
                let count = count.min(pixels);
                unpack(bytes, &mut new[..count])?;
                old.fill(0);
                Ok(count == pixels)
            }
            1 => {
                let old = &old[..pixels];
                let mut runs = Runs {
                    bytes,
                    left: 0,
                    value: None,
                };
                for at in places {
                    let code = runs.next()?;
                    if code == 0xff {
                        for pixel in rows(new, at, width, 4).flatten() {
                            *pixel = runs.next()?;
                        }
                    } else {
                        copy_small(new, old, at, vector(code), width);
                    }
                }
                Ok(false)
            }
            3 | 4 => {
                let old = &old[..pixels];
                let mut skipped = 0;
                for at in places {
                    if skipped > 0 {
                        skipped -= 1;
                        copy_small(new, old, at, 0, width);
                        continue;
                    }
                    let code = bytes.byte()?;
                    match code {
                        0xff => {
                            for row in rows(new, at, width, 4) {
                                row.copy_from_slice(&bytes.take(4)?[..row.len()]);
                            }
                        }
                        0xfe if flags & 4 != 0 => {
                            for (row, color) in rows(new, at, width, 4).zip(bytes.take(4)?) {
                                row.fill(*color);
                            }
                        }
                        0xfd if flags & 4 != 0 => {
                            let color = bytes.byte()?;
                            rows(new, at, width, 4).for_each(|row| row.fill(color));
                        }
                        _ => {
                            copy_small(new, old, at, vector(code), width);
                            if kind == 4 && code == 0 {
                                skipped = bytes.byte()?;
                            }
                        }
                    }
                }
                Ok(false)
            }
            _ => Err(Error::Unsupported("this kind of picture")),
        }
    }

    fn read_47(&mut self, bytes: &mut Bytes, size: (usize, usize)) -> Result<(bool, u8)> {
        let (width, height) = size;
        let number = bytes.small_word()?;
        let [kind, rotation, flags] = bytes.array()?;
        bytes.take(3)?;
        let colors = bytes.array()?;
        let [last_color, other_color] = bytes.array()?;
        let count = u32::from_le_bytes(bytes.array()?) as usize;
        bytes.take(8)?;
        if flags & 1 != 0 {
            read_between(bytes, &mut self.between)?;
        }
        let pixels = width * height;
        let [new, last, other] = &mut self.frames.frames;
        let is_first = number == 0;
        if is_first {
            last[..pixels].fill(last_color);
            other[..pixels].fill(other_color);
        }
        let is_next = is_first
            || self
                .number
                .is_some_and(|last| last.checked_add(1) == Some(number));
        self.number = Some(number);
        let mut is_new = is_first;
        match kind {
            0 => {
                new[..pixels].copy_from_slice(bytes.take(pixels)?);
                is_new = true;
            }
            1 => {
                read_half(bytes, new, size, &self.between)?;
                is_new = true;
            }
            2 if is_next => {
                let old = Old {
                    last,
                    other,
                    stride: width,
                    colors,
                };
                for y in (0..height).step_by(8) {
                    for x in (0..width).step_by(8) {
                        old.read(bytes, new, y * width + x, 8)?;
                    }
                }
            }
            2 => return Err(Error::Missing("the picture before")),
            3 => new[..pixels].copy_from_slice(&other[..pixels]),
            4 => new[..pixels].copy_from_slice(&last[..pixels]),
            5 => {
                let count = count.min(pixels);
                unpack(bytes, &mut new[..count])?;
                is_new |= count == pixels;
            }
            _ => return Err(Error::Unsupported("this kind of picture")),
        }
        Ok((is_new, if is_next { rotation } else { 0 }))
    }

    fn read_48(&mut self, bytes: &mut Bytes, size: (usize, usize)) -> Result<bool> {
        let (width, height) = size;
        let [kind, vectors] = bytes.array()?;
        let number = bytes.small_word()?;
        let count = u32::from_le_bytes(bytes.array()?) as usize;
        bytes.take(4)?;
        let flags = bytes.byte()?;
        bytes.take(3)?;
        if vectors != 1 {
            return Err(Error::Unsupported("the number of a table with vectors"));
        }
        if flags & 8 != 0 {
            read_between(bytes, &mut self.between)?;
        }
        let [new, _, old] = &mut self.frames.frames;
        let is_first = number == 0;
        if is_first {
            old.fill(0);
        }
        let is_next = is_first
            || self
                .number
                .is_some_and(|last| last.checked_add(1) == Some(number));
        self.number = Some(number);
        let pixels = width * height;
        match kind {
            0 => new[..pixels].copy_from_slice(bytes.take(pixels)?),
            2 => {
                let new = new.get_mut(..count);
                unpack(bytes, new.ok_or(Error::Invalid("the size of the picture"))?)?;
                return Ok(is_first || count >= pixels);
            }
            3 if is_next => {
                for y in (0..height).step_by(8) {
                    for x in (0..width).step_by(8) {
                        read_48(bytes, new, old, y * width + x, width)?;
                    }
                }
                return Ok(is_first);
            }
            3 => return Err(Error::Missing("the picture before")),
            5 => read_half(bytes, new, size, &self.between)?,
            // Nothing is new in these.
            6 => return Ok(is_first),
            _ => return Err(Error::Unsupported("this kind of picture")),
        }
        Ok(true)
    }
}
