//! Videos of home computers and of programs for animations, and two others that are as simple.
//! Most pixels are numbers of colors in a palette.

pub(crate) mod cdxl;
pub(crate) mod cga;
pub(crate) mod deltas;
pub(crate) mod iff;
pub(crate) mod karaoke;
pub(crate) mod kega;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_iff;

pub(crate) mod sgi;
pub(crate) mod toons;

use super::titles::{BEFORE, Game, OUTSIDE, Pen, Screen, Shown, set_colors};
use super::{Bytes, Palette};
use crate::error::{Error, Result};

/// A color with five bits each for red, green and blue.
fn from_15_bits(color: u16) -> u32 {
    let part = |shift: u16| {
        let value = u32::from(color >> shift & 31);
        value << 3 | value >> 2
    };
    part(10) << 16 | part(5) << 8 | part(0)
}

/// A color as one number.
fn join([red, green, blue]: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, red, green, blue])
}

/// Puts pixels together from bit planes. `row` gives a plane of one row of the picture.
fn from_planes<'a>(pixels: &mut [u32], planes: usize, row: impl Fn(usize) -> &'a [u8]) {
    pixels.fill(0);
    for plane in 0..planes {
        for (group, &bits) in pixels.chunks_mut(8).zip(row(plane)) {
            for (x, pixel) in group.iter_mut().enumerate() {
                *pixel |= u32::from(bits >> (7 - x) & 1) << plane;
            }
        }
    }
}

/// Turns one row of "hold and modify" into colors, as the Amiga does. The lower `bits` are a color
/// of the palette, or a new value of blue, red or green, and the other two are as in the pixel
/// before.
fn modify(pixels: &mut [u32], bits: u32, palette: &Palette, change: impl Fn(u8, u8) -> u8) {
    let mut color = palette[0];
    for pixel in pixels {
        let value = (*pixel & ((1 << bits) - 1)) as u8;
        match *pixel >> bits & 3 {
            0 => color = palette[usize::from(value)],
            kind => {
                let part = &mut color[[2, 0, 1][kind as usize - 1]];
                *part = change(*part, value);
            }
        }
        *pixel = join(color);
    }
}
