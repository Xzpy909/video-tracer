//! The simpler ways in which MSS2 stores pixels: runs of the same color.

use super::super::Bytes;
use super::Screen;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::vlc::Vlc;

/// What the next pixels are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pixel {
    Color(u32),
    /// The same as in the row before.
    Above,
    /// The same as in the last picture.
    Same,
}

/// What can come next.
pub(super) enum Step {
    Pixel(Pixel),
    /// The last pixel, this many times more after the current one.
    Repeat(usize),
}

/// A part of a picture. Each row goes up by `stride`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Part {
    pub start: usize,
    pub width: usize,
    pub height: usize,
    /// Whether there is a row before the first one.
    pub has_above: bool,
}

/// Draws the steps that `next` gives. `set` gets the place and the color, or the place of the
/// pixel to copy.
pub(super) fn draw(
    part: Part,
    stride: usize,
    mut next: impl FnMut() -> Result<Step>,
    mut set: impl FnMut(usize, std::result::Result<u32, usize>),
) -> Result<()> {
    let mut last = Pixel::Color(0);
    let mut left = 0;
    for y in 0..part.height {
        let start = part.start + y * stride;
        let mut at = start;
        while at < start + part.width {
            if left > 0 {
                left -= 1;
            } else {
                match next()? {
                    Step::Pixel(pixel) => last = pixel,
                    Step::Repeat(count) => {
                        left = count;
                        if last == Pixel::Same {
                            // At the end of a row, this has one pixel less.
                            let skipped = left.min(start + part.width - at);
                            left -= skipped;
                            at += skipped;
                        }
                    }
                }
            }
            match last {
                Pixel::Color(color) => set(at, Ok(color)),
                Pixel::Above if y > 0 || part.has_above => set(at, Err(at - stride)),
                _ => {}
            }
            at += 1;
        }
    }
    Ok(())
}

/// Reads a picture with 15 bits for each pixel, or a part of it. There are no codes.
pub(super) fn read_15_bits(
    data: &[u8],
    pixels: &mut [u32],
    (width, height): (usize, usize),
    is_key: bool,
) -> Result<()> {
    let mut data = Bytes(data);
    let mut part = Part {
        start: 0,
        width,
        height,
        has_above: false,
    };
    if !is_key {
        let mut pair = || -> Result<(usize, usize)> {
            let [a, b, c] = data.array()?.map(usize::from);
            Ok((a << 4 | b >> 4, (b & 15) << 8 | c))
        };
        let ((x, end_x), (y, end_y)) = (pair()?, pair()?);
        if end_x >= width || end_y >= height || x > end_x || y > end_y {
            return Err(Error::Invalid("the part that changes"));
        }
        part = Part {
            start: y * width + x,
            width: end_x - x + 1,
            height: end_y - y + 1,
            has_above: y > 0,
        };
    }
    let next = || {
        Ok(match data.byte()? {
            first @ 0..128 => Step::Pixel(Pixel::Color(
                u32::from(first) << 8 | u32::from(data.byte()?),
            )),
            128 => Step::Pixel(Pixel::Above),
            129 => Step::Pixel(Pixel::Same),
            more => {
                let mut count = 0usize;
                for _ in 130..more {
                    count = count.saturating_mul(256);
                    count = count.saturating_add(usize::from(data.byte()?) + 1);
                }
                Step::Repeat(count)
            }
        })
    };
    draw(part, width, next, |at, pixel| {
        pixels[at] = pixel.unwrap_or_else(|from| pixels[from]);
    })
}

/// Reads the codes. Only the shortest ones are there.
pub(super) fn read_codes(bits: &mut BitReader, is_key: bool) -> Result<Vec<(u32, u8, u16)>> {
    let values = 270 - u32::from(is_key);
    let wrong = Error::Invalid("the codes");
    let mut codes: Vec<(u32, u8, u16)> = Vec::new();
    let mut has_code = [false; 270];
    let (mut length, mut next, mut count) = (0u32, 0i64, 0);
    loop {
        for _ in 0..count {
            let mut value = bits.take(8);
            if value >= 204 - u32::from(is_key) {
                value += 14 - u32::from(is_key);
            } else if value > 189 {
                value = 2 * value - 190 + bits.take(1);
            }
            if std::mem::replace(&mut has_code[value as usize], true) {
                return Err(wrong);
            }
            codes.push((next as u32, length as u8, value as u16));
            next += 1;
        }
        length += 1;
        next <<= 1;
        let left = (1 << length) - next;
        count = match left {
            0 => 0,
            _ => i64::from(bits.take((2 * left).ilog2())),
        };
        if length > 22 || count > left {
            return Err(wrong);
        }
        if count == left {
            break;
        }
    }
    // All others follow in order, and the first ones of these can be a bit shorter.
    let left = i64::from(values) - codes.len() as i64;
    let mut free = (2 << length) - 2 * next - left;
    while free < 0 {
        length += 1;
        next <<= 1;
        free = (2 << length) - 2 * next - left;
    }
    for value in (0..values).filter(|&value| !has_code[value as usize]) {
        if free == 0 {
            length += 1;
            next <<= 1;
        }
        free -= 1;
        codes.push((next as u32, length as u8, value as u16));
        next += 1;
    }
    match next == 1 << length {
        true => Ok(codes),
        false => Err(wrong),
    }
}

/// Reads a part of a picture with codes for the numbers of colors.
pub(super) fn read_coded(
    bits: &mut BitReader,
    screen: &mut Screen,
    part: Option<Part>,
) -> Result<()> {
    let (width, height) = screen.size;
    let is_key = part.is_some();
    let part = match part {
        Some(part) => part,
        None => {
            let [x, y, across, down] = [(); 4].map(|()| bits.take(12) as usize);
            if x + across >= width || y + down >= height {
                return Err(Error::Invalid("the part that changes"));
            }
            Part {
                start: y * width + x,
                width: across + 1,
                height: down + 1,
                has_above: y > 0,
            }
        }
    };
    let codes = Vlc::new(read_codes(bits, is_key)?);
    let next = || {
        bits.check()?;
        Ok(match codes.read(bits)? {
            color @ 0..256 => Step::Pixel(Pixel::Color(color.into())),
            268 => Step::Pixel(Pixel::Above),
            269 => Step::Pixel(Pixel::Same),
            number => {
                let size = match number - 256 {
                    11 => bits.take(4) + 10,
                    size => size.into(),
                };
                Step::Repeat((bits.take(size) + (1 << size) - 1) as usize)
            }
        })
    };
    let Screen {
        palette,
        numbers,
        colors,
        ..
    } = screen;
    let colors = colors.as_mut().ok_or(Error::Missing("the colors"))?;
    draw(part, width, next, |at, pixel| match pixel {
        Ok(number) => {
            numbers[at] = number as u8;
            colors[at] = palette[number as usize];
        }
        Err(from) => {
            numbers[at] = numbers[from];
            colors[at] = colors[from];
        }
    })?;
    bits.check()
}
