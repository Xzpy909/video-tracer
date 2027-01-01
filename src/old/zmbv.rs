//! Zip Motion Blocks Video, in which DOSBox records games. Blocks move, and then some of their
//! bits change. All packets up to the next key frame are packed together.

use super::{Bytes, Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::{skip_header, unpack};
use crate::output::Output;
use crate::picture::check_size;

/// How far back packed data can repeat something.
const WINDOW: usize = 1 << 15;

/// What a key frame tells, and the last picture.
struct Video {
    kind: Pixels,
    /// How many bytes a pixel has.
    bytes: usize,
    block: (usize, usize),
    /// What was unpacked last, if anything is packed.
    window: Option<Vec<u8>>,
    palette: Palette,
    canvas: Canvas,
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    video: Option<Video>,
}

/// Takes pixels from some bytes.
fn pixels(data: &[u8], size: usize) -> impl Iterator<Item = u32> {
    data.chunks_exact(size).map(|bytes| match *bytes {
        [byte] => byte.into(),
        [low, high] => u16::from_le_bytes([low, high]).into(),
        _ => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]),
    })
}

impl Video {
    fn new(header: [u8; 6], (width, height): (usize, usize)) -> Result<Video> {
        let [0, 1, compression, format, across, down] = header else {
            return Err(Error::Unsupported("this version"));
        };
        let (kind, bytes) = match format {
            4 => (Pixels::Numbers, 1),
            5 => (Pixels::Bits15, 2),
            6 => (Pixels::Bits16, 2),
            7 => (Pixels::Rgb, 3),
            8 => (Pixels::Rgb, 4),
            _ => return Err(Error::Unsupported("this number of bits per pixel")),
        };
        if across == 0 || down == 0 {
            return Err(Error::Invalid("the size of the blocks"));
        }
        Ok(Video {
            kind,
            bytes,
            block: (across.into(), down.into()),
            window: match compression {
                0 => None,
                1 => Some(Vec::new()),
                _ => return Err(Error::Unsupported("this compression")),
            },
            palette: [[0; 3]; 256],
            canvas: Canvas::new(width, height),
        })
    }

    /// Draws a picture that needs no other one.
    fn draw_all(&mut self, data: &[u8]) -> Result<()> {
        let mut data = Bytes(data);
        if self.kind == Pixels::Numbers {
            self.palette
                .as_flattened_mut()
                .copy_from_slice(data.take(768)?);
        }
        if data.0.len() != self.canvas.pixels.len() * self.bytes {
            return Err(Error::Invalid("the size of the picture"));
        }
        let places = self.canvas.pixels.iter_mut();
        places
            .zip(pixels(data.0, self.bytes))
            .for_each(|(place, pixel)| *place = pixel);
        Ok(())
    }

    /// Changes the picture.
    fn change(&mut self, data: &[u8], has_colors: bool) -> Result<()> {
        let mut data = Bytes(data);
        if has_colors && self.kind == Pixels::Numbers {
            let changes = data.take(768)?;
            let colors = self.palette.as_flattened_mut().iter_mut();
            colors.zip(changes).for_each(|(color, by)| *color ^= by);
        }
        let Canvas { width, height, .. } = self.canvas;
        let across = width.div_ceil(self.block.0);
        let count = across * height.div_ceil(self.block.1);
        let vectors = data.take((2 * count).next_multiple_of(4))?;
        let mut canvas = Canvas::new(width, height);
        for (number, &[x_part, y_part]) in vectors.as_chunks().0[..count].iter().enumerate() {
            let x = number % across * self.block.0;
            let y = number / across * self.block.1;
            let size = (self.block.0.min(width - x), self.block.1.min(height - y));
            let by = [x_part, y_part].map(|part| isize::from(part as i8 >> 1));
            // What comes from outside is 0.
            let inside = |at: usize, by: isize, size: usize, end: usize| {
                let place = |at: usize| at.saturating_add_signed(by).min(end);
                let first = place(at);
                let skipped = (first as isize - at as isize - by).clamp(0, size as isize);
                (first, skipped as usize, place(at + size) - first)
            };
            let (from_x, left, columns) = inside(x, by[0], size.0, width);
            let (from_y, above, rows) = inside(y, by[1], size.1, height);
            for row in 0..rows {
                let from = &self.canvas.row(from_y + row)[from_x..][..columns];
                canvas.row(y + above + row)[x + left..][..columns].copy_from_slice(from);
            }
            if x_part & 1 == 1 {
                let changes = data.take(size.0 * size.1 * self.bytes)?;
                let rows = changes.chunks_exact(size.0 * self.bytes);
                for (row, changes) in rows.enumerate() {
                    let places = canvas.row(y + row)[x..].iter_mut();
                    places
                        .zip(pixels(changes, self.bytes))
                        .for_each(|(place, by)| *place ^= by);
                }
            }
        }
        self.canvas = canvas;
        Ok(())
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        if data.is_empty() {
            return Ok(());
        }
        let mut data = Bytes(data);
        let flags = data.byte()?;
        let is_key = flags & 1 == 1;
        // After an error nothing can be unpacked until the next key frame, so this stays empty.
        let mut video = match self.video.take() {
            _ if is_key => {
                let video = Video::new(data.array()?, size)?;
                if video.window.is_some() {
                    data.0 = skip_header(data.0)?;
                }
                video
            }
            Some(video) => video,
            None => return Err(Error::Missing("a key frame")),
        };
        let has_colors = flags & 2 == 2;
        let mut window = video.window.take();
        let data = match &mut window {
            None => data.0,
            Some(window) => {
                window.drain(..window.len().saturating_sub(WINDOW));
                let start = window.len();
                let most = start + 4 * (size.0 + 255) * (size.1 + 64);
                unpack(data.0, window, most)?;
                &window[start..]
            }
        };
        match is_key {
            true => video.draw_all(data)?,
            false => video.change(data, has_colors)?,
        }
        video.window = window;
        let (canvas, palette) = (&video.canvas, &video.palette);
        canvas.show(
            size,
            video.kind,
            palette,
            timestamp,
            (is_key, false),
            output,
        )?;
        self.video = Some(video);
        Ok(())
    }

    fn reset(&mut self) {
        self.video = None;
    }
}
