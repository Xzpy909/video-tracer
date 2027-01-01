//! QuickDraw, where every frame is a PICT file of version 2 with one image in it.

use super::planar::unpack;
use super::{Bytes, Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// What can be in a file.
mod code {
    pub const CLIP: u16 = 1;
    pub const PACKED: u16 = 0x98;
    pub const PACKED_REGION: u16 = 0x99;
    pub const DIRECT: u16 = 0x9a;
    pub const DIRECT_REGION: u16 = 0x9b;
    pub const COMMENT: u16 = 0xa1;
}

#[derive(Default)]
pub(crate) struct Decoder;

/// Whether this is the header of a file, after its size.
fn is_header(data: &[u8]) -> bool {
    data.get(10..14) == Some(&[0, 0x11, 2, 0xff])
}

/// An image in the file.
struct Image {
    width: usize,
    height: usize,
    kind: Pixels,
    /// Bits for each part of a color, or for all of it in values with two bytes.
    bits: u16,
    /// How many parts are stored one after the other in each row.
    parts: usize,
    palette: Palette,
    /// Whether the sizes of rows have two bytes.
    has_long_sizes: bool,
}

/// The number of colors in a pixel, and the bits of each.
fn read_format(data: &mut Bytes) -> Result<(u16, u16)> {
    Ok((data.word()?, data.word()?))
}

/// Width and height of a rectangle.
fn read_rectangle(data: &mut Bytes) -> Result<(usize, usize)> {
    let [top, left, bottom, right] = [data.word()?, data.word()?, data.word()?, data.word()?];
    let size = |first: u16, end: u16| usize::from(end.wrapping_sub(first));
    Ok((size(left, right), size(top, bottom)))
}

impl Image {
    /// Reads everything before the rows.
    fn read(data: &mut Bytes, which: u16) -> Result<Image> {
        let is_direct = matches!(which, code::DIRECT | code::DIRECT_REGION);
        if is_direct {
            // An address, which is always the same.
            data.take(4)?;
        }
        let row_size = data.word()?;
        let (width, height) = read_rectangle(data)?;
        // The version.
        data.take(2)?;
        let packing = data.word()?;
        // The size of the packed data, two resolutions, and the type and size of a pixel.
        data.take(4 + 8 + 4)?;
        let format = read_format(data)?;
        // The distance of planes, a place for the palette, and a reserved one.
        data.take(12)?;
        let (kind, parts) = match (is_direct, format) {
            (false, (1, 2 | 4 | 8)) => (Pixels::Numbers, 1),
            (true, (3, 5)) => (Pixels::Bits15, 1),
            (true, (3, 8)) => (Pixels::Rgb, 3),
            (true, (4, 8)) => (Pixels::Argb, 4),
            _ => return Err(Error::Unsupported("this kind of QuickDraw image")),
        };
        if row_size & 0x3fff < 8 || is_direct && !matches!(packing, 0 | 3 | 4) {
            return Err(Error::Unsupported("QuickDraw images that are not packed"));
        }
        let mut palette = [[0; 3]; 256];
        if !is_direct {
            // A number for the palette, and flags.
            data.take(6)?;
            let flags = row_size;
            for index in 0..=usize::from(data.word()?) {
                let [_, number, red, _, green, _, blue, _] = data.array()?;
                let number = if flags & 0x8000 != 0 && index < 256 {
                    index
                } else {
                    number.into()
                };
                palette[number] = [red, green, blue];
            }
        }
        // Two rectangles, and how to draw.
        data.take(8 + 8 + 2)?;
        if matches!(which, code::PACKED_REGION | code::DIRECT_REGION) {
            let size = usize::from(data.word()?);
            data.take(size.saturating_sub(2))?;
        }
        Ok(Image {
            width,
            height,
            kind,
            bits: format.1,
            parts,
            palette,
            has_long_sizes: row_size & 0x3fff > 250,
        })
    }

    fn draw(&self, data: &mut Bytes, canvas: &mut Canvas) -> Result<()> {
        for y in 0..self.height {
            let size = match self.has_long_sizes {
                true => data.word()?.into(),
                false => data.byte()?.into(),
            };
            let data = data.take(size)?;
            let row = canvas.row(y);
            let mut x = 0;
            if self.kind == Pixels::Bits15 {
                unpack(data, |value, count| {
                    let pixels = row.iter_mut().skip(x).take(count);
                    pixels.for_each(|pixel| *pixel = u16::from_be_bytes(value).into());
                    x += count;
                })?;
            } else if self.bits < 8 {
                let bits = usize::from(self.bits);
                unpack(data, |[value], count| {
                    for _ in 0..count {
                        for shift in (0..8 / bits).rev().map(|number| number * bits) {
                            if let Some(pixel) = row.get_mut(x) {
                                *pixel = u32::from(value) >> shift & ((1 << bits) - 1);
                            }
                            x += 1;
                        }
                    }
                })?;
            } else {
                // The parts of a color, one after the other, and blue is the last.
                unpack(data, |[value], count| {
                    for _ in 0..count {
                        if x < self.parts * self.width {
                            let shift = 8 * (self.parts - 1 - x / self.width);
                            let pixel = &mut row[x % self.width];
                            *pixel = *pixel & !(255 << shift) | u32::from(value) << shift;
                        }
                        x += 1;
                    }
                })?;
            }
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        // Files have 512 bytes with anything in them first.
        let data = match data.get(512..) {
            Some(rest) if !is_header(data) && is_header(rest) => rest,
            _ => data,
        };
        if !is_header(data) {
            return Err(Error::Unsupported("QuickDraw pictures of another version"));
        }
        // The size, the version, and a header with the resolution.
        let mut data = Bytes(data);
        data.take(2 + 8 + 4 + 26)?;
        loop {
            match data.word()? {
                code::CLIP => {
                    data.take(10)?;
                }
                code::COMMENT => {
                    data.take(2)?;
                    let size = usize::from(data.word()?);
                    data.take(size.next_multiple_of(2))?;
                }
                which @ code::PACKED..=code::DIRECT_REGION => {
                    let image = Image::read(&mut data, which)?;
                    let size = (image.width, image.height);
                    check_size(size.0, size.1)?;
                    let mut canvas = Canvas::new(size.0, size.1);
                    let result = image.draw(&mut data, &mut canvas);
                    let flags = (result.is_ok(), result.is_err());
                    canvas.show(size, image.kind, &image.palette, timestamp, flags, output)?;
                    return result;
                }
                0xff => return Err(Error::Missing("an image in this picture")),
                // Something else that does not matter.
                _ => {}
            }
        }
    }

    fn reset(&mut self) {}
}
