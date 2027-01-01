//! Programs that record the screen and keep every pixel as it was. Most of them pack rectangles
//! with zlib, and nearly all start at the bottom left.

mod cursor;
mod fm;
mod go2meeting;
mod lead;
mod mandsoft;
mod matchware;
mod mirillis;
mod pressor;
#[cfg(test)]
mod random;
mod remotely;
mod rsupport;
mod screenpresso;
mod tdsc;
mod vmware;
mod wincam;

use std::ops::Range;

use super::*;

pub(crate) use fm::Fm;
pub(crate) use go2meeting::Go2Meeting;
pub(crate) use lead::Lead;
pub(crate) use mandsoft::{Gold, Mandsoft};
pub(crate) use matchware::MatchWare;
pub(crate) use mirillis::Mirillis;
pub(crate) use pressor::Pressor;
pub(crate) use remotely::RemotelyAnywhere;
pub(crate) use rsupport::Rsupport;
pub(crate) use screenpresso::Screenpresso;
pub(crate) use tdsc::Tdsc;
pub(crate) use vmware::VMware;
pub(crate) use wincam::WinCam;

/// What the bytes of each pixel mean, and how many there are.
type Layout = (Pixels, usize);

/// The usual meanings of the bits per pixel.
fn usual_layout(bits: u16) -> Result<Layout> {
    match bits {
        8 => Ok((Pixels::Numbers, 1)),
        16 => Ok((Pixels::Bits15, 2)),
        24 => Ok((Pixels::Rgb, 3)),
        32 => Ok((Pixels::Rgb, 4)),
        _ => Err(Error::Unsupported("this number of bits per pixel")),
    }
}

/// The same for formats where four bytes have a value for how opaque the pixel is.
fn layout_with_alpha(bits: u16) -> Result<Layout> {
    match bits {
        32 => Ok((Pixels::Argb, 4)),
        _ => usual_layout(bits),
    }
}

/// The bytes of a picture, from the top.
#[derive(Debug, Clone)]
pub(crate) struct Screen {
    width: usize,
    height: usize,
    layout: Layout,
    bytes: Vec<u8>,
}

impl Screen {
    fn new((width, height): (usize, usize), layout: Layout) -> Screen {
        Screen {
            width,
            height,
            layout,
            bytes: vec![0; width * height * layout.1],
        }
    }

    /// The number of bytes of each row.
    fn stride(&self) -> usize {
        self.width * self.layout.1
    }

    /// The places of the bytes of each row of a rectangle, from the top. `None` if it is not in
    /// the picture.
    fn rows(
        &self,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
    ) -> Result<impl DoubleEndedIterator<Item = Range<usize>> + use<>> {
        if x + width > self.width || y + height > self.height {
            return Err(Error::Invalid("the place of a rectangle"));
        }
        let (stride, pixel) = (self.stride(), self.layout.1);
        Ok((y..y + height).map(move |y| {
            let start = y * stride + x * pixel;
            start..start + width * pixel
        }))
    }

    /// Sets the rows of a rectangle to some bytes. `y` counts from the bottom, as the rows do.
    fn draw(
        &mut self,
        (x, y): (usize, usize),
        size: (usize, usize),
        bytes: &mut Bytes,
    ) -> Result<()> {
        let top = self.height.checked_sub(y + size.1);
        let top = top.ok_or(Error::Invalid("the place of a rectangle"))?;
        for row in self.rows((x, top), size)?.rev() {
            self.bytes[row.clone()].copy_from_slice(bytes.take(row.len())?);
        }
        Ok(())
    }

    /// Splits `count` pixels that start at a number into the places of their bytes in each row.
    /// The numbers go from the bottom left to the top right.
    fn parts(
        &self,
        start: usize,
        count: usize,
    ) -> Result<impl Iterator<Item = Range<usize>> + use<>> {
        let (width, height, pixel) = (self.width, self.height, self.layout.1);
        if start + count > width * height {
            return Err(Error::Invalid("there are too many pixels"));
        }
        let mut at = start;
        Ok(std::iter::from_fn(move || {
            let count = (width - at % width).min(start + count - at);
            let place = (height - 1).checked_sub(at / width)? * width + at % width;
            at += count;
            (count > 0).then_some(place * pixel..(place + count) * pixel)
        }))
    }

    /// Sets pixels that start at a number to the same color.
    fn fill(&mut self, start: usize, count: usize, color: &[u8]) -> Result<()> {
        for part in self.parts(start, count)? {
            let pixels = self.bytes[part].chunks_exact_mut(color.len());
            pixels.for_each(|pixel| pixel.copy_from_slice(color));
        }
        Ok(())
    }

    fn show(
        &self,
        palette: &Palette,
        timestamp: Option<i64>,
        flags: (bool, bool),
        output: &mut Output,
    ) -> Result<()> {
        let mut canvas = Canvas::new(self.width, self.height);
        let pixels = self.bytes.chunks_exact(self.layout.1);
        for (to, bytes) in canvas.pixels.iter_mut().zip(pixels) {
            *to = match *bytes {
                [number] => number.into(),
                [low, high] => u16::from_le_bytes([low, high]).into(),
                [a, b, c] => u32::from_le_bytes([a, b, c, 0]),
                _ => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            };
        }
        let size = (self.width, self.height);
        canvas.show(size, self.layout.0, palette, timestamp, flags, output)
    }
}

/// What is different in each format.
pub(crate) trait Record: Default + Send {
    fn set_fourcc(&mut self, _: [u8; 4]) {}

    fn configure(&mut self, _: &[u8]) {}

    /// Whether the packet has a picture at all.
    fn has_picture(&self, _: &[u8]) -> bool {
        true
    }

    /// What the pixels are. `bits` is what the container says.
    fn layout(&self, bits: u16, data: &[u8]) -> Result<Layout>;

    /// Forgets what packets have changed.
    fn reset(&mut self) {}

    /// Changes the picture. Returns whether nothing of the last one is left.
    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole>;

    /// Draws what is only there in this picture.
    fn finish(&self, _: &mut Screen) {}
}

#[derive(Default)]
pub(crate) struct Decoder<F> {
    format: F,
    size: Option<(usize, usize)>,
    bits: Option<u16>,
    palette: Option<Box<Palette>>,
    screen: Option<Screen>,
    is_damaged: bool,
}

impl<F: Record> Format for Decoder<F> {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = Some(bits);
        self.reset();
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.format.set_fourcc(fourcc);
    }

    /// Takes the palette, or what the format wants to know.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.palette = read_palette(config);
        self.format.configure(config);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() || !self.format.has_picture(data) {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let layout = self.format.layout(self.bits.unwrap_or(24), data)?;
        let palette = match &self.palette {
            Some(palette) => &**palette,
            None if layout.0 == Pixels::Numbers => return Err(Error::Missing("the palette")),
            None => &[[0; 3]; 256],
        };
        if self.screen.as_ref().is_none_or(|old| old.layout != layout) {
            self.screen = Some(Screen::new(size, layout));
        }
        let screen = self.screen.as_mut().unwrap();
        let result = self.format.change(data, screen);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let mut shown = screen.clone();
        self.format.finish(&mut shown);
        shown.show(palette, timestamp, (is_key, self.is_damaged), output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.format.reset();
        self.screen = None;
        self.is_damaged = false;
    }
}
