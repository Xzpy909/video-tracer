//! The simple ways to store an object. Their pixels are drawn on what is there.

use super::super::super::Bytes;
use super::Object;
use crate::error::{Error, Result};

impl Object {
    /// Whether this needs earlier pictures of its own.
    pub fn has_blocks(&self) -> bool {
        matches!(self.kind, 37 | 47 | 48)
    }
}

/// The pixels that objects are drawn on.
pub(super) struct Screen<'a> {
    pub pixels: &'a mut [u8],
    pub width: usize,
}

impl Screen<'_> {
    /// Finds a pixel, unless it is above or below the picture. As in the games, those to the left
    /// of it are at the end of the row above.
    fn pixel(&mut self, x: i32, y: i32) -> Option<&mut u8> {
        let at = usize::try_from(y * self.width as i32 + x).ok()?;
        self.pixels.get_mut(at)
    }
}

/// Runs of the same pixel, and pixels as they are. Some kinds have two pixels in a byte.
pub(super) fn read_runs(bytes: &mut Bytes, object: &Object, screen: &mut Screen) -> Result<()> {
    let is_opaque = matches!(object.kind, 3 | 32);
    let has_pairs = object.kind > 30;
    for y in 0..object.size.1 {
        let size = bytes.small_word()?.into();
        let mut row = Bytes(bytes.take(size)?);
        let (mut x, y) = (object.place.0, object.place.1 + y as i32);
        while !row.0.is_empty() {
            let code = row.byte()?;
            let count = usize::from(code >> 1) + 1;
            let (value, values) = match code & 1 {
                1 => (row.byte()?, [].as_slice()),
                _ => (0, row.take(count)?),
            };
            let mut draw = |number: u8, color: u8| {
                if let Some(pixel) = screen.pixel(x, y).filter(|_| number != 0 || is_opaque) {
                    *pixel = color;
                }
                x += 1;
            };
            for index in 0..count {
                let value = *values.get(index).unwrap_or(&value);
                if has_pairs {
                    for number in [value & 15, value >> 4] {
                        draw(number, object.first.wrapping_add(number));
                    }
                } else {
                    draw(value, value);
                }
            }
        }
    }
    Ok(())
}

/// Single pixels, each with its distance from the last one.
pub(super) fn read_points(bytes: &mut Bytes, object: &Object, screen: &mut Screen) -> Result<()> {
    let (mut x, mut y) = (object.place.0 as i16, object.place.1 as i16);
    while bytes.0.len() > 3 {
        x = x.wrapping_add(bytes.small_word()? as i16);
        y = y.wrapping_add(bytes.byte()?.into());
        let color = bytes.byte()?;
        let is_inside = (0..screen.width as i32).contains(&x.into());
        if let Some(pixel) = screen.pixel(x.into(), y.into()).filter(|_| is_inside) {
            *pixel = color;
        }
    }
    Ok(())
}

/// Rows where some pixels are left out and the others follow as they are.
pub(super) fn read_pieces(bytes: &mut Bytes, object: &Object, screen: &mut Screen) -> Result<()> {
    for y in 0..object.size.1 {
        // Rows that are missing stay as they were.
        let Ok(size) = bytes.small_word() else {
            break;
        };
        let mut row = Bytes(bytes.take(size.into())?);
        let (mut x, y) = (object.place.0, object.place.1 + y as i32);
        while !row.0.is_empty() {
            x += i32::from(row.small_word()?);
            if row.0.is_empty() {
                break;
            }
            let count = usize::from(row.small_word()?) + 1;
            for &color in row.take(count)? {
                if let Some(pixel) = screen.pixel(x, y) {
                    *pixel = color;
                }
                x += 1;
            }
        }
    }
    Ok(())
}

/// The same number added to all colors.
pub(super) fn add(number: u8) -> [u8; 256] {
    std::array::from_fn(|color| (color as u8).wrapping_add(number))
}

/// Gives some of the pixels other colors.
pub(super) fn change_colors(
    bytes: &mut Bytes,
    object: &Object,
    colors: &[u8; 256],
    screen: &mut Screen,
) -> Result<()> {
    for y in 0..object.size.1 {
        // Some objects only have the colors.
        let Ok(size) = bytes.small_word() else {
            break;
        };
        let row = bytes.take(size.into())?;
        let (mut x, y) = (object.place.0, object.place.1 + y as i32);
        for (index, &count) in row.iter().enumerate() {
            if index % 2 == 1 {
                for x in x..x + i32::from(count) {
                    if let Some(pixel) = screen.pixel(x, y) {
                        *pixel = colors[usize::from(*pixel)];
                    }
                }
            }
            x += i32::from(count);
        }
    }
    Ok(())
}

/// Blocks of 4x4 pixels from the file.
pub(super) struct Tiles(Box<[[u8; 16]; 256]>);

impl Default for Tiles {
    fn default() -> Tiles {
        Tiles(Box::new([[0; 16]; 256]))
    }
}

/// A block that is known without a file: one that goes from a color to another. There are four
/// directions, and `first` is the lowest color.
fn simple_tile(number: u8, is_wide: bool) -> [u8; 16] {
    let average = |a: u8, b: u8| (a + b) / 2;
    if is_wide {
        // There are 8 colors, and 4 directions.
        let (a, b) = (number >> 3 & 7, number & 7);
        let middle = average(a, b);
        let (near, far) = (average(a, middle), average(middle, b));
        return match number >> 6 {
            0 => [
                middle, middle, near, a, middle, middle, near, a, far, far, middle, a, b, b, far,
                middle,
            ],
            1 => [
                a, a, a, a, middle, middle, middle, middle, far, far, far, far, b, b, b, b,
            ],
            2 => [
                a, a, near, middle, a, a, near, middle, near, near, middle, far, middle, middle,
                far, b,
            ],
            _ => [
                a, middle, far, b, a, middle, far, b, a, middle, far, b, a, middle, far, b,
            ],
        };
    }
    // There are 16 colors, and 2 directions. The first has only odd ones.
    let is_second = number >= 128;
    let (a, b) = ((number >> 4 & 7) * 2 + u8::from(!is_second), number & 15);
    let middle = average(a, b);
    let (near, far) = (average(a, middle), average(middle, b));
    let is_close = middle == a || middle == b;
    match (is_second, is_close) {
        (false, true) => [b, a, b, a, a, b, a, a, b, a, b, a, b, b, a, b],
        (false, false) => [
            middle, middle, near, a, middle, middle, near, a, far, far, middle, near, b, b, far,
            middle,
        ],
        (true, true) => [a, a, b, a, a, a, a, b, b, a, b, b, a, b, a, b],
        (true, false) => [
            a, a, near, middle, a, a, near, middle, near, near, middle, far, middle, middle, far, b,
        ],
    }
}

impl Tiles {
    /// Draws blocks, from top to bottom and then from left to right.
    pub fn read(&mut self, bytes: &mut Bytes, object: &Object, screen: &mut Screen) -> Result<()> {
        let is_wide = object.kind > 32;
        let is_opaque = matches!(object.kind, 5 | 34);
        let count = usize::from(object.parameter);
        if count > self.0.len() {
            return Err(Error::Invalid("the number of tiles"));
        }
        let new = bytes.take(8 * count)?.as_chunks::<8>().0;
        for (tile, new) in self.0.iter_mut().zip(new) {
            let pixels = new.iter().flat_map(|pair| [pair >> 4, pair & 15]);
            for (pixel, color) in tile.iter_mut().zip(pixels) {
                *pixel = color.wrapping_add(object.first);
            }
        }
        let (left, top) = object.place;
        for x in (0..object.size.0 as i32).step_by(4) {
            let mut bits = 0;
            for (index, y) in (0..object.size.1 as i32).step_by(4).enumerate() {
                if count > 0 && index % 8 == 0 {
                    bits = bytes.byte()?;
                }
                let is_new = bits & 0x80 != 0;
                bits <<= 1;
                let number = bytes.byte()?;
                if !is_new && number == 0x80 && !is_opaque {
                    continue;
                }
                let tile = match is_new {
                    true => self.0[usize::from(number)],
                    false => simple_tile(number, is_wide).map(|c| c.wrapping_add(object.first)),
                };
                for (index, color) in tile.into_iter().enumerate() {
                    let index = index as i32;
                    let (x, y) = (left + x + index % 4, top + y + index / 4);
                    if let Some(pixel) = screen.pixel(x, y) {
                        *pixel = color;
                    }
                }
            }
        }
        Ok(())
    }
}
