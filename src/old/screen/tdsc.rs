//! TDSC. The picture is made of tiles, which are JPEG images or plain pixels, and the mouse is
//! drawn on top.

use super::cursor::{Colors, Cursor};
use super::*;
use crate::inflate::inflate;
use crate::mjpeg;

pub(crate) struct Tdsc {
    size: Option<(usize, usize)>,
    images: mjpeg::Decoder,
    screen: Option<Screen>,
    cursor: Option<Cursor>,
    place: (i32, i32),
    is_damaged: bool,
}

impl Default for Tdsc {
    fn default() -> Tdsc {
        Tdsc {
            size: None,
            images: mjpeg::Decoder::new(),
            screen: None,
            cursor: None,
            place: (0, 0),
            is_damaged: false,
        }
    }
}

fn number(data: &mut Bytes) -> Result<usize> {
    Ok(u32::from_le_bytes(data.array()?) as usize)
}

/// Draws an image. What it calls blue is red.
fn draw_image(image: &Picture<u8>, screen: &mut Screen, rows: impl Iterator<Item = Range<usize>>) {
    let [luma, cb, cr] = &image.planes[..] else {
        return;
    };
    for (y, row) in rows.enumerate() {
        let half = y / 2 * cb.width..(y / 2 + 1) * cb.width;
        let (cb, cr) = (&cb.samples[half.clone()], &cr.samples[half]);
        let pixels = screen.bytes[row].as_chunks_mut::<3>().0.iter_mut();
        for (x, (pixel, &y)) in pixels.zip(&luma.samples[y * luma.width..]).enumerate() {
            let color = [y, cb[x / 2], cr[x / 2]].map(i32::from);
            pixel.copy_from_slice(&mjpeg::color(color));
        }
    }
}

impl Tdsc {
    /// Reads tiles. An image that is damaged does not matter for the others.
    fn read_tiles(&mut self, data: &mut Bytes) -> Result<IsWhole> {
        let count = number(data)?;
        data.take(4)?;
        let is_key = number(data)? == 0x30;
        // What follows is the header of a bitmap.
        if number(data)? != 40 {
            return Err(Error::Invalid("the header of a picture"));
        }
        let size = (
            number(data)?,
            (number(data)? as u32).wrapping_neg() as usize,
        );
        if data.array()? != [1, 0, 24, 0] {
            return Err(Error::Unsupported("this number of bits per pixel"));
        }
        data.take(24)?;
        check_size(size.0, size.1)?;
        let old = self.screen.take();
        let old = old.filter(|old| (old.width, old.height) == size);
        let screen = self
            .screen
            .insert(old.unwrap_or_else(|| Screen::new(size, (Pixels::Rgb, 3))));
        self.size = Some(size);
        let mut result = Ok(is_key);
        for _ in 0..count {
            if data.array()? != *b"TDSB" {
                return Err(Error::Invalid("the start of a tile"));
            }
            let (size, kind) = (number(data)?, data.array()?);
            data.take(4)?;
            let (x, y, right, bottom) =
                (number(data)?, number(data)?, number(data)?, number(data)?);
            let tile = data.take(size)?;
            if right <= x || bottom <= y {
                return Err(Error::Invalid("the place of a tile"));
            }
            let (width, height) = (right - x, bottom - y);
            let rows = screen.rows((x, y), (width, height))?;
            match &kind {
                b"GEPJ" => match self.images.decode_frame(tile, None) {
                    Ok((Frame { samples, .. }, read)) => {
                        result = result.and_then(|is_key| read.map(|()| is_key));
                        let Samples::Bytes(image) = samples else {
                            continue;
                        };
                        let luma = &image.planes[0];
                        if image.chroma != ChromaFormat::Yuv420
                            || luma.width < width
                            || luma.height < height
                        {
                            result = Err(Error::Invalid("the image of a tile"));
                            continue;
                        }
                        draw_image(&image, screen, rows);
                    }
                    Err(error) => result = Err(error),
                },
                b" WAR" => {
                    let mut bytes = Bytes(tile);
                    for row in rows {
                        screen.bytes[row.clone()].copy_from_slice(bytes.take(row.len())?);
                    }
                }
                _ => return Err(Error::Unsupported("this kind of tile")),
            }
        }
        result
    }

    /// Reads where the mouse is, and how it looks if that is new.
    fn read_cursor(&mut self, data: &mut Bytes) -> Result<()> {
        let size = number(data)?;
        let mut data = Bytes(data.take(size)?);
        let kind = number(&mut data)?;
        data.take(4)?;
        if !matches!(kind, 2 | 3) {
            return Ok(());
        }
        self.place = (number(&mut data)? as i32, number(&mut data)? as i32);
        if kind == 3 {
            let [x, y, width, height] = [
                data.small_word()?,
                data.small_word()?,
                data.small_word()?,
                data.small_word()?,
            ]
            .map(usize::from);
            let colors = match data.array()? {
                [4, 0, 1, 1] => Colors::BlackAndWhite,
                [4, 0, 1, 32] => Colors::Full,
                [8, 0, 1, 32] => Colors::AlphaFirst,
                _ => return Err(Error::Unsupported("this kind of mouse")),
            };
            self.cursor = Some(Cursor::read((x, y), (width, height), colors, &mut data)?);
        }
        Ok(())
    }

    fn read(&mut self, data: &[u8]) -> Result<IsWhole> {
        let mut data = Bytes(data);
        let mut tag = data.array()?;
        let mut is_key = Ok(false);
        if tag == *b"TDSF" {
            is_key = self.read_tiles(&mut data);
            if is_key.is_err() || data.0.len() < 8 {
                return is_key;
            }
            tag = data.array()?;
        }
        if tag == *b"DTSM" {
            self.read_cursor(&mut data)?;
        }
        is_key
    }
}

impl Format for Tdsc {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        // Plain pixels are the most that can be there, if the size does not change.
        let data = inflate(data, 4 * size.0 * size.1 + (1 << 20))?;
        let result = self.read(&data);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let Some(screen) = &self.screen else {
            return Err(result.err().unwrap_or(Error::Missing("a key frame")));
        };
        let mut shown = screen.clone();
        if let Some(cursor) = &self.cursor {
            cursor.draw(self.place, &mut shown);
        }
        shown.show(&[[0; 3]; 256], timestamp, (is_key, self.is_damaged), output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.screen = None;
        self.cursor = None;
        self.place = (0, 0);
        self.is_damaged = false;
    }
}
