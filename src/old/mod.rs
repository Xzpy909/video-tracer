//! What the simple formats of the 1990s and of programs that record the screen or games have in
//! common. Most of them do not split colors into luma and chroma, and only store what is
//! different from the last picture.

pub(crate) mod animation;
pub(crate) mod apple_video;
pub(crate) mod camstudio;
pub(crate) mod cin;
pub(crate) mod dxtory;
pub(crate) mod ea;
pub(crate) mod flash_screen;
pub(crate) mod flic;
pub(crate) mod fraps;
pub(crate) mod games;
pub(crate) mod graphics;
pub(crate) mod home;
mod lzo;
pub(crate) mod microsoft_rle;
pub(crate) mod microsoft_video;
pub(crate) mod mss;
pub(crate) mod planar;
pub(crate) mod quickdraw;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_games;
#[cfg(test)]
pub(crate) mod random_screen;
pub(crate) mod rare;
pub(crate) mod roq;
pub(crate) mod screen;
pub(crate) mod sga;
pub(crate) mod smacker;
pub(crate) mod titles;
pub(crate) mod tscc;
pub(crate) mod tscc2;
pub(crate) mod zmbv;

pub(crate) use lzo::unpack as unpack_lzo;
#[cfg(test)]
pub(crate) use random::{SmallBits, bytes, unpack};
#[cfg(test)]
pub(crate) use random_screen::{contents, lzo, zlib};

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// Takes numbers from the front of some data.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (first, rest) = self.0.split_at_checked(count).ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(first)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    /// The most significant byte comes first, as in all QuickTime formats.
    fn word(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    /// The same with the least significant byte first, as in games for PCs.
    fn small_word(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
}

/// What the pixels of a [`Canvas`] are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pixels {
    /// Numbers of colors in the palette.
    Numbers,
    /// Five bits each for red, green and blue. The bit above these has no meaning.
    Bits15,
    /// Five bits for red, six for green and five for blue.
    Bits16,
    /// A byte each for red, green and blue.
    Rgb,
    /// The same, and above these a byte that tells how opaque the pixel is.
    Argb,
}

/// The color of each number: red, green and blue.
pub(crate) type Palette = [[u8; 3]; 256];

/// A picture with whole blocks, so it can be larger than what is shown.
#[derive(Debug, Clone)]
pub(crate) struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Canvas {
        Canvas {
            width,
            height,
            pixels: vec![0; width * height],
        }
    }

    fn row(&mut self, y: usize) -> &mut [u32] {
        &mut self.pixels[y * self.width..][..self.width]
    }

    /// Fills a block of 4x4 pixels. `color` gets the number of each one in it.
    #[inline(always)]
    fn block(&mut self, x: usize, y: usize, color: impl Fn(usize) -> u32) {
        for row in 0..4 {
            let pixels = &mut self.row(y + row)[x..x + 4];
            for (column, pixel) in pixels.iter_mut().enumerate() {
                *pixel = color(4 * row + column);
            }
        }
    }

    /// The part that is shown, as planes.
    fn picture(
        &self,
        (width, height): (usize, usize),
        kind: Pixels,
        palette: &Palette,
    ) -> Result<Picture<u8>> {
        let planes = if kind == Pixels::Argb { 4 } else { 3 };
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, planes, 0)?;
        // Green, blue and red.
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let shift = [8, 0, 16, 24][index];
            let five_bits = |pixel: u32| {
                let value = pixel >> [5, 0, 10, 0][index] & 31;
                (value << 3 | value >> 2) as u8
            };
            let six_bits = |pixel: u32| match index {
                0 => (pixel >> 3 & 0xfc | pixel >> 9 & 3) as u8,
                1 => five_bits(pixel),
                _ => five_bits(pixel >> 1),
            };
            let number = |pixel: u32| palette[pixel as usize & 255][[1, 2, 0, 0][index]];
            let rows = plane.samples.chunks_exact_mut(width);
            for (samples, pixels) in rows.zip(self.pixels.chunks_exact(self.width)) {
                let pairs = samples.iter_mut().zip(pixels);
                match kind {
                    Pixels::Numbers => pairs.for_each(|(sample, &pixel)| *sample = number(pixel)),
                    Pixels::Bits15 => pairs.for_each(|(sample, &pixel)| *sample = five_bits(pixel)),
                    Pixels::Bits16 => pairs.for_each(|(sample, &pixel)| *sample = six_bits(pixel)),
                    _ => pairs.for_each(|(sample, &pixel)| *sample = (pixel >> shift) as u8),
                }
            }
        }
        Ok(picture)
    }

    /// Gives out the picture.
    fn show(
        &self,
        size: (usize, usize),
        kind: Pixels,
        palette: &Palette,
        timestamp: Option<i64>,
        (is_key, is_damaged): (bool, bool),
        output: &mut Output,
    ) -> Result<()> {
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        if kind == Pixels::Argb {
            info.alpha_depth = 8;
        }
        info.color = Color {
            matrix: 0,
            full_range: Some(true),
            ..Color::default()
        };
        info.is_key = is_key;
        info.is_damaged = is_damaged;
        let samples = Samples::Bytes(Arc::new(self.picture(size, kind, palette)?));
        output.show(Frame { samples, info });
        Ok(())
    }
}

/// The palettes of a Macintosh, which QuickTime uses if the file has none. `bits` is from 1 to 8.
pub(crate) fn macintosh_palette(bits: u16, is_gray: bool) -> Palette {
    let mut palette = [[0; 3]; 256];
    match (bits, is_gray) {
        (1, _) => palette[0] = [255; 3],
        (_, true) => {
            let step = 256 / ((1 << bits) - 1);
            for (number, color) in (0..1 << bits).zip(&mut palette) {
                *color = [255u16.saturating_sub(number * step) as u8; 3];
            }
        }
        (2, _) => palette[..3].copy_from_slice(&[[255; 3], [172; 3], [85; 3]]),
        (4, _) => palette[..15].copy_from_slice(&[
            [255; 3],
            [252, 243, 5],
            [255, 100, 2],
            [221, 8, 6],
            [242, 8, 132],
            [70, 0, 165],
            [0, 0, 212],
            [2, 171, 234],
            [31, 183, 20],
            [0, 100, 17],
            [86, 44, 5],
            [144, 113, 58],
            [192; 3],
            [128; 3],
            [64; 3],
        ]),
        _ => {
            // Six values of each color, and then more of red, green, blue and gray.
            for (number, color) in palette[..215].iter_mut().enumerate() {
                *color = [number / 36, number / 6 % 6, number % 6].map(|n| 255 - 51 * n as u8);
            }
            let steps = [0xee, 0xdd, 0xbb, 0xaa, 0x88, 0x77, 0x55, 0x44, 0x22, 0x11];
            for (number, color) in palette[215..255].iter_mut().enumerate() {
                let value = steps[number % 10];
                match number / 10 {
                    3 => *color = [value; 3],
                    which => color[which] = value,
                }
            }
        }
    }
    palette
}

/// Whether a packet draws all of the picture.
pub(crate) type IsWhole = bool;

/// What is different in each format.
pub(crate) trait Draw: Default + Send {
    /// The number of pixels that a row or a column of the canvas is a multiple of.
    const BLOCK: usize;
    /// Whether the format is from QuickTime, which has palettes of its own.
    const IS_QUICKTIME: bool;
    /// The bits per pixel if the container does not say so.
    const USUAL_BITS: u16;

    fn pixels(bits: u16) -> Option<Pixels>;

    /// Whether the packet has a picture at all.
    fn has_picture(&self, _: &[u8]) -> bool {
        true
    }

    /// Changes the picture. `size` is what is shown of it.
    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        size: (usize, usize),
        bits: u16,
    ) -> Result<IsWhole>;
}

#[derive(Default)]
pub(crate) struct Decoder<F> {
    format: F,
    size: Option<(usize, usize)>,
    bits: Option<u16>,
    palette: Option<Box<Palette>>,
    canvas: Option<Canvas>,
    is_damaged: bool,
}

/// Draws the compressed part of a BMP file. Gives the number of each pixel, and whether there was
/// no mistake.
pub(crate) fn bitmap_runs(data: &[u8], size: (usize, usize), bits: u16) -> (Vec<u8>, bool) {
    let mut canvas = Canvas::new(size.0, size.1);
    let result = microsoft_rle::draw_runs(data, &mut canvas, size, bits);
    let numbers = canvas.pixels.iter().map(|&pixel| pixel as u8);
    (numbers.collect(), result.is_ok())
}

/// Reads a palette as AVI has it.
pub(crate) fn read_palette(config: &[u8]) -> Option<Box<Palette>> {
    let mut palette = Box::new([[0; 3]; 256]);
    for (color, &[blue, green, red, _]) in palette.iter_mut().zip(config.as_chunks().0) {
        *color = [red, green, blue];
    }
    (config.len() >= 4).then_some(palette)
}

impl<F: Draw> Format for Decoder<F> {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = Some(bits);
        self.reset();
    }

    /// Takes the palette.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.palette = read_palette(config);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if !self.format.has_picture(data) {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let bits = self.bits.unwrap_or(F::USUAL_BITS);
        // QuickTime adds 32 for shades of gray.
        let (bits, is_gray) = match bits {
            33..=40 if F::IS_QUICKTIME => (bits - 32, true),
            _ => (bits, false),
        };
        let kind = F::pixels(bits).ok_or(Error::Unsupported("this number of bits per pixel"))?;
        let default;
        let palette = match &self.palette {
            Some(palette) => palette,
            None if kind == Pixels::Numbers && !F::IS_QUICKTIME => {
                return Err(Error::Missing("the palette"));
            }
            None => {
                default = macintosh_palette(bits, is_gray);
                &default
            }
        };
        let canvas = self.canvas.get_or_insert_with(|| {
            Canvas::new(
                size.0.next_multiple_of(F::BLOCK),
                size.1.next_multiple_of(F::BLOCK),
            )
        });
        let result = self.format.draw(data, canvas, size, bits);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let flags = (is_key, self.is_damaged);
        canvas.show(size, kind, palette, timestamp, flags, output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.format = F::default();
        self.canvas = None;
        self.is_damaged = false;
    }
}

/// Numbers of 4x4 blocks from left to right and from top to bottom.
struct Blocks {
    next: usize,
    across: usize,
    count: usize,
}

impl Blocks {
    fn new(canvas: &Canvas) -> Blocks {
        let across = canvas.width / 4;
        Blocks {
            next: 0,
            across,
            count: across * (canvas.height / 4),
        }
    }

    fn is_at_end(&self) -> bool {
        self.next == self.count
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        self.next += count;
        match self.next <= self.count {
            true => Ok(()),
            false => Err(Error::Invalid("there are too many blocks")),
        }
    }

    /// The place of the next block.
    fn next(&mut self) -> Result<(usize, usize)> {
        let place = self.place(self.next);
        self.skip(1)?;
        Ok(place)
    }

    fn place(&self, number: usize) -> (usize, usize) {
        (4 * (number % self.across), 4 * (number / self.across))
    }
}
