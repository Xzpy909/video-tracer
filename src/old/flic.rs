//! FLIC, the animations of Autodesk Animator. Each packet has several chunks, which change the
//! palette or the pixels.

use super::{Bytes, Canvas, Palette, Pixels, read_palette};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

// What the chunks are.
const COLORS: u16 = 4;
const WORDS: u16 = 7;
const DARK_COLORS: u16 = 11;
const LINES: u16 = 12;
const BLACK: u16 = 13;
const ALL_RUNS: u16 = 15;
const COPY: u16 = 16;
const ALL_PIXEL_RUNS: u16 = 25;
const PIXEL_COPY: u16 = 26;
const PIXEL_LINES: u16 = 27;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    bits: u16,
    /// Whether all chunks have dark colors. This is so in one game.
    is_always_dark: bool,
    palette: Box<Palette>,
    /// The rows from top to bottom, without gaps.
    picture: Vec<u8>,
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            bits: 8,
            is_always_dark: false,
            palette: Box::new([[0; 3]; 256]),
            picture: Vec::new(),
            is_damaged: false,
        }
    }
}

impl Bytes<'_> {
    /// Writes a number of units into a row: either the same one again and again, or all new.
    /// What does not fit into the row is left out.
    fn write(&mut self, row: &mut [u8], count: usize, unit: usize, is_run: bool) -> Result<()> {
        if is_run {
            let value = self.take(unit)?;
            for target in row.chunks_mut(unit).take(count) {
                target.copy_from_slice(&value[..target.len()]);
            }
        } else {
            let values = self.take(count * unit)?;
            let size = values.len().min(row.len());
            row[..size].copy_from_slice(&values[..size]);
        }
        Ok(())
    }

    /// Changes parts of a row. `is_run` tells it for positive counts. Before each part, some
    /// units are skipped.
    fn parts(
        &mut self,
        row: &mut [u8],
        count: u16,
        (skip, unit): (usize, usize),
        is_run: bool,
    ) -> Result<()> {
        let mut at = 0;
        for _ in 0..count {
            let [skipped, length] = self.array()?;
            let length = length as i8;
            at = (at + usize::from(skipped) * skip).min(row.len());
            let size = usize::from(length.unsigned_abs());
            if size > 0 {
                self.write(&mut row[at..], size, unit, is_run == (length > 0))?;
            }
            at = (at + size * unit).min(row.len());
        }
        Ok(())
    }
}

impl Decoder {
    /// Reads a packet. Returns whether it draws all of the picture.
    fn draw(&mut self, data: &[u8], stride: usize) -> Result<bool> {
        let mut bytes = Bytes(data);
        let size = u32::from_le_bytes(bytes.array()?) as usize;
        bytes.take(2)?;
        let count = bytes.small_word()?;
        bytes.take(8)?;
        bytes.0 = &bytes.0[..bytes.0.len().min(size.saturating_sub(16))];
        let mut is_whole = false;
        for _ in 0..count {
            if bytes.0.len() < 6 {
                break;
            }
            let size = u32::from_le_bytes(bytes.array()?) as usize;
            let kind = bytes.small_word()?;
            let size = size.checked_sub(6);
            let size = size.ok_or(Error::Invalid("the size of a chunk"))?;
            let chunk = bytes.take(size.min(bytes.0.len()))?;
            is_whole |= self.draw_chunk(kind, Bytes(chunk), stride)?;
        }
        Ok(is_whole)
    }

    fn draw_chunk(&mut self, kind: u16, mut bytes: Bytes, stride: usize) -> Result<bool> {
        let has_palette = self.bits == 8;
        let unit = usize::from(self.bits).div_ceil(8);
        let height = self.picture.len() / stride;
        match kind {
            COLORS | DARK_COLORS if has_palette => {
                let is_dark = kind == DARK_COLORS || self.is_always_dark;
                self.read_colors(bytes, is_dark)?;
            }
            LINES if unit == 1 => {
                let first = usize::from(bytes.small_word()?);
                let count = usize::from(bytes.small_word()?);
                for row in self.picture.chunks_mut(stride).skip(first).take(count) {
                    let parts = bytes.byte()?;
                    bytes.parts(row, parts.into(), (1, 1), false)?;
                }
            }
            WORDS | PIXEL_LINES if self.bits > 1 => {
                let mut left = bytes.small_word()?;
                let mut y = 0;
                while left > 0 {
                    let code = bytes.small_word()?;
                    if code >> 14 == 3 || (!has_palette && code >> 15 == 1) {
                        y += usize::from(code.wrapping_neg());
                        continue;
                    }
                    let row = self.picture.chunks_mut(stride).nth(y);
                    let row = row.ok_or(Error::Invalid("there are too many rows"))?;
                    match code >> 14 {
                        0 | 1 if !has_palette => bytes.parts(row, code, (unit, unit), false)?,
                        // Here pixels always change in pairs.
                        0 => bytes.parts(row, code, (1, 2), false)?,
                        2 => {
                            // A row with an odd width has this before its other changes.
                            row[stride - 1] = code as u8;
                            continue;
                        }
                        _ => return Err(Error::Invalid("the changes of a row")),
                    }
                    left -= 1;
                    y += 1;
                }
            }
            BLACK => {
                self.picture.fill(0);
                return Ok(true);
            }
            ALL_RUNS | ALL_PIXEL_RUNS if kind == ALL_RUNS || unit > 1 => {
                let unit = if kind == ALL_RUNS { 1 } else { unit };
                for row in self.picture.chunks_mut(stride) {
                    // How many parts there are, which does not fit into a byte for wide pictures.
                    bytes.byte()?;
                    let mut at = 0;
                    while at < stride {
                        let length = bytes.byte()? as i8;
                        if length == 0 {
                            return Err(Error::Invalid("an empty run"));
                        }
                        let size = usize::from(length.unsigned_abs());
                        bytes.write(&mut row[at..], size, unit, length > 0)?;
                        at += size * unit;
                    }
                }
                return Ok(true);
            }
            COPY | PIXEL_COPY if self.bits > 1 => {
                // Rows are as long as a multiple of four or two pixels.
                let source = bytes.0.len() / height;
                if source < stride {
                    return Err(Error::UnexpectedEnd);
                }
                let rows = self.picture.chunks_mut(stride);
                for (row, source) in rows.zip(bytes.0.chunks(source)) {
                    row.copy_from_slice(&source[..stride]);
                }
                return Ok(true);
            }
            // Small pictures for a preview, and anything else that programs add.
            _ => {}
        }
        Ok(false)
    }

    fn read_colors(&mut self, mut bytes: Bytes, is_dark: bool) -> Result<()> {
        let count = bytes.small_word()?;
        let mut next = 0;
        for _ in 0..count {
            let [skipped, count] = bytes.array()?;
            next += usize::from(skipped);
            for _ in 0..if count == 0 { 256 } else { count.into() } {
                let color = bytes.array::<3>()?;
                if next > 255 {
                    next = 0;
                }
                self.palette[next] = match is_dark {
                    // These have only six bits.
                    true => color.map(|part| part << 2 | part >> 4 & 3),
                    false => color,
                };
                next += 1;
            }
        }
        Ok(())
    }

    fn canvas(&self, (width, height): (usize, usize), stride: usize) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        let rows = canvas.pixels.chunks_mut(width);
        for (pixels, row) in rows.zip(self.picture.chunks(stride)) {
            for (x, pixel) in pixels.iter_mut().enumerate() {
                *pixel = match self.bits {
                    1 => u32::from(row[x / 8] >> (7 - x % 8) & 1),
                    8 => row[x].into(),
                    24 => u32::from_le_bytes([row[3 * x], row[3 * x + 1], row[3 * x + 2], 0]),
                    _ => u16::from_le_bytes([row[2 * x], row[2 * x + 1]]).into(),
                };
            }
        }
        canvas
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    /// Takes the start of the file, which is shorter in one game. AVI and MOV files can have a
    /// palette instead.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let word = |at: usize| u16::from_le_bytes([config[at], config[at + 1]]);
        self.bits = 8;
        self.is_always_dark = config.len() == 12;
        if config.len() == 128 {
            self.bits = match (word(4), word(12)) {
                (_, 0) => 8,
                // This kind of file says 16 for 15 bits.
                (0xaf12, 16) => 15,
                (_, bits) => bits,
            };
        }
        if matches!(config.len(), 12 | 128) && self.size.is_none() {
            self.size = Some((word(8).into(), word(10).into()));
        }
        if config.len() == 1024
            && let Some(palette) = read_palette(config)
        {
            self.palette = palette;
        }
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let black_and_white;
        let (kind, palette) = match self.bits {
            1 => {
                let mut palette = [[0; 3]; 256];
                palette[1] = [255; 3];
                black_and_white = palette;
                (Pixels::Numbers, Some(&black_and_white))
            }
            8 => (Pixels::Numbers, None),
            15 => (Pixels::Bits15, None),
            16 => (Pixels::Bits16, None),
            24 => (Pixels::Rgb, None),
            _ => return Err(Error::Unsupported("this number of bits per pixel")),
        };
        let stride = match self.bits {
            1 => size.0.div_ceil(8),
            bits => size.0 * usize::from(bits).div_ceil(8),
        };
        self.picture.resize(stride * size.1, 0);
        let result = self.draw(data, stride);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let flags = (is_key, self.is_damaged);
        let palette = palette.unwrap_or(&self.palette);
        let canvas = self.canvas(size, stride);
        canvas.show(size, kind, palette, timestamp, flags, output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.picture.clear();
        self.is_damaged = false;
    }
}
