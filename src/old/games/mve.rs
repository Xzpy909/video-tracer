//! Interplay MVE. Blocks of 8x8 pixels have a few colors, or come from this picture or the last
//! two. There are three ways to store pictures, and one of them can have 15 bits per pixel too.

use super::super::{Bytes, Canvas, Palette, Pixels, read_palette};
use super::show;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// Something at the start of the data that is not needed.
const GAP: usize = 14;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    has_15_bits: bool,
    palette: Option<Box<Palette>>,
    /// The last picture, and the one before.
    last: [Option<Canvas>; 2],
    /// The same for what the third way draws before blocks are chosen from it.
    hidden: [Option<Canvas>; 2],
    is_damaged: bool,
}

/// Where a block is copied from. `place` is the number of the first pixel there, and can be
/// outside. Blocks go on in the next row at the right edge.
fn copy(canvas: &mut Canvas, from: Option<&Canvas>, at: usize, place: isize) -> Result<()> {
    let width = canvas.width;
    let last = (canvas.height - 8) * width + width - 8;
    let place = usize::try_from(place).ok().filter(|place| *place <= last);
    let place = place.ok_or(Error::Invalid("a block from outside of the picture"))?;
    for row in (0..8).map(|row| row * width) {
        let source = &from.unwrap_or(canvas).pixels[place + row..][..8];
        let pixels: [u32; 8] = source.try_into().unwrap();
        canvas.pixels[at + row..][..8].copy_from_slice(&pixels);
    }
    Ok(())
}

fn put(canvas: &mut Canvas, at: usize, block: &[u32; 64]) {
    let width = canvas.width;
    for (row, pixels) in block.as_chunks::<8>().0.iter().enumerate() {
        canvas.pixels[at + row * width..][..8].copy_from_slice(pixels);
    }
}

/// The first pixels of all blocks.
fn places(canvas: &Canvas) -> impl Iterator<Item = usize> + use<> {
    let (width, height) = (canvas.width, canvas.height);
    (0..height / 8).flat_map(move |y| (0..width / 8).map(move |x| 8 * (y * width + x)))
}

/// Reads a block where each byte is a pixel.
fn read_pixels(bytes: &mut Bytes) -> Result<[u32; 64]> {
    Ok(bytes.array::<64>()?.map(u32::from))
}

fn read_bits(bytes: &mut Bytes, count: usize) -> Result<u64> {
    let mut all = [0; 8];
    all[..count].copy_from_slice(bytes.take(count)?);
    Ok(u64::from_le_bytes(all))
}

/// Reads the colors of a block.
struct Colors<'a, 'b> {
    bytes: &'a mut Bytes<'b>,
    has_15_bits: bool,
}

impl Colors<'_, '_> {
    fn next<const N: usize>(&mut self) -> Result<[u32; N]> {
        let mut colors = [0; N];
        for color in &mut colors {
            *color = match self.has_15_bits {
                true => self.bytes.small_word()?.into(),
                false => self.bytes.byte()?.into(),
            };
        }
        Ok(colors)
    }

    /// The order of two colors says something: what comes first is the plain way.
    fn is_plain(&self, first: u32, second: u32) -> bool {
        match self.has_15_bits {
            true => first & 0x8000 == 0,
            false => first <= second,
        }
    }

    /// Two colors for the whole block.
    fn two(&mut self) -> Result<[u32; 64]> {
        let colors = self.next::<2>()?;
        let is_fine = self.is_plain(colors[0], colors[1]);
        let bits = read_bits(self.bytes, if is_fine { 8 } else { 2 })?;
        Ok(std::array::from_fn(|at| {
            let bit = if is_fine { at } else { pair(at) };
            colors[(bits >> bit & 1) as usize]
        }))
    }

    /// Two colors for each part of the block.
    fn two_in_parts(&mut self) -> Result<[u32; 64]> {
        let mut parts = [([0; 2], 0); 4];
        parts[0].0 = self.next()?;
        if self.is_plain(parts[0].0[0], parts[0].0[1]) {
            parts[0].1 = read_bits(self.bytes, 2)?;
            for part in &mut parts[1..] {
                *part = (self.next()?, read_bits(self.bytes, 2)?);
            }
            return Ok(std::array::from_fn(|at| {
                let (part, bit) = quarter(at);
                parts[part].0[(parts[part].1 >> bit & 1) as usize]
            }));
        }
        parts[0].1 = read_bits(self.bytes, 4)?;
        parts[1] = (self.next()?, read_bits(self.bytes, 4)?);
        let is_upright = self.is_plain(parts[1].0[0], parts[1].0[1]);
        Ok(std::array::from_fn(|at| {
            let (part, bit) = half(at, is_upright);
            parts[part].0[(parts[part].1 >> bit & 1) as usize]
        }))
    }

    /// Four colors for the whole block.
    fn four(&mut self) -> Result<[u32; 64]> {
        let colors = self.next::<4>()?;
        let ways = [
            self.is_plain(colors[0], colors[1]),
            self.is_plain(colors[2], colors[3]),
        ];
        let bits = match ways {
            [true, true] => {
                let bits = [read_bits(self.bytes, 8)?, read_bits(self.bytes, 8)?];
                return Ok(std::array::from_fn(|at| {
                    colors[(bits[at / 32] >> (2 * (at % 32)) & 3) as usize]
                }));
            }
            [true, false] => read_bits(self.bytes, 4)?,
            _ => read_bits(self.bytes, 8)?,
        };
        Ok(std::array::from_fn(|at| {
            let place = match ways {
                [true, _] => pair(at),
                // Two pixels next to each other, or one below the other.
                [_, true] => at / 2,
                _ => at / 16 * 8 + at % 8,
            };
            colors[(bits >> (2 * place) & 3) as usize]
        }))
    }

    /// Four colors for each part of the block.
    fn four_in_parts(&mut self) -> Result<[u32; 64]> {
        let mut parts = [([0; 4], 0); 4];
        parts[0].0 = self.next()?;
        if self.is_plain(parts[0].0[0], parts[0].0[1]) {
            parts[0].1 = read_bits(self.bytes, 4)?;
            for part in &mut parts[1..] {
                *part = (self.next()?, read_bits(self.bytes, 4)?);
            }
            return Ok(std::array::from_fn(|at| {
                let (part, bit) = quarter(at);
                parts[part].0[(parts[part].1 >> (2 * bit) & 3) as usize]
            }));
        }
        parts[0].1 = read_bits(self.bytes, 8)?;
        parts[1] = (self.next()?, read_bits(self.bytes, 8)?);
        let is_upright = self.is_plain(parts[1].0[0], parts[1].0[1]);
        Ok(std::array::from_fn(|at| {
            let (part, bit) = half(at, is_upright);
            parts[part].0[(parts[part].1 >> (2 * bit) & 3) as usize]
        }))
    }
}

/// The number of the 2x2 pixels that a pixel is in.
fn pair(at: usize) -> usize {
    at / 16 * 4 + at % 8 / 2
}

/// The number of the 4x4 pixels that a pixel is in, and its place there. They go down first.
fn quarter(at: usize) -> (usize, usize) {
    let (x, y) = (at % 8, at / 8);
    (x / 4 * 2 + y / 4, y % 4 * 4 + x % 4)
}

/// The same for two halves, next to each other or one below the other.
fn half(at: usize, is_upright: bool) -> (usize, usize) {
    let (x, y) = (at % 8, at / 8);
    match is_upright {
        true => (x / 4, 4 * y + x % 4),
        false => (at / 32, at % 32),
    }
}

/// How far a block moves that is not near, for the byte in the file.
fn far_vector(byte: u8) -> (isize, isize) {
    let byte = isize::from(byte);
    match byte {
        0..56 => (8 + byte % 7, byte / 7),
        _ => ((byte - 56) % 29 - 14, 8 + (byte - 56) / 29),
    }
}

/// Finds which blocks change in the third way.
fn read_changes(data: &[u8], count: usize) -> Result<Vec<bool>> {
    let mut bytes = Bytes(data);
    let mut changes = Vec::with_capacity(count);
    while changes.len() < count {
        // The last bit that is 1 is only there to mark the end.
        let word = bytes.small_word()?;
        let bits = 15u32.saturating_sub(word.trailing_zeros());
        changes.extend((0..bits).map(|bit| word << bit & 0x8000 != 0));
    }
    changes.truncate(count);
    Ok(changes)
}

impl Decoder {
    /// The newest way, with a kind for each block. Returns whether the picture stands on its own.
    fn read_kinds(&self, data: &[u8], kinds: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let data = data.get(GAP..).ok_or(Error::UnexpectedEnd)?;
        let mut bytes = Bytes(data);
        let has_15_bits = self.has_15_bits;
        // With 15 bits, vectors are apart from the other data.
        let mut vectors = Bytes(&[]);
        if has_15_bits {
            let place = usize::from(bytes.small_word()?);
            vectors = Bytes(data.get(place..).ok_or(Error::UnexpectedEnd)?);
        }
        let width = canvas.width as isize;
        let kinds = kinds.iter().flat_map(|byte| [byte & 15, byte >> 4]);
        let mut kinds = kinds.fuse();
        let mut is_key = true;
        for at in places(canvas) {
            let kind = kinds.next().ok_or(Error::UnexpectedEnd)?;
            let mut vector = || match has_15_bits {
                true => vectors.byte(),
                false => bytes.byte(),
            };
            // The picture to copy from, if it is not this one, and how far the block moves.
            let from = match kind {
                0 => Some((Some(0), (0, 0))),
                1 => Some((Some(1), (0, 0))),
                15 if has_15_bits => Some((Some(1), (0, 0))),
                2 => Some((Some(1), far_vector(vector()?))),
                3 => {
                    let (x, y) = far_vector(vector()?);
                    Some((None, (-x, -y)))
                }
                4 => {
                    let byte = isize::from(vector()?);
                    Some((Some(0), (byte % 16 - 8, byte / 16 - 8)))
                }
                5 | 6 if kind == 5 || has_15_bits => {
                    let [x, y] = bytes.array()?.map(|byte: u8| isize::from(byte as i8));
                    Some((Some(usize::from(kind) - 5), (x, y)))
                }
                _ => None,
            };
            if let Some((which, (x, y))) = from {
                let from = match which {
                    Some(which) => {
                        let last: &Option<Canvas> = &self.last[which];
                        Some(last.as_ref().ok_or(Error::Missing("a picture before"))?)
                    }
                    None => None,
                };
                is_key &= from.is_none();
                copy(canvas, from, at, at as isize + y * width + x)?;
                continue;
            }
            let mut colors = Colors {
                bytes: &mut bytes,
                has_15_bits,
            };
            let block = match kind {
                7 => colors.two()?,
                8 => colors.two_in_parts()?,
                9 => colors.four()?,
                10 => colors.four_in_parts()?,
                11 => colors.next()?,
                12 => {
                    let colors: [u32; 16] = colors.next()?;
                    std::array::from_fn(|at| colors[pair(at)])
                }
                13 => {
                    let colors: [u32; 4] = colors.next()?;
                    std::array::from_fn(|at| colors[at / 32 * 2 + at % 8 / 4])
                }
                14 => colors.next::<1>()?.repeat(64).try_into().unwrap(),
                15 => {
                    let colors: [u32; 2] = colors.next()?;
                    std::array::from_fn(|at| colors[(at / 8 + at) % 2])
                }
                _ => return Err(Error::Invalid("the kind of a block")),
            };
            put(canvas, at, &block);
        }
        Ok(is_key)
    }

    /// The oldest way. Blocks are new or come from the last picture, or from this one.
    fn read_old(&self, data: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let count = canvas.width * canvas.height / 64;
        let data = data.get(GAP..).ok_or(Error::UnexpectedEnd)?;
        let (numbers, data) = data
            .split_at_checked(2 * count)
            .ok_or(Error::UnexpectedEnd)?;
        let places: Vec<_> = places(canvas).collect();
        self.read_numbers(
            numbers,
            data,
            canvas,
            &places,
            self.last.each_ref().map(Option::as_ref),
        )
    }

    /// Draws blocks that have a number each: 0 for new pixels, and otherwise where they are in
    /// one of two pictures.
    fn read_numbers(
        &self,
        numbers: &[u8],
        data: &[u8],
        canvas: &mut Canvas,
        places: &[usize],
        last: [Option<&Canvas>; 2],
    ) -> Result<bool> {
        let numbers = numbers.as_chunks().0.iter().copied();
        let numbers: Vec<_> = numbers.map(u16::from_le_bytes).collect();
        if numbers.len() < places.len() {
            return Err(Error::UnexpectedEnd);
        }
        let mut bytes = Bytes(data);
        let mut is_key = true;
        // All new pixels come first, because other blocks can use those after them.
        for (&at, &number) in places.iter().zip(&numbers) {
            if number == 0 {
                put(canvas, at, &read_pixels(&mut bytes)?);
            } else if let Some(before) = last[1] {
                copy(canvas, Some(before), at, at as isize)?;
            }
        }
        for (&at, &number) in places.iter().zip(&numbers) {
            let (from, base) = match number {
                0 => continue,
                0x8000.. => (last[0], 0xc000),
                _ => (None, 0x4000),
            };
            if number >= 0x8000 {
                is_key = false;
                if from.is_none() {
                    return Err(Error::Missing("the picture before"));
                }
            }
            copy(canvas, from, at, (at + usize::from(number)) as isize - base)?;
        }
        Ok(is_key)
    }

    /// The third way. Only some blocks change, and they have a picture of their own.
    fn read_changed(
        &mut self,
        data: &[u8],
        numbers: &[u8],
        changes: &[u8],
        canvas: &mut Canvas,
    ) -> Result<bool> {
        let data = data.get(GAP..).ok_or(Error::UnexpectedEnd)?;
        let changes = read_changes(changes, canvas.width * canvas.height / 64)?;
        let places = places(canvas).zip(changes).filter(|(_, change)| *change);
        let places: Vec<_> = places.map(|(at, _)| at).collect();
        let empty = || Canvas::new(canvas.width, canvas.height);
        let mut hidden = self.hidden[1].take().unwrap_or_else(empty);
        let last = [self.hidden[0].as_ref(), None];
        let result = self.read_numbers(numbers, data, &mut hidden, &places, last);
        for &at in &places {
            copy(canvas, Some(&hidden), at, at as isize)?;
        }
        self.hidden.swap(0, 1);
        self.hidden[0] = Some(hidden);
        let is_all = 64 * places.len() == canvas.pixels.len();
        result.map(|is_key| is_key && is_all)
    }

    fn read(&mut self, data: &[u8], canvas: &mut Canvas) -> Result<bool> {
        let (header, rest) = data.split_first_chunk::<8>().ok_or(Error::UnexpectedEnd)?;
        let mut rest = Bytes(rest);
        let mut part =
            |at: usize| rest.take(u16::from_le_bytes([header[at], header[at + 1]]).into());
        let (data, kinds, changes) = (part(2)?, part(4)?, part(6)?);
        match header[0] {
            0x11 => self.read_kinds(data, kinds, canvas),
            _ if self.has_15_bits => Err(Error::Invalid("pictures of this kind have a palette")),
            6 => self.read_old(data, canvas),
            0x10 => self.read_changed(data, kinds, changes, canvas),
            _ => Err(Error::Unsupported("this kind of picture")),
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.has_15_bits = bits == 15 || bits == 16;
        self.reset();
    }

    /// Takes a palette.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.palette = read_palette(config);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        if !size.0.is_multiple_of(8) || !size.1.is_multiple_of(8) {
            return Err(Error::Invalid("the size of the picture"));
        }
        if self.palette.is_none() && !self.has_15_bits {
            return Err(Error::Missing("the palette"));
        }
        let last = self.last[0].clone();
        let mut canvas = last.unwrap_or_else(|| Canvas::new(size.0, size.1));
        let result = self.read(data, &mut canvas);
        self.last.swap(0, 1);
        let canvas = self.last[0].insert(canvas);
        // Some pictures are only there for those after them.
        if data.get(1) == Some(&0) {
            self.is_damaged |= result.is_err();
            return result.map(|_| ());
        }
        let empty = [[0; 3]; 256];
        let look = match &self.palette {
            Some(palette) if !self.has_15_bits => (Pixels::Numbers, &**palette),
            _ => (Pixels::Bits15, &empty),
        };
        show(
            canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.last = [None, None];
        self.hidden = [None, None];
        self.is_damaged = false;
    }
}
