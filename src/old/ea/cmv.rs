//! CMV. Blocks of 4x4 pixels come from one of the last two pictures, or are new.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::{PREAMBLE, copy_block, read_colors};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    palette: Box<Palette>,
    /// The last picture, and the one before.
    last: [Option<Canvas>; 2],
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            palette: Box::new([[0; 3]; 256]),
            last: [None, None],
        }
    }
}

/// Splits a byte into how far a block moves.
fn vector(byte: u8) -> (i32, i32) {
    (i32::from(byte & 15) - 7, i32::from(byte >> 4) - 7)
}

impl Decoder {
    fn read_header(&mut self, data: &[u8]) -> Result<()> {
        let mut bytes = Bytes(data);
        bytes.take(4)?;
        let size = (bytes.small_word()?.into(), bytes.small_word()?.into());
        // The number of colors, which is not needed, and the number of pictures in a second.
        bytes.take(4)?;
        let (first, count) = (bytes.small_word()?, bytes.small_word()?);
        check_size(size.0, size.1)?;
        if self.size != Some(size) {
            self.last = [None, None];
        }
        self.size = Some(size);
        read_colors(&mut bytes, &mut self.palette, first.into(), count.into());
        Ok(())
    }

    /// Returns whether all blocks were found.
    fn read_blocks(&self, data: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let [last, before] = &self.last;
        let (width, height) = (canvas.width, canvas.height);
        let kinds = data.split_at_checked(width * height / 16);
        let (kinds, new) = kinds.ok_or(Error::UnexpectedEnd)?;
        let mut new = Bytes(new);
        let mut is_complete = last.is_some();
        let places = (0..height / 4).flat_map(|y| (0..width / 4).map(move |x| (4 * x, 4 * y)));
        for (place, &kind) in places.zip(kinds) {
            let (from, kind) = match kind {
                0xff => (before, new.byte()?),
                _ => (last, kind),
            };
            if kind == 0xff {
                let pixels: [u8; 16] = new.array()?;
                canvas.block(place.0, place.1, |at| pixels[at].into());
            } else if let Some(from) = from {
                // It is normal that blocks are partly outside.
                copy_block(canvas, from, place, vector(kind), true);
            } else {
                is_complete = false;
            }
        }
        Ok(is_complete)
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
        let mut data = data;
        if data.starts_with(b"MVIh") || data.starts_with(b"hIVM") {
            let (header, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
            let &[_, _, _, _, a, b, c, d]: &[u8; PREAMBLE] = header;
            let size = u32::from_le_bytes([a, b, c, d]) as usize;
            self.read_header(rest)?;
            data = data.get(size..).ok_or(Error::UnexpectedEnd)?;
        }
        let size = self.size.ok_or(Error::Missing("the header of the video"))?;
        let (kind, data) = data
            .get(PREAMBLE..)
            .and_then(<[u8]>::split_first_chunk::<2>)
            .ok_or(Error::UnexpectedEnd)?;
        let is_key = kind[0] & 1 == 0;
        // Blocks may not fill the whole picture.
        let mut canvas = match &self.last[0] {
            Some(last) if !is_key => last.clone(),
            _ => Canvas::new(size.0, size.1),
        };
        let result = match is_key {
            true => {
                let pixels = canvas.pixels.iter_mut().zip(data);
                pixels.for_each(|(pixel, &new)| *pixel = new.into());
                match data.len() < canvas.pixels.len() {
                    true => Err(Error::UnexpectedEnd),
                    false => Ok(true),
                }
            }
            false => self.read_blocks(data, &mut canvas),
        };
        let flags = (is_key, result != Ok(true));
        let kind = Pixels::Numbers;
        canvas.show(size, kind, &self.palette, timestamp, flags, output)?;
        self.last.swap(0, 1);
        self.last[0] = Some(canvas);
        match result? {
            true => Ok(()),
            false => Err(Error::Missing("the picture before")),
        }
    }

    fn reset(&mut self) {
        self.last = [None, None];
    }
}
