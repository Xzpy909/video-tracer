//! Interplay C93. Blocks of 8x8 pixels have a few colors, or come from another place in this
//! picture or the last one.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::show;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;

/// All videos have this size.
const WIDTH: usize = 320;
const HEIGHT: usize = 192;

pub(crate) struct Decoder {
    /// The last picture, and the one before.
    last: [Canvas; 2],
    palette: Box<Palette>,
    has_picture: bool,
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        let empty = Canvas::new(WIDTH, HEIGHT);
        Decoder {
            last: [empty.clone(), empty],
            palette: Box::new([[0; 3]; 256]),
            has_picture: false,
            is_damaged: false,
        }
    }
}

/// Copies a square. What is behind the right edge comes from the left one, in the same row.
/// `from` is `None` for this picture.
fn copy(
    canvas: &mut Canvas,
    from: Option<&Canvas>,
    (x, y): (usize, usize),
    offset: usize,
    size: usize,
) -> Result<()> {
    let (left, top) = (offset % WIDTH, offset / WIDTH);
    if top + size > HEIGHT {
        return Err(Error::Invalid("a block from outside of the picture"));
    }
    if from.is_none() && top == y && (left.abs_diff(x) < 4 || left.abs_diff(x) > WIDTH - 4) {
        return Err(Error::Invalid("a block that is copied from itself"));
    }
    for row in 0..size {
        let source = (top + row) * WIDTH;
        let mut pixels = [0; 8];
        for (column, pixel) in pixels[..size].iter_mut().enumerate() {
            let place = source + (left + column) % WIDTH;
            *pixel = from.unwrap_or(canvas).pixels[place];
        }
        canvas.row(y + row)[x..x + size].copy_from_slice(&pixels[..size]);
    }
    Ok(())
}

/// The corners of the four blocks in one of 8x8 pixels.
fn quarters((x, y): (usize, usize)) -> [(usize, usize); 4] {
    [(x, y), (x + 4, y), (x, y + 4), (x + 4, y + 4)]
}

impl Decoder {
    /// Returns whether all of the picture is new.
    fn read(&mut self, data: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let mut bytes = Bytes(data);
        let flags = bytes.byte()?;
        let last = self.has_picture.then_some(&self.last[0]);
        let mut is_missing = false;
        let mut kinds = 0;
        for at in 0..WIDTH * HEIGHT / 64 {
            let place = (8 * (at % (WIDTH / 8)), 8 * (at / (WIDTH / 8)));
            if kinds == 0 {
                kinds = bytes.byte()?;
            }
            let kind = kinds & 15;
            kinds >>= 4;
            match kind {
                2 => {
                    let offset = bytes.small_word()?.into();
                    match last {
                        Some(last) => copy(canvas, Some(last), place, offset, 8)?,
                        None => is_missing = true,
                    }
                }
                6 | 7 => {
                    for place in quarters(place) {
                        let offset = bytes.small_word()?.into();
                        match last {
                            _ if kind == 7 => copy(canvas, None, place, offset, 4)?,
                            Some(last) => copy(canvas, Some(last), place, offset, 4)?,
                            None => is_missing = true,
                        }
                    }
                }
                8 => {
                    let colors: [u8; 2] = bytes.array()?;
                    for row in 0..8 {
                        let bits = bytes.byte()?;
                        let pixels = &mut canvas.row(place.1 + row)[place.0..place.0 + 8];
                        for (bit, pixel) in pixels.iter_mut().enumerate() {
                            *pixel = colors[usize::from(bits >> bit & 1)].into();
                        }
                    }
                }
                10 => {
                    for (x, y) in quarters(place) {
                        let colors: [u8; 2] = bytes.array()?;
                        let bits = bytes.small_word()?;
                        canvas.block(x, y, |at| colors[usize::from(bits >> at & 1)].into());
                    }
                }
                11 => {
                    for (x, y) in quarters(place) {
                        // The two upper rows share a color, and so do the two lower ones, the
                        // two columns on the left, and those on the right.
                        let colors: [u8; 4] = bytes.array()?;
                        let bits = bytes.small_word()?;
                        canvas.block(x, y, |at| match bits >> at & 1 {
                            0 => colors[3 * (at / 8)].into(),
                            _ => colors[1 + at % 4 / 2].into(),
                        });
                    }
                }
                13 => {
                    for (x, y) in quarters(place) {
                        let colors: [u8; 4] = bytes.array()?;
                        let bits = u32::from_le_bytes(bytes.array()?);
                        canvas.block(x, y, |at| colors[(bits >> (2 * at) & 3) as usize].into());
                    }
                }
                // This is what the picture before the last one had here.
                14 => is_missing |= !self.has_picture,
                15 => {
                    let pixels: [u8; 64] = bytes.array()?;
                    for (row, new) in pixels.as_chunks::<8>().0.iter().enumerate() {
                        let pixels = &mut canvas.row(place.1 + row)[place.0..place.0 + 8];
                        let pairs = pixels.iter_mut().zip(new);
                        pairs.for_each(|(pixel, &new)| *pixel = new.into());
                    }
                }
                _ => return Err(Error::Invalid("the kind of a block")),
            }
        }
        if flags & 1 != 0 {
            self.palette
                .copy_from_slice(bytes.array::<768>()?.as_chunks().0);
        }
        match is_missing {
            true => Err(Error::Missing("the picture before")),
            false => Ok(flags & 2 != 0),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // The new picture replaces the one before the last.
        let mut canvas = std::mem::replace(&mut self.last[1], Canvas::new(0, 0));
        let result = self.read(data, &mut canvas);
        self.last.swap(0, 1);
        self.last[0] = canvas;
        self.has_picture = true;
        let look = (Pixels::Numbers, &*self.palette);
        show(
            &self.last[0],
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        *self = Decoder::default();
    }
}
