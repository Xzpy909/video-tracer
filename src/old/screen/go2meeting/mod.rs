//! Go2Meeting. The picture has tiles. What looks like text or lines keeps every pixel, and what
//! looks like a photograph is a JPEG image without headers. The mouse is drawn on top.

mod bits;
#[cfg(test)]
mod random;
mod tile;

use super::cursor::{Colors, Cursor};
use super::*;
use crate::bits::BitReader;
use crate::inflate::inflate;
use crate::mjpeg::BlockReader;
use crate::{idct, mjpeg};

/// What coefficients of luma are multiplied by, in the order in which they are stored.
#[rustfmt::skip]
const LUMA_WEIGHTS: [u16; 64] = [
    8, 6, 6, 7, 6, 5, 8, 7, 7, 7, 9, 9, 8, 10, 12, 20,
    13, 12, 11, 11, 12, 25, 18, 19, 15, 20, 29, 26, 31, 30, 29, 26,
    28, 28, 32, 36, 46, 39, 32, 34, 44, 35, 28, 28, 40, 55, 41, 44,
    48, 49, 52, 52, 52, 31, 39, 57, 61, 56, 50, 60, 46, 51, 52, 50,
];

#[rustfmt::skip]
const CHROMA_WEIGHTS: [u16; 64] = [
    9, 9, 9, 12, 11, 12, 24, 13, 13, 24, 50, 33, 28, 33, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
];

/// How tiles are packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packing {
    Adaptive,
    Zlib,
}

/// The picture and its tiles.
struct Picture {
    screen: Screen,
    packing: Packing,
    /// The size of a tile.
    tile: (usize, usize),
}

/// The place of a tile in the picture, and the part of its size that is there.
#[derive(Clone, Copy)]
struct Place {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// The pixels of a tile that an image has.
struct Mask {
    pixels: Vec<bool>,
    /// Which blocks of 8x8 pixels the image has. There are always two beside each other.
    blocks: Vec<bool>,
}

#[derive(Default)]
pub(crate) struct Go2Meeting {
    picture: Option<Picture>,
    cursor: Option<Cursor>,
    place: (i32, i32),
    /// Whether what JPEG images call blue is red.
    is_swapped: bool,
    is_damaged: bool,
}

/// A number with the most significant byte first.
fn number(data: &mut Bytes) -> Result<usize> {
    Ok(u32::from_be_bytes(data.array()?) as usize)
}

impl Picture {
    fn read(data: &mut Bytes, old: Option<Picture>) -> Result<Picture> {
        let size = (number(data)?, number(data)?);
        check_size(size.0, size.1)?;
        let packing = match number(data)? {
            2 => Packing::Adaptive,
            3 => Packing::Zlib,
            _ => return Err(Error::Unsupported("this way to pack the tiles")),
        };
        let tile = (number(data)?, number(data)?);
        check_size(tile.0, tile.1)?;
        if !tile.0.is_multiple_of(16) || !tile.1.is_multiple_of(16) || tile.0 > 1 << 14 {
            return Err(Error::Invalid("the size of the tiles"));
        }
        let colors = (data.byte()?, number(data)?, number(data)?, number(data)?);
        if colors != (32, 0xff0000, 0xff00, 0xff) {
            return Err(Error::Unsupported("these colors"));
        }
        let screen = old.map(|old| old.screen);
        let screen = screen.filter(|old| (old.width, old.height) == size);
        Ok(Picture {
            screen: screen.unwrap_or_else(|| Screen::new(size, (Pixels::Rgb, 3))),
            packing,
            tile,
        })
    }

    fn read_tile(&mut self, data: &mut Bytes, is_swapped: bool) -> Result<()> {
        let [x, y] = data.array()?.map(usize::from);
        let (x, y) = (x * self.tile.0, y * self.tile.1);
        if x >= self.screen.width || y >= self.screen.height {
            return Err(Error::Invalid("the number of a tile"));
        }
        let place = Place {
            x,
            y,
            width: self.tile.0.min(self.screen.width - x),
            height: self.tile.1.min(self.screen.height - y),
        };
        match self.packing {
            Packing::Adaptive => self.read_adaptive(data, place, is_swapped),
            Packing::Zlib => self.read_zlib(data, place),
        }
    }

    /// The bytes of the rows of a tile.
    fn rows(&self, place: Place) -> Result<impl Iterator<Item = Range<usize>> + use<>> {
        let size = (place.width, place.height);
        self.screen.rows((place.x, place.y), size)
    }

    fn read_adaptive(&mut self, data: &mut Bytes, place: Place, is_swapped: bool) -> Result<()> {
        if data.0.is_empty() {
            return Ok(());
        }
        // The number of ones at the start is the number of bytes that follow.
        let first = data.byte()?;
        let more = first.leading_ones();
        if more > 3 {
            return Err(Error::Invalid("the size of a part"));
        }
        let size = (0..more).try_fold(usize::from(first & 0x7f >> more), |size, _| {
            Ok(size << 8 | usize::from(data.byte()?))
        })?;
        if size == 0 {
            return self.read_image(data.0, place, None, is_swapped);
        }
        let size_of_tile = (place.width, place.height);
        let (pixels, open) = tile::read_tile(data.take(size)?, size_of_tile)?;
        for (row, colors) in self.rows(place)?.zip(pixels.chunks_exact(place.width)) {
            let bytes = self.screen.bytes[row].as_chunks_mut::<3>().0;
            for (bytes, color) in bytes.iter_mut().zip(colors) {
                let [blue, green, red, _] = color.to_le_bytes();
                *bytes = [blue, green, red];
            }
        }
        if data.0.is_empty() {
            return Ok(());
        }
        let across = 2 * place.width.div_ceil(16);
        let mut blocks = vec![false; across * 2 * place.height.div_ceil(16)];
        let pixels: Vec<bool> = pixels.iter().map(|&color| color == open).collect();
        for (at, _) in pixels.iter().enumerate().filter(|(_, is_open)| **is_open) {
            let (x, y) = (at % place.width, at / place.width);
            blocks[y / 8 * across + x / 8] = true;
        }
        self.read_image(data.0, place, Some(&Mask { pixels, blocks }), is_swapped)
    }

    fn read_zlib(&mut self, data: &mut Bytes, place: Place) -> Result<()> {
        let kind = data.byte()? >> 5;
        if kind == 1 {
            return self.read_image(data.0, place, None, false);
        }
        let color = |[red, green, blue]: [u8; 3]| [blue, green, red];
        // The color that stands for the pixels of an image.
        let open = match kind {
            2 => None,
            _ => Some(data.array()?),
        };
        if let (0, Some(open)) = (kind, open) {
            for row in self.rows(place)? {
                self.screen.bytes[row].as_chunks_mut().0.fill(color(open));
            }
            return Ok(());
        }
        let count = usize::from(data.byte()?) + 1;
        let palette: &[[u8; 3]] = data.take(3 * count)?.as_chunks().0;
        let open = open.and_then(|open| palette.iter().position(|color| *color == open));
        if data.0.len() < 2 {
            return Ok(());
        }
        let size = usize::from(data.word()?);
        let packed = inflate(data.take(size)?, (self.tile.0 + 1) * self.tile.1)?;
        let bits = &mut BitReader::new(&packed);
        let bits_per_pixel = match count {
            1..=2 => 1,
            3..=4 => 2,
            5..=16 => 4,
            _ => 8,
        };
        let mut pixels = vec![false; place.width * place.height];
        let rows = self.rows(place)?.zip(pixels.chunks_exact_mut(place.width));
        for (row, flags) in rows {
            // The row can stay as it was.
            if bits.take(8) > 0 {
                continue;
            }
            let bytes = self.screen.bytes[row].as_chunks_mut().0;
            for (bytes, flag) in bytes.iter_mut().zip(flags) {
                let number = bits.take(bits_per_pixel) as usize;
                *flag = Some(number) == open;
                *bytes = match palette.get(number) {
                    Some(&own) if !*flag => color(own),
                    _ => [0; 3],
                };
            }
            let rest = place.width.next_multiple_of(16) - place.width;
            bits.skip(bits_per_pixel * rest as u32);
        }
        bits.check()?;
        if kind == 2 {
            return Ok(());
        }
        // Then there are the numbers of macroblocks, and a bit for each one.
        data.byte()?;
        let (columns, rows) = (place.width.div_ceil(16), place.height.div_ceil(16));
        let flags = data.take((columns * rows).div_ceil(8))?;
        let blocks = (0..4 * columns * rows).map(|block| {
            let (x, y) = (block % (2 * columns) / 2, block / (2 * columns) / 2);
            let number = y * columns + x;
            flags[number / 8] >> (number % 8) & 1 > 0
        });
        let blocks = blocks.collect();
        self.read_image(data.0, place, Some(&Mask { pixels, blocks }), false)
    }

    /// Reads a JPEG image, and draws it where the mask says so.
    fn read_image(
        &mut self,
        data: &[u8],
        place: Place,
        mask: Option<&Mask>,
        is_swapped: bool,
    ) -> Result<()> {
        // A byte with only ones has an empty one after it.
        let mut bytes = Vec::with_capacity(data.len());
        let mut rest = data.iter().peekable();
        while let Some(&byte) = rest.next() {
            bytes.push(byte);
            if byte == 0xff {
                rest.next_if(|&&next| next == 0);
            }
        }
        let mut reader = BlockReader::new(&bytes)?;
        let columns = place.width.div_ceil(16);
        for number in 0..columns * place.height.div_ceil(16) {
            let (column, row) = (number % columns, number / columns);
            let has_block = |block: usize| {
                let at = (2 * row + block / 2) * 2 * columns + 2 * column + block % 2;
                mask.is_none_or(|mask| mask.blocks[at])
            };
            if !(0..4).any(has_block) {
                continue;
            }
            let mut blocks = [[0; 64]; 6];
            for (index, block) in blocks.iter_mut().enumerate() {
                let (plane, weights) = match index {
                    0..4 if !has_block(index) => continue,
                    0..4 => (0, &LUMA_WEIGHTS),
                    _ => (index - 3, &CHROMA_WEIGHTS),
                };
                reader.read(plane, weights, block)?;
                idct::simple(block);
            }
            let (left, top) = (16 * column, 16 * row);
            for y in top..(top + 16).min(place.height) {
                for x in left..(left + 16).min(place.width) {
                    if mask.is_some_and(|mask| !mask.pixels[y * place.width + x]) {
                        continue;
                    }
                    let (own_x, own_y) = (x % 16, y % 16);
                    let luma = blocks[own_y / 8 * 2 + own_x / 8][own_y % 8 * 8 + own_x % 8];
                    let chroma = own_y / 2 * 8 + own_x / 2;
                    let samples = [luma, blocks[4][chroma], blocks[5][chroma]];
                    let mut color = mjpeg::color(samples.map(i32::from));
                    if !is_swapped {
                        color.reverse();
                    }
                    let at = 3 * ((place.y + y) * self.screen.width + place.x + x);
                    self.screen.bytes[at..at + 3].copy_from_slice(&color);
                }
            }
        }
        Ok(())
    }
}

impl Go2Meeting {
    /// Reads all parts. One that is damaged does not matter for the others. Returns whether there
    /// was a header.
    fn read(&mut self, data: &[u8]) -> Result<bool> {
        let mut data = Bytes(data);
        let version = data.array()?;
        let [b'G', b'2', b'M', b'2'..=b'5'] = version else {
            return Err(Error::Invalid("the start of a packet"));
        };
        self.is_swapped = version[3] == b'2';
        let mut result = Ok(());
        let mut is_key = false;
        while data.0.len() > 5 {
            let size = u32::from_le_bytes(data.array()?) as usize;
            let kind = data.byte()?;
            let part = size.checked_sub(1).ok_or(Error::UnexpectedEnd);
            let mut part = Bytes(part.and_then(|size| data.take(size))?);
            let read = match kind {
                0xc8 => {
                    let picture = Picture::read(&mut part, self.picture.take())?;
                    self.picture = Some(picture);
                    is_key = true;
                    Ok(())
                }
                0xc9 => match &mut self.picture {
                    Some(picture) => picture.read_tile(&mut part, self.is_swapped),
                    None => Err(Error::Missing("a key frame")),
                },
                0xca => part.word().and_then(|x| {
                    self.place = (x.into(), part.word()?.into());
                    Ok(())
                }),
                0xcb => read_cursor(&mut part).map(|cursor| self.cursor = Some(cursor)),
                _ => Ok(()),
            };
            result = result.and(read);
        }
        result.map(|()| is_key)
    }
}

fn read_cursor(data: &mut Bytes) -> Result<Cursor> {
    data.take(4)?;
    let [width, height, x, y] = data.array()?.map(usize::from);
    let kind = match data.byte()? {
        1 => Colors::BlackAndWhite,
        32 => Colors::Full,
        _ => return Err(Error::Unsupported("this kind of mouse")),
    };
    Cursor::read((x, y), (width, height), kind, data)
}

impl Format for Go2Meeting {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        // Without any part, nothing has changed.
        if data.len() < 12 {
            return Ok(());
        }
        let result = self.read(data);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let Some(picture) = &self.picture else {
            return Err(result.err().unwrap_or(Error::Missing("a key frame")));
        };
        let mut shown = picture.screen.clone();
        if let Some(cursor) = &self.cursor {
            cursor.draw(self.place, &mut shown);
        }
        shown.show(&[[0; 3]; 256], timestamp, (is_key, self.is_damaged), output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        *self = Go2Meeting::default();
    }
}
