//! Videos that only a few games have. Most are for PCs, and most pixels are numbers of colors in a
//! palette. A packet is what the file has for one picture.

pub(crate) mod argonaut;
pub(crate) mod avs;
pub(crate) mod beam;
pub(crate) mod bethesda;
pub(crate) mod bfi;
pub(crate) mod bmv;
pub(crate) mod delphine;
pub(crate) mod dfa;
pub(crate) mod dxa;
pub(crate) mod gdv;
pub(crate) mod imx;
pub(crate) mod jv;
pub(crate) mod mm;
pub(crate) mod paf;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_blocks;
pub(crate) mod rl2;
pub(crate) mod tiertex;
pub(crate) mod yop;

use super::{Bytes, Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

const OUTSIDE: Error = Error::Invalid("pixels outside of the picture");
const BEFORE: Error = Error::Invalid("a copy from before the start");

/// What is shown.
pub(crate) struct Screen {
    width: usize,
    height: usize,
    /// Numbers of colors in the palette.
    pixels: Vec<u8>,
    palette: Box<Palette>,
    /// The pixels if there is no palette.
    colors: Option<Vec<u32>>,
}

/// What a packet has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Nothing to show, only colors for later.
    Nothing,
    /// A picture that needs the one before.
    Change,
    /// A picture that needs no other.
    Whole,
}

impl Shown {
    fn whole_if(is_whole: bool) -> Shown {
        match is_whole {
            true => Shown::Whole,
            false => Shown::Change,
        }
    }
}

/// One of the formats.
pub(crate) trait Game: Send + Sized {
    /// The size, if it is always the same.
    const SIZE: Option<(usize, usize)> = None;
    /// Both sides are a multiple of this.
    const MULTIPLE: usize = 1;
    /// Whether there are also videos without a palette.
    const CAN_BE_DEEP: bool = false;

    /// Starts with a black screen. `config` is what the header of the file has.
    fn new(screen: &mut Screen, config: &[u8]) -> Result<Self>;

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown>;
}

/// Decodes any of the formats.
pub(crate) struct Player<G> {
    size: Option<(usize, usize)>,
    bits: u16,
    config: Vec<u8>,
    /// After the first packet.
    state: Option<(G, Screen)>,
    is_damaged: bool,
}

impl<G> Player<G> {
    pub fn new() -> Player<G> {
        Player {
            size: None,
            bits: 8,
            config: Vec::new(),
            state: None,
            is_damaged: false,
        }
    }
}

impl<G: Game> Player<G> {
    fn start(&self) -> Result<(G, Screen)> {
        let size = G::SIZE.or(self.size);
        let (width, height) = size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        if width % G::MULTIPLE != 0 || height % G::MULTIPLE != 0 {
            return Err(Error::Invalid("the size"));
        }
        let has_palette = !G::CAN_BE_DEEP || self.bits <= 8;
        let mut screen = Screen {
            width,
            height,
            pixels: vec![0; if has_palette { width * height } else { 0 }],
            palette: Box::new([[0; 3]; 256]),
            colors: (!has_palette).then(|| vec![0; width * height]),
        };
        let game = G::new(&mut screen, &self.config)?;
        Ok((game, screen))
    }
}

impl<G: Game> Format for Player<G> {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = bits;
        self.reset();
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.config = config.to_vec();
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.state.is_none() {
            self.state = Some(self.start()?);
        }
        let (game, screen) = self.state.as_mut().unwrap();
        let result = game.read(screen, data);
        if result == Ok(Shown::Nothing) {
            return Ok(());
        }
        let is_key = result == Ok(Shown::Whole);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let size = (screen.width, screen.height);
        let (kind, pixels) = match &screen.colors {
            Some(colors) => (Pixels::Rgb, colors.clone()),
            None => (
                Pixels::Numbers,
                screen.pixels.iter().map(|&pixel| pixel.into()).collect(),
            ),
        };
        let canvas = Canvas {
            width: size.0,
            height: size.1,
            pixels,
        };
        let flags = (is_key, self.is_damaged);
        canvas.show(size, kind, &screen.palette, timestamp, flags, output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.state = None;
        self.is_damaged = false;
    }
}

/// Writes pixels one after the other.
struct Pen<'a> {
    pixels: &'a mut [u8],
    at: usize,
}

impl<'a> Pen<'a> {
    fn new(pixels: &'a mut [u8]) -> Pen<'a> {
        Pen { pixels, at: 0 }
    }

    fn left(&self) -> usize {
        self.pixels.len().saturating_sub(self.at)
    }

    /// The next pixels, which are then done.
    fn next(&mut self, count: usize) -> Result<&mut [u8]> {
        let end = self.at + count;
        let pixels = self.pixels.get_mut(self.at..end).ok_or(OUTSIDE)?;
        self.at = end;
        Ok(pixels)
    }

    fn put(&mut self, pixels: &[u8]) -> Result<()> {
        self.next(pixels.len())?.copy_from_slice(pixels);
        Ok(())
    }

    fn fill(&mut self, count: usize, pixel: u8) -> Result<()> {
        self.next(count)?.fill(pixel);
        Ok(())
    }

    /// Repeats what is `distance` before. The two may overlap.
    fn repeat(&mut self, distance: usize, count: usize) -> Result<()> {
        let start = self.at.checked_sub(distance).ok_or(BEFORE)?;
        self.next(count)?;
        for step in 0..count {
            self.pixels[start + distance + step] = self.pixels[start + step];
        }
        Ok(())
    }
}

/// Colors with 6 bits for each of red, green and blue. FFmpeg leaves the two bits below at 0.
fn dark(color: [u8; 3]) -> [u8; 3] {
    color.map(|value| value << 2)
}

/// The same colors, with the two bits below.
fn vga(color: [u8; 3]) -> [u8; 3] {
    color.map(|value| value << 2 | value >> 4 & 3)
}

/// Sets colors from `first` on. All of `data` are red, green and blue.
fn set_colors(
    palette: &mut Palette,
    first: usize,
    data: &[u8],
    convert: fn([u8; 3]) -> [u8; 3],
) -> Result<()> {
    let colors = data.as_chunks().0;
    let places = palette.get_mut(first..first + colors.len());
    let places = places.ok_or(Error::Invalid("too many colors"))?;
    for (place, &color) in places.iter_mut().zip(colors) {
        *place = convert(color);
    }
    Ok(())
}
