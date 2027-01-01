//! CDXL of Commodore, for the Amiga and CDTV. Every packet has a header, a palette and all of the
//! picture, without any compression.

use super::*;

pub(crate) struct Cdxl;

impl Game for Cdxl {
    const HAS_SIZE: bool = true;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Cdxl> {
        Ok(Cdxl)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let kind = bytes.byte()?;
        let info = bytes.byte()?;
        // The size of this packet and of the one before, and the number of the picture.
        bytes.take(12)?;
        let (width, height) = (usize::from(bytes.word()?), usize::from(bytes.word()?));
        let planes = usize::from(bytes.word()? as u8);
        let palette_size = bytes.word()?.into();
        // The sound, which is behind the picture.
        bytes.take(10)?;
        let is_held = match info & 7 {
            0 => false,
            1 => true,
            _ => return Err(Error::Unsupported("these colors of CDXL")),
        };
        let mut palette = [[0; 3]; 256];
        let colors = bytes.take(palette_size)?;
        match kind {
            0 if palette_size <= 768 => set_colors(&mut palette, 0, colors, |color| color)?,
            1 if palette_size <= 512 => {
                for (place, &[red, rest]) in palette.iter_mut().zip(colors.as_chunks().0) {
                    *place = [red & 15, rest >> 4, rest & 15].map(|value| value * 17);
                }
            }
            0 | 1 => return Err(Error::Invalid("the size of the palette")),
            _ => return Err(Error::Invalid("the kind of packet")),
        }
        let row = width.div_ceil(16) * 2;
        // Where a plane of a row starts.
        let (next_plane, next_row) = match info & 0xe0 {
            0 => (row * height, row),
            0x80 => (row, row * planes),
            0x20 if !is_held && planes == 24 && palette_size == 0 => {
                screen.set_size((width, height), false)?;
                let pixels = bytes.take(3 * width * height)?.as_chunks().0;
                for (pixel, &color) in screen.colors.iter_mut().flatten().zip(pixels) {
                    *pixel = join(color);
                }
                return Ok(Shown::Whole);
            }
            _ => return Err(Error::Unsupported("this order of the pixels")),
        };
        let is_known = match is_held {
            false => (1..=8).contains(&planes) && palette_size > 0,
            true => [6, 8].contains(&planes) && palette_size == 1 << (planes - 1),
        };
        if !is_known {
            return Err(Error::Unsupported("these colors of CDXL"));
        }
        let data = bytes.take(row * height * planes)?;
        screen.set_size((width, height), !is_held)?;
        *screen.palette = palette;
        let mut pixels = vec![0; width];
        for y in 0..height {
            from_planes(&mut pixels, planes, |plane| {
                &data[plane * next_plane + y * next_row..][..row]
            });
            if let Some(colors) = &mut screen.colors {
                match planes {
                    6 => modify(&mut pixels, 4, &palette, |_, value| value * 17),
                    _ => modify(&mut pixels, 6, &palette, |old, value| value << 2 | old & 3),
                }
                colors[y * width..][..width].copy_from_slice(&pixels);
            } else {
                let places = &mut screen.pixels[y * width..][..width];
                for (place, &pixel) in places.iter_mut().zip(&pixels) {
                    *place = pixel as u8;
                }
            }
        }
        Ok(Shown::Whole)
    }
}
