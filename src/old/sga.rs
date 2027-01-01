//! Digital Pictures SGA, from games for Sega CD. A picture has tiles of 8x8 pixels, as the chip of
//! the console draws them.

use super::{Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;

/// The most that there can be after unpacking.
const MOST: usize = 1 << 16;

pub(crate) struct Sga {
    palette: Box<Palette>,
    /// Whether the pixels at the sides of each pair change places in every second row. Data that
    /// is not packed does not say so itself.
    is_swapped: bool,
}

impl Sga {
    pub fn new() -> Sga {
        Sga {
            palette: Box::new([[0; 3]; 256]),
            is_swapped: false,
        }
    }

    fn read(&mut self, data: &[u8]) -> Result<(Canvas, (usize, usize))> {
        let head = data.get(..14).ok_or(Error::UnexpectedEnd)?;
        let (flags, palettes) = (head[8], usize::from(head[9]));
        let (columns, rows) = (usize::from(head[10]), usize::from(head[11]));
        if palettes > 4 || columns == 0 || rows == 0 {
            return Err(Error::Invalid("the header of a picture"));
        }
        let (has_palette_last, has_map) = (flags & 4 != 0, flags & 0x80 != 0);
        let mut count = columns * rows;
        if has_map {
            let most = count;
            count = u16::from_be_bytes([head[12], head[13]]).into();
            if !(1..=most).contains(&count) {
                return Err(Error::Invalid("the number of tiles"));
            }
        }
        let rest = &data[if has_map { 14 } else { 12 }..];
        // How far back copies go in bits, and what is added to their lengths.
        let (is_swapped, bits, more) = match head[0] {
            0xc1 => (self.is_swapped, 0, 0),
            0xe7 | 0xcb | 0xcd => (true, 12, 1),
            0xc9 => (true, 13, 1),
            0xc8 => (true, 13, 0),
            0xc7 => (false, 13, 1),
            0xc6 => (false, 13, 0),
            _ => return Err(Error::Unsupported("this kind of picture")),
        };
        self.is_swapped = is_swapped;
        let mut unpacked = Vec::new();
        let rest = match head[0] {
            0xc1 => rest,
            0xe7 => {
                // Three parts, and each can be packed.
                let (sizes, mut rest) = rest.split_at_checked(6).ok_or(Error::UnexpectedEnd)?;
                for size in sizes.as_chunks().0 {
                    let size = u16::from_be_bytes(*size);
                    let part = rest.split_at_checked(usize::from(size & 0x7fff));
                    let part = part.ok_or(Error::UnexpectedEnd)?;
                    rest = part.1;
                    match size >> 15 {
                        0 => unpack(part.0, bits, more, &mut unpacked)?,
                        _ => unpacked.extend(part.0),
                    }
                }
                unpacked.extend(rest);
                &unpacked
            }
            _ => {
                unpack(rest, bits, more, &mut unpacked)?;
                &unpacked
            }
        };

        let sizes = match has_palette_last {
            true => [32 * count, 18 * palettes],
            false => [18 * palettes, 32 * count],
        };
        let (first, rest) = rest
            .split_at_checked(sizes[0])
            .ok_or(Error::UnexpectedEnd)?;
        let (second, map) = rest
            .split_at_checked(sizes[1])
            .ok_or(Error::UnexpectedEnd)?;
        let (colors, tiles) = match has_palette_last {
            true => (second, first),
            false => (first, second),
        };
        for (colors, data) in
            (self.palette.as_chunks_mut::<16>().0.iter_mut()).zip(colors.as_chunks().0)
        {
            *colors = read_palette(data);
        }
        // The map comes last. FFmpeg looks for it right after the palettes, also if the tiles follow
        // there.
        let map_bits = match palettes {
            0..=1 => 0,
            _ => palettes.div_ceil(2),
        };
        let map_size = match has_map {
            true => 2 * columns * rows,
            false => (columns * rows * map_bits).div_ceil(8),
        };
        let map = map.get(..map_size).ok_or(Error::UnexpectedEnd)?;

        let size = (8 * columns, 8 * rows);
        let mut canvas = Canvas::new(size.0, size.1);
        for place in 0..columns * rows {
            let (mut tile, mut across, mut down) = (place, 0, 0);
            let palette;
            if has_map {
                let entry = u16::from_be_bytes([map[2 * place], map[2 * place + 1]]);
                tile = usize::from(entry & 511).clamp(1, count) - 1;
                // Turned around.
                across = usize::from(entry >> 11 & 1) * 7;
                down = usize::from(entry >> 12 & 1) * 7;
                palette = u32::from(entry >> 13 & 3);
            } else {
                let bit = |at: usize| u32::from(map[at / 8] >> (7 - at % 8) & 1);
                let bits = place * map_bits..(place + 1) * map_bits;
                palette = bits.fold(0, |palette, at| palette << 1 | bit(at));
            }
            let (x, y) = (8 * (place % columns), 8 * (place / columns));
            let tile = &tiles[32 * tile..][..32];
            for row in 0..8 {
                let from = row ^ down;
                let swap = usize::from(is_swapped) & from;
                let pixels = &mut canvas.row(y + row)[x..x + 8];
                for (column, pixel) in pixels.iter_mut().enumerate() {
                    let at = column ^ across ^ swap & 1;
                    let pair = tile[4 * from + at / 2];
                    let number = pair >> (4 * (1 - at % 2)) & 15;
                    *pixel = 16 * palette + u32::from(number);
                }
            }
        }
        Ok((canvas, size))
    }
}

/// Reads 16 colors with 3 bits each for red, green and blue, one bit of all colors after the
/// other.
fn read_palette(data: &[u8; 18]) -> [[u8; 3]; 16] {
    let mut colors = [[0; 3]; 16];
    for (number, words) in data.as_chunks::<6>().0.iter().enumerate() {
        for (bit, word) in words.as_chunks().0.iter().enumerate() {
            let word = u16::from_be_bytes(*word);
            for (at, color) in colors.iter_mut().enumerate() {
                color[number] |= ((word >> at & 1) as u8) << (5 + bit);
            }
        }
    }
    colors.map(|color| color.map(|value| value | value >> 3))
}

/// Unpacks pairs of bytes, and copies of some that came before. `bits` tells how many bits the
/// distance of a copy has, and `more` is added to the number of pairs.
fn unpack(data: &[u8], bits: u32, more: usize, to: &mut Vec<u8>) -> Result<()> {
    let start = to.len();
    let (pairs, rest) = data.as_chunks::<2>();
    let mut words = pairs.iter();
    loop {
        let flags = words.next().ok_or(Error::UnexpectedEnd)?;
        let flags = u16::from_be_bytes(*flags);
        for flag in (0..16).rev() {
            let pair = words.next().ok_or(Error::UnexpectedEnd)?;
            if flags >> flag & 1 == 0 {
                to.extend(pair);
            } else {
                let word = usize::from(u16::from_be_bytes(*pair));
                if word == 0 {
                    // All the rest is not packed.
                    to.extend(words.as_slice().as_flattened());
                    to.extend(rest);
                    return match to.len() > MOST {
                        true => Err(Error::Invalid("the size of packed data")),
                        false => Ok(()),
                    };
                }
                let distance = (word & ((1 << bits) - 1)).max(1);
                let count = 2 * ((word >> bits) + more);
                if distance > to.len() - start {
                    return Err(Error::Invalid("a copy from before the start"));
                }
                let from = to.len() - distance;
                (from..from + count).for_each(|at| to.push(to[at]));
            }
        }
        if to.len() > MOST {
            return Err(Error::Invalid("the size of packed data"));
        }
    }
}

impl Format for Sga {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (canvas, size) = self.read(data)?;
        let flags = (true, false);
        canvas.show(
            size,
            Pixels::Numbers,
            &self.palette,
            timestamp,
            flags,
            output,
        )
    }

    fn reset(&mut self) {
        *self = Sga::new();
    }
}
