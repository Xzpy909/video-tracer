//! Westwood VQA. The picture is made of blocks with 4x4 or 4x2 pixels from a book, which changes
//! from time to time. Versions 1 and 2 have a palette, and version 3 has 15 bits per pixel,
//! as some files of version 2 do.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::{from_vga, show};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// The size of the header of the file.
const HEADER: usize = 42;

/// The most blocks in the book.
const MOST_BLOCKS: usize = 1 << 16;

/// The most bytes in the book.
const MOST: usize = MOST_BLOCKS * 4 * 4 * 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    version: u8,
    size: (usize, usize),
    /// The number of rows in a block.
    rows: usize,
    /// How many packets have a part of the next book.
    parts: u8,
    has_palette: bool,
}

#[derive(Default)]
pub(crate) struct Decoder {
    header: Option<Header>,
    state: Option<State>,
}

struct State {
    canvas: Canvas,
    palette: Box<Palette>,
    book: Vec<u8>,
    /// What has come of the next book.
    next: Vec<u8>,
    parts: u8,
    is_damaged: bool,
}

/// Unpacks data over the start of `out`. What was there before can be copied too. Returns how
/// many bytes are new.
fn unpack(data: &[u8], out: &mut [u8]) -> Result<usize> {
    let mut bytes = Bytes(data);
    // This byte says that all places are distances.
    let is_relative = data.first() == Some(&0);
    if is_relative {
        bytes.byte()?;
    }
    let mut at = 0;
    while !bytes.0.is_empty() {
        let code = bytes.byte()?;
        let (count, source) = match code {
            0x80 => break,
            0xfe => {
                let count = usize::from(bytes.small_word()?);
                let value = bytes.byte()?;
                let pixels = out[at..].get_mut(..count);
                let pixels = pixels.ok_or(Error::Invalid("too much unpacked data"))?;
                pixels.fill(value);
                at += count;
                continue;
            }
            0x81..0xc0 => {
                let count = usize::from(code & 0x3f);
                let pixels = out[at..].get_mut(..count);
                let pixels = pixels.ok_or(Error::Invalid("too much unpacked data"))?;
                pixels.copy_from_slice(bytes.take(count)?);
                at += count;
                continue;
            }
            0..0x80 => {
                let distance = usize::from(code & 15) << 8 | usize::from(bytes.byte()?);
                (usize::from(code >> 4) + 3, at.checked_sub(distance))
            }
            _ => {
                let count = match code {
                    0xff => usize::from(bytes.small_word()?),
                    _ => usize::from(code & 0x3f) + 3,
                };
                let place = usize::from(bytes.small_word()?);
                let place = match is_relative {
                    true => at.checked_sub(place),
                    false => Some(place),
                };
                (count, place)
            }
        };
        let source = source.ok_or(Error::Invalid("a copy from before the start"))?;
        if source.max(at) + count > out.len() {
            return Err(Error::Invalid("too much unpacked data"));
        }
        for step in 0..count {
            out[at + step] = out[source + step];
        }
        at += count;
    }
    Ok(at)
}

/// The names of chunks that are known.
const KINDS: [&[u8; 4]; 9] = [
    b"CBF0", b"CBFZ", b"CBP0", b"CBPZ", b"CPL0", b"CPLZ", b"VPTZ", b"VPTR", b"VPRZ",
];

/// Finds the last chunk of each kind.
fn find_chunks(data: &[u8]) -> [Option<&[u8]>; 9] {
    let mut chunks = [None; 9];
    let mut rest = data;
    while let Some((&[a, b, c, d, size @ ..], after)) = rest.split_first_chunk::<8>() {
        let size = u32::from_be_bytes(size) as usize;
        let data = &after[..size.min(after.len())];
        if let Some(kind) = KINDS.iter().position(|name| **name == [a, b, c, d]) {
            chunks[kind] = Some(data);
        }
        rest = after.get(size.saturating_add(size % 2)..).unwrap_or(&[]);
    }
    chunks
}

impl State {
    fn new(header: &Header) -> State {
        let mut book = vec![0; MOST];
        // The last 256 blocks that fit in the numbers have one color each.
        let (first, size) = match header.rows {
            4 => (0xff00, 16),
            _ => (0xf00, 8),
        };
        let blocks = book[first * size..].chunks_mut(size);
        (0..=255)
            .zip(blocks)
            .for_each(|(color, block)| block.fill(color));
        State {
            canvas: Canvas::new(header.size.0, header.size.1),
            palette: Box::new([[0; 3]; 256]),
            book,
            next: Vec::new(),
            parts: header.parts,
            is_damaged: false,
        }
    }

    /// Returns whether all of the picture is new.
    fn read(&mut self, data: &[u8], header: &Header) -> Result<bool> {
        let chunks = find_chunks(data);
        let [
            whole,
            whole_packed,
            part,
            part_packed,
            colors,
            colors_packed,
            ..,
        ] = chunks;
        let [.., numbers_packed, raw, packed] = chunks;
        if let Some(colors) = colors {
            for (color, &new) in self.palette.iter_mut().zip(colors.as_chunks().0) {
                *color = from_vga(new);
            }
        } else if let Some(packed) = colors_packed {
            let mut colors = [0; 768];
            let count = unpack(packed, &mut colors)?;
            for (color, &new) in self.palette.iter_mut().zip(colors[..count].as_chunks().0) {
                *color = from_vga(new);
            }
        }
        if let Some(packed) = whole_packed {
            unpack(packed, &mut self.book)?;
        } else if let Some(whole) = whole {
            let book = self.book.get_mut(..whole.len());
            book.ok_or(Error::Invalid("the size of the book"))?
                .copy_from_slice(whole);
        }
        let blocks = header.size.0 / 4 * (header.size.1 / header.rows);
        let mut numbers = vec![0; 2 * blocks];
        let is_new = if header.has_palette {
            let packed = numbers_packed.ok_or(Error::Missing("the numbers of the blocks"))?;
            let count = unpack(packed, &mut numbers)?;
            self.draw(&numbers, header);
            if count < numbers.len() {
                return Err(Error::UnexpectedEnd);
            }
            true
        } else {
            let data = match (raw, packed) {
                (Some(raw), _) => raw,
                (_, Some(packed)) => {
                    let count = unpack(packed, &mut numbers)?;
                    &numbers[..count]
                }
                _ => return Err(Error::Missing("the numbers of the blocks")),
            };
            self.draw_runs(data, header)?
        };
        // This picture still had the old book.
        if let Some(part) = part.or(part_packed) {
            if self.next.len() + part.len() > MOST {
                return Err(Error::Invalid("the size of the book"));
            }
            self.next.extend(part);
            self.parts = self.parts.saturating_sub(1);
            if self.parts == 0 {
                self.parts = header.parts;
                let next = std::mem::take(&mut self.next);
                match part_packed {
                    Some(_) => _ = unpack(&next, &mut self.book)?,
                    None => self.book[..next.len()].copy_from_slice(&next),
                }
            }
        }
        Ok(is_new)
    }

    /// Draws a picture with a palette, which has a number for each block.
    fn draw(&mut self, numbers: &[u8], header: &Header) {
        let count = numbers.len() / 2;
        let across = header.size.0 / 4;
        for at in 0..count {
            let [low, high] = match header.version {
                1 => [numbers[2 * at], numbers[2 * at + 1]],
                _ => [numbers[at], numbers[count + at]],
            };
            let number = usize::from(u16::from_le_bytes([low, high]));
            let size = 4 * header.rows;
            let (number, color) = match header.version {
                1 => (number >> 3, (high == 0xff).then_some(255 - low)),
                _ => (number, None),
            };
            let block = &self.book[number * size..][..size];
            for (row, pixels) in block.chunks(4).enumerate() {
                let (x, y) = (4 * (at % across), header.rows * (at / across) + row);
                let pairs = self.canvas.row(y)[x..x + 4].iter_mut().zip(pixels);
                pairs.for_each(|(pixel, &new)| *pixel = color.unwrap_or(new).into());
            }
        }
    }

    /// Draws a picture with 15 bits per pixel, which can skip blocks. Returns whether it has all of them.
    fn draw_runs(&mut self, data: &[u8], header: &Header) -> Result<bool> {
        let mut bytes = Bytes(data);
        let across = header.size.0 / 4;
        let mut is_new = true;
        for y in (0..header.size.1).step_by(header.rows) {
            let mut x = 0;
            while x < across {
                let code = usize::from(bytes.small_word()?);
                let low = code & 0x1fff;
                let (mut number, count) = match code >> 13 {
                    0 => {
                        is_new = false;
                        x += low;
                        continue;
                    }
                    kind @ 1..3 => (low & 0xff, (low >> 8 << 1) + 1 + kind),
                    3 | 4 => (low, 1),
                    5 | 6 => (low, bytes.byte()?.into()),
                    _ => return Err(Error::Invalid("a code for blocks")),
                };
                if count > across - x {
                    return Err(Error::Invalid("too many blocks in a row"));
                }
                for step in 0..count {
                    // All blocks of the second kind have their own number.
                    if code >> 13 == 2 && step > 0 {
                        number = bytes.byte()?.into();
                    }
                    let size = 8 * header.rows;
                    let block = &self.book[number * size..][..size];
                    for (row, pixels) in block.chunks(8).enumerate() {
                        let canvas = &mut self.canvas.row(y + row)[4 * x..4 * x + 4];
                        for (pixel, &new) in canvas.iter_mut().zip(pixels.as_chunks().0) {
                            *pixel = u16::from_le_bytes(new).into();
                        }
                    }
                    x += 1;
                }
            }
        }
        Ok(is_new)
    }
}

impl Format for Decoder {
    /// Takes the header of the file.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let header: &[u8; HEADER] = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        let word = |at: usize| usize::from(u16::from_le_bytes([header[at], header[at + 1]]));
        let new = Header {
            version: header[0],
            size: (word(6), word(8)),
            rows: header[11].into(),
            parts: header[13],
            has_palette: word(14) != 0,
        };
        check_size(new.size.0, new.size.1)?;
        if header[10] != 4 || ![2, 4].contains(&new.rows) {
            return Err(Error::Invalid("the size of the blocks"));
        }
        if !new.size.0.is_multiple_of(4) || !new.size.1.is_multiple_of(new.rows) {
            return Err(Error::Invalid("the size of the picture"));
        }
        if !(1..=3).contains(&new.version) || new.version == 3 && new.has_palette {
            return Err(Error::Unsupported("this version"));
        }
        self.header = Some(new);
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let header = self
            .header
            .ok_or(Error::Missing("the header of the file"))?;
        let state = self.state.get_or_insert_with(|| State::new(&header));
        let result = state.read(data, &header);
        let kind = match header.has_palette {
            true => Pixels::Numbers,
            false => Pixels::Bits15,
        };
        let look = (kind, &*state.palette);
        show(
            &state.canvas,
            look,
            result,
            &mut state.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.state = None;
    }
}
