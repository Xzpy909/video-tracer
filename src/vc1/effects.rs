//! Windows Media Image, for slide shows. A frame shows a part of the last picture, or mixes it
//! with the one before, and only says where these parts are. So the pictures can move without any
//! new ones.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::{ChromaFormat, Picture, Plane, check_size};

/// Fractions have 16 bits behind the point.
const ONE: i32 = 1 << 16;

/// Which part of a picture to show. Everything is a fraction.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Sprite {
    /// The step from one sample to the next, and where the first one is.
    x_step: i32,
    x: i32,
    y_step: i32,
    y: i32,
    /// How much there is of it.
    opacity: i32,
}

fn fraction(bits: &mut BitReader) -> i32 {
    (bits.take(30) as i32 - (1 << 29)) << 1
}

fn read_sprite(bits: &mut BitReader) -> Sprite {
    let mut sprite = Sprite {
        x_step: ONE,
        y_step: ONE,
        opacity: ONE,
        ..Sprite::default()
    };
    match bits.take(2) {
        0 => sprite.x = fraction(bits),
        1 => {
            sprite.x_step = fraction(bits);
            sprite.y_step = sprite.x_step;
            sprite.x = fraction(bits);
        }
        2 => {
            sprite.x_step = fraction(bits);
            sprite.x = fraction(bits);
            sprite.y_step = fraction(bits);
        }
        // The others are for rotation, which no known file has.
        _ => {
            sprite.x_step = fraction(bits);
            fraction(bits);
            sprite.x = fraction(bits);
            fraction(bits);
            sprite.y_step = fraction(bits);
        }
    }
    sprite.y = fraction(bits);
    if bits.flag() {
        sprite.opacity = fraction(bits);
    }
    sprite
}

/// Reads what to do with the last picture, and with the one before if there are two. At most
/// `spare` bits can be missing.
pub(super) fn read(bits: &mut BitReader, has_two: bool, spare: usize) -> Result<[Sprite; 2]> {
    let mut sprites = [Sprite::default(); 2];
    for sprite in &mut sprites[..1 + usize::from(has_two)] {
        *sprite = read_sprite(bits);
    }
    // The name of an effect and its numbers. The result is described above already.
    bits.skip(2);
    if bits.take(30) != 0 {
        match bits.take(4) {
            7 => {
                read_sprite(bits);
            }
            14 => {
                read_sprite(bits);
                read_sprite(bits);
            }
            count => bits.skip(30 * count),
        }
        let count = bits.take(16);
        if count > 10 {
            return Err(Error::Invalid("the numbers of an effect"));
        }
        bits.skip(30 * count);
    }
    bits.skip(1);
    let position = bits.position();
    bits.back_to(position.saturating_sub(spare));
    bits.check()?;
    Ok(sprites)
}

/// Draws the last picture, mixed with the one before if it is there. `size` is the part of them
/// that counts, and `shown` the size of the frame.
pub(super) fn draw(
    pictures: [Option<&Picture<u8>>; 2],
    size: (usize, usize),
    sprites: &[Sprite; 2],
    shown: (usize, usize),
) -> Result<Picture<u8>> {
    check_size(size.0, size.1)?;
    check_size(shown.0, shown.1)?;
    const MOST: usize = 1 << 14;
    if [size.0, size.1, shown.0, shown.1]
        .iter()
        .any(|&size| size > MOST)
    {
        return Err(Error::Unsupported("such a large picture"));
    }
    if size.0 % 2 + size.1 % 2 > 0 {
        return Err(Error::Unsupported("pictures for effects with an odd size"));
    }
    let limited = sprites.map(|sprite| limit(sprite, size, shown));
    let opacity = sprites[1].opacity.clamp(0, ONE - 1);
    let mut frame = Picture::tight(shown.0, shown.1, ChromaFormat::Yuv420, 3, 128)?;
    for (index, plane) in frame.planes.iter_mut().enumerate() {
        let rows = size.1 >> usize::from(index > 0);
        let [Some(last), before] = pictures.map(|picture| picture.map(|p| &p.planes[index])) else {
            return Err(Error::Missing("a picture to show"));
        };
        let sprites = limited.map(|sprite| match index {
            0 => sprite,
            _ => Sprite {
                x: sprite.x >> 1,
                y: sprite.y >> 1,
                ..sprite
            },
        });
        let mut lines = [
            Lines::new(last, sprites[0], rows),
            Lines::new(before.unwrap_or(last), sprites[1], rows),
        ];
        for (y, row) in plane.samples.chunks_exact_mut(plane.width).enumerate() {
            let (first, first_part) = lines[0].line(y, row.len());
            row.copy_from_slice(first);
            if before.is_none() {
                continue;
            }
            let (second, second_part) = lines[1].line(y, row.len());
            // The result is rounded in another way then.
            if first_part == 0 && second_part != 0 {
                for (sample, &second) in row.iter_mut().zip(second) {
                    *sample = between(second, *sample, ONE - 1 - opacity);
                }
            } else {
                for (sample, &second) in row.iter_mut().zip(second) {
                    *sample = between(*sample, second, opacity);
                }
            }
        }
    }
    Ok(frame)
}

/// Keeps a sprite inside of its picture.
fn limit(sprite: Sprite, size: (usize, usize), shown: (usize, usize)) -> Sprite {
    let [width, height, shown_width, shown_height] =
        [size.0, size.1, shown.0, shown.1].map(|size| size as i32);
    let x = sprite.x.clamp(0, (width - 1) << 16);
    let y = sprite.y.clamp(0, (height - 1) << 16);
    let mut x_step = sprite.x_step;
    if x_step != ONE || (width << 16) - (shown_width << 16) != x {
        x_step = x_step.clamp(0, ((width << 16) - x - 1) / shown_width);
    }
    Sprite {
        x_step,
        x,
        y_step: sprite.y_step.clamp(0, ((height << 16) - y) / shown_height),
        y,
        ..sprite
    }
}

#[inline(always)]
fn between(first: u8, second: u8, part: i32) -> u8 {
    let (first, second) = (i32::from(first), i32::from(second));
    (first + (((second - first) * part) >> 16)) as u8
}

/// The lines of a sprite.
struct Lines<'a> {
    plane: &'a Plane<u8>,
    sprite: Sprite,
    /// The number of rows that count.
    rows: usize,
    /// Two rows of the picture with their numbers, as wide as the frame.
    known: [(usize, Vec<u8>); 2],
    line: Vec<u8>,
}

impl<'a> Lines<'a> {
    fn new(plane: &'a Plane<u8>, sprite: Sprite, rows: usize) -> Lines<'a> {
        Lines {
            plane,
            sprite,
            rows,
            known: [(); 2].map(|()| (usize::MAX, Vec::new())),
            line: Vec::new(),
        }
    }

    /// Makes a line of the frame. Also tells how far it is between two rows of the picture.
    fn line(&mut self, y: usize, width: usize) -> (&[u8], i32) {
        let place = self.sprite.y + self.sprite.y_step * y as i32;
        let (first, part) = ((place >> 16) as usize, place & 0xffff);
        let second = (first + 1).min(self.rows - 1);
        if self.known[1].0 == first {
            self.known.swap(0, 1);
        }
        self.stretch(0, first, width);
        if part == 0 {
            return (&self.known[0].1, 0);
        }
        self.stretch(1, second, width);
        let [(_, first), (_, second)] = &self.known;
        let samples = first.iter().zip(second);
        self.line.clear();
        self.line
            .extend(samples.map(|(&first, &second)| between(first, second, part)));
        (&self.line, part)
    }

    /// Makes a row as wide as the frame.
    fn stretch(&mut self, index: usize, row: usize, width: usize) {
        let (known, line) = &mut self.known[index];
        if *known == row {
            return;
        }
        *known = row;
        let last = self.plane.width - 1;
        let source = &self.plane.samples[row.min(self.plane.height - 1) * self.plane.width..];
        line.clear();
        line.extend((0..width as i32).map(|x| {
            let place = self.sprite.x + self.sprite.x_step * x;
            let first = ((place >> 16) as usize).min(last);
            let second = (first + 1).min(last);
            between(source[first], source[second], place & 0xffff)
        }));
    }
}

/// How many rows of a picture a sprite shows.
#[cfg(test)]
pub(super) fn shown_rows(data: &[u8], size: (usize, usize), shown: (usize, usize)) -> i32 {
    let sprite = limit(read_sprite(&mut BitReader::new(data)), size, shown);
    (sprite.y_step * shown.1 as i32) >> 16
}
