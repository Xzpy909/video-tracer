//! Sierra VMD. A packet changes a part of the picture, and can be packed twice.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::{show, vga_palette};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// The size of the header of the file.
const HEADER: usize = 816;

/// What is before each part of the picture.
const PREAMBLE: usize = 16;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// The most bytes that a packet can have before the second step.
    most: usize,
    first_palette: Option<Box<Palette>>,
    palette: Option<Box<Palette>>,
    canvas: Option<Canvas>,
    /// What to take from the place of each part.
    origin: (usize, usize),
    is_damaged: bool,
}

/// The second step to pack the data: copies from the last 4,096 bytes.
fn unpack(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut bytes = Bytes(data);
    let size = u32::from_le_bytes(bytes.array()?) as usize;
    if size > most {
        return Err(Error::Invalid("the size of the unpacked data"));
    }
    // Spaces are in front of the data, as far as it can reach.
    const SPACES: usize = 4096;
    let has_long = bytes.0.starts_with(&0x5678_1234u32.to_le_bytes());
    let start = if has_long { 0x111 } else { 0xfee };
    if has_long {
        bytes.take(4)?;
    }
    let mut unpacked = Vec::with_capacity(SPACES + size);
    unpacked.resize(SPACES, 0x20);
    let end = SPACES + size;
    while unpacked.len() < end {
        let tag = bytes.byte()?;
        for bit in 0..8 {
            if unpacked.len() == end {
                break;
            }
            if tag >> bit & 1 != 0 {
                unpacked.push(bytes.byte()?);
                continue;
            }
            let [low, high] = bytes.array()?;
            let place = usize::from(low) | usize::from(high & 0xf0) << 4;
            let mut count = usize::from(high & 15) + 3;
            if has_long && count == 18 {
                count += usize::from(bytes.byte()?);
            }
            if count > end - unpacked.len() {
                return Err(Error::Invalid("too much unpacked data"));
            }
            // The place is one in a ring of 4,096 bytes.
            let now = start + unpacked.len() - SPACES;
            let distance = (now + SPACES - 1 - place) % SPACES + 1;
            super::repeat(&mut unpacked, distance, count)?;
        }
    }
    unpacked.drain(..SPACES);
    Ok(unpacked)
}

/// Repeats pairs of pixels.
fn read_pairs(bytes: &mut Bytes, pixels: &mut [u32]) -> Result<()> {
    let (single, mut left) = pixels.split_at_mut(pixels.len() % 2);
    for pixel in single {
        *pixel = bytes.byte()?.into();
    }
    while !left.is_empty() {
        let count = bytes.byte()?;
        let part = left.split_at_mut_checked(2 * usize::from(count & 0x7f));
        let (part, rest) = part.ok_or(Error::Invalid("too many pixels in a row"))?;
        left = rest;
        if count & 0x80 != 0 {
            copy(part, bytes)?;
        } else {
            let pair: [u8; 2] = bytes.array()?;
            let pairs = part.iter_mut().zip(pair.iter().cycle());
            pairs.for_each(|(pixel, &new)| *pixel = new.into());
        }
    }
    Ok(())
}

fn copy(pixels: &mut [u32], bytes: &mut Bytes) -> Result<()> {
    let new = bytes.take(pixels.len())?;
    let pairs = pixels.iter_mut().zip(new);
    pairs.for_each(|(pixel, &new)| *pixel = new.into());
    Ok(())
}

/// Reads a row of pixels. Returns whether all of them are new.
fn read_row(bytes: &mut Bytes, kind: u8, pixels: &mut [u32]) -> Result<bool> {
    let mut is_new = true;
    let mut left = pixels;
    // At least one code is there, even if the row has no pixels.
    while !left.is_empty() {
        let byte = bytes.byte()?;
        let part = left.split_at_mut_checked(usize::from(byte & 0x7f) + 1);
        let (part, rest) = part.ok_or(Error::Invalid("too many pixels in a row"))?;
        left = rest;
        if byte & 0x80 == 0 {
            is_new = false;
        } else if kind == 3 && bytes.0.first() == Some(&0xff) {
            bytes.byte()?;
            read_pairs(bytes, part)?;
        } else {
            copy(part, bytes)?;
        }
    }
    Ok(is_new)
}

impl Decoder {
    /// Returns whether all of the picture is new.
    fn read(&mut self, data: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let (preamble, data) = data
            .split_first_chunk::<PREAMBLE>()
            .ok_or(Error::UnexpectedEnd)?;
        let word = |at: usize| usize::from(u16::from_le_bytes([preamble[at], preamble[at + 1]]));
        let (x, y) = (word(6), word(8));
        let size = [(word(10) + 1).checked_sub(x), (word(12) + 1).checked_sub(y)];
        let [Some(width), Some(height)] = size else {
            return Err(Error::Invalid("the size of a part"));
        };
        let is_all = (width, height) == (canvas.width, canvas.height);
        if is_all && (x, y) != (0, 0) {
            self.origin = (x, y);
        }
        let place = [x.checked_sub(self.origin.0), y.checked_sub(self.origin.1)];
        let (x, y) = match place {
            [Some(x), Some(y)] if x + width <= canvas.width && y + height <= canvas.height => {
                (x, y)
            }
            _ => return Err(Error::Invalid("a part outside of the picture")),
        };
        let mut bytes = Bytes(data);
        if preamble[15] & 2 != 0 {
            bytes.take(2)?;
            self.palette = Some(vga_palette(bytes.take(768)?));
        }
        let kind = bytes.byte()?;
        let unpacked;
        if kind & 0x80 != 0 {
            unpacked = unpack(bytes.0, self.most)?;
            bytes = Bytes(&unpacked);
        }
        let kind = kind & 0x7f;
        let mut is_new = is_all;
        for row in y..y + height {
            let pixels = &mut canvas.row(row)[x..x + width];
            match kind {
                1 | 3 => is_new &= read_row(&mut bytes, kind, pixels)?,
                2 => copy(pixels, &mut bytes)?,
                _ => return Err(Error::Invalid("how the pixels are packed")),
            }
        }
        Ok(is_new)
    }
}

impl Format for Decoder {
    /// Takes the header of the file.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let header: &[u8; HEADER] = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        let word = |at: usize| usize::from(u16::from_le_bytes([header[at], header[at + 1]]));
        self.size = Some((word(12), word(14)));
        self.most = word(800) | word(802) << 16;
        self.first_palette = Some(vga_palette(&header[28..][..768]));
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the header of the file"))?;
        check_size(size.0, size.1)?;
        let canvas = self.canvas.take();
        let mut canvas = canvas.unwrap_or_else(|| Canvas::new(size.0, size.1));
        // There is no picture to change at first, but games start with black.
        let result = self.read(data, &mut canvas);
        let palette = self.palette.as_ref().or(self.first_palette.as_ref());
        let palette = palette.ok_or(Error::Missing("the palette"))?;
        let look = (Pixels::Numbers, &**palette);
        let canvas = self.canvas.insert(canvas);
        show(
            canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.palette = None;
        self.canvas = None;
        self.origin = (0, 0);
        self.is_damaged = false;
    }
}
