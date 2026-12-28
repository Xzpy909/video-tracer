//! Cinepak, which AVI and MOV files of the 1990s often have, and games for some consoles.
//!
//! A picture consists of strips. Each has two codebooks, with 256 blocks of 2x2 pixels in
//! each. A block of 4x4 pixels is one of them at twice the size, or four at the usual size,
//! or it stays as it was.

#[cfg(test)]
mod random;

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

/// No encoder writes more strips.
const MOST_STRIPS: usize = 32;

/// Four pixels, from left to right and from top to bottom, in each of the planes: green,
/// blue and red.
type Block = [[u8; 4]; 3];

/// The two codebooks of a strip.
#[derive(Clone)]
struct Codebooks {
    /// For blocks that consist of four others.
    small: [Block; 256],
    /// For blocks that are shown at twice their size.
    large: [Block; 256],
}

/// Takes bytes from the front of some data.
fn split<'a>(data: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (first, rest) = data.split_at_checked(count).ok_or(Error::UnexpectedEnd)?;
    *data = rest;
    Ok(first)
}

/// The same, but takes what there is if that is less.
fn split_most<'a>(data: &mut &'a [u8], count: usize) -> &'a [u8] {
    let (first, rest) = data.split_at(count.min(data.len()));
    *data = rest;
    first
}

fn number(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |number, &byte| number << 8 | usize::from(byte))
}

/// Flags in groups of 32, which are between the other data where they are needed.
#[derive(Default)]
struct Flags {
    bits: u32,
    left: u32,
}

impl Flags {
    fn next(&mut self, data: &mut &[u8]) -> Result<bool> {
        if self.left == 0 {
            self.bits = number(split(data, 4)?) as u32;
            self.left = 32;
        }
        self.left -= 1;
        Ok(self.bits >> self.left & 1 > 0)
    }
}

/// Reads new blocks for a codebook. If there are fewer than 256, the others stay.
fn read_codebook(book: &mut [Block; 256], kind: u8, mut data: &[u8]) {
    let is_partial = kind & 1 > 0;
    let has_color = kind & 4 == 0;
    let mut flags = Flags::default();
    for block in book {
        if is_partial {
            match flags.next(&mut data) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) => return,
            }
        }
        let Ok(bytes) = split(&mut data, if has_color { 6 } else { 4 }) else {
            return;
        };
        let luma = [bytes[0], bytes[1], bytes[2], bytes[3]];
        *block = [luma; 3];
        if has_color {
            let [u, v] = [bytes[4], bytes[5]].map(|byte| i32::from(byte as i8));
            for (samples, change) in block.iter_mut().zip([-(u / 2) - v, 2 * u, 2 * v]) {
                *samples = luma.map(|y| (i32::from(y) + change).clamp(0, 255) as u8);
            }
        }
    }
}

/// The part of the picture that a strip covers.
struct Area {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

/// Reads the blocks of a strip, and changes the picture.
fn read_blocks(
    picture: &mut Picture<u8>,
    books: &Codebooks,
    area: &Area,
    kind: u8,
    mut data: &[u8],
) -> Result<()> {
    let can_skip = kind & 1 > 0;
    let has_small = kind & 2 == 0;
    let mut flags = Flags::default();
    for y in (area.top..area.bottom).step_by(4) {
        for x in (area.left..area.right).step_by(4) {
            if can_skip && !flags.next(&mut data)? {
                continue;
            }
            let is_small = has_small && flags.next(&mut data)?;
            let (book, numbers) = match is_small {
                true => {
                    let numbers = split(&mut data, 4)?;
                    (
                        &books.small,
                        [numbers[0], numbers[1], numbers[2], numbers[3]],
                    )
                }
                false => (&books.large, [split(&mut data, 1)?[0]; 4]),
            };
            let quarters = numbers.map(|number| &book[usize::from(number)]);
            // With a palette there is only one plane, which gets what would be red.
            let first = 3 - picture.planes.len().min(3);
            for (plane, color) in picture.planes.iter_mut().zip(first..) {
                for row in 0..4 {
                    let start = (y + row) * plane.width + x;
                    let end = (start + 4).min((y + row + 1) * plane.width);
                    let Some(samples) = plane.samples.get_mut(start..end) else {
                        break;
                    };
                    for (column, sample) in samples.iter_mut().enumerate() {
                        let quarter = row / 2 * 2 + column / 2;
                        let place = match is_small {
                            true => row % 2 * 2 + column % 2,
                            false => quarter,
                        };
                        *sample = quarters[quarter][color][place];
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    has_palette: bool,
    /// Green, blue and red for each number.
    palette: Option<Box<[[u8; 3]; 256]>>,
    /// Those of every strip, which stay for the next frame.
    books: Vec<Codebooks>,
    /// The last picture. With a palette it has the numbers of the colors.
    picture: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
    /// How many bytes there are between the header and the first strip. The files of games
    /// for the Sega Saturn have some there.
    gap: Option<usize>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Finds out about the gap, which is only possible if the container has the data as it
    /// is in the first packet.
    fn gap(&mut self, data: &[u8], size: usize) -> usize {
        *self.gap.get_or_insert_with(|| {
            if size == 0 || data.len().is_multiple_of(size) {
                0
            } else if data[10..].starts_with(&[0xfe, 0, 0, 6, 0, 0]) {
                6
            } else {
                2
            }
        })
    }

    /// Decodes all strips.
    fn read_strips(
        &mut self,
        picture: &mut Picture<u8>,
        mut data: &[u8],
        strips: usize,
        keeps_books: bool,
    ) -> Result<()> {
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let mut top = 0;
        for index in 0..strips.min(MOST_STRIPS) {
            let header = split(&mut data, 12)?;
            let [y, x, bottom, right] = [4, 6, 8, 10].map(|at| number(&header[at..at + 2]));
            // Without a place, it comes after the last one.
            let area = Area {
                left: x,
                top: if y == 0 { top } else { y },
                right,
                bottom: if y == 0 { top + bottom } else { bottom },
            };
            top = area.bottom;
            let size = number(&header[1..4]).checked_sub(12);
            let size = size.ok_or(Error::Invalid("the size of a strip"))?;
            let mut strip = split_most(&mut data, size);
            if index == self.books.len() {
                let empty = [[[0; 4]; 3]; 256];
                self.books.push(Codebooks {
                    small: empty,
                    large: empty,
                });
            }
            if index > 0 && !keeps_books {
                self.books[index] = self.books[index - 1].clone();
            }
            if area.right > width
                || area.bottom > height
                || area.left >= area.right
                || area.top >= area.bottom
            {
                return Err(Error::Invalid("the place of a strip"));
            }
            let books = &mut self.books[index];
            loop {
                // What comes after the blocks does not matter.
                let header = split(&mut strip, 4)?;
                let size = number(&header[1..]).checked_sub(4);
                let size = size.ok_or(Error::Invalid("the size of a chunk"))?;
                let chunk = split_most(&mut strip, size);
                match header[0] {
                    kind @ (0x20 | 0x21 | 0x24 | 0x25) => {
                        read_codebook(&mut books.small, kind, chunk);
                    }
                    kind @ (0x22 | 0x23 | 0x26 | 0x27) => {
                        read_codebook(&mut books.large, kind, chunk);
                    }
                    kind @ 0x30..=0x32 => {
                        read_blocks(picture, books, &area, kind, chunk)?;
                        break;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Replaces the numbers of colors with the colors.
    fn colors(&self, picture: Arc<Picture<u8>>) -> Result<Arc<Picture<u8>>> {
        let Some(palette) = &self.palette else {
            return Ok(picture);
        };
        if !self.has_palette {
            return Ok(picture);
        }
        let numbers = &picture.planes[0];
        let (width, height) = (numbers.width, numbers.height);
        let mut colors = Picture::new(width, height, ChromaFormat::Yuv444, 3, 0)?;
        for (index, plane) in colors.planes.iter_mut().enumerate() {
            for (sample, &number) in plane.samples.iter_mut().zip(&numbers.samples) {
                *sample = palette[usize::from(number)][index];
            }
        }
        Ok(Arc::new(colors))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.has_palette = bits == 8;
        self.reset();
    }

    /// Takes the palette. Other videos have nothing here.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let mut palette = Box::new([[0; 3]; 256]);
        for (color, &[blue, green, red, _]) in palette.iter_mut().zip(config.as_chunks().0) {
            *color = [green, blue, red];
        }
        self.palette = (config.len() >= 4).then_some(palette);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let header = data.get(..10).ok_or(Error::UnexpectedEnd)?;
        let strips = number(&header[8..]);
        if strips == 0 {
            // Nothing changes.
            return Ok(());
        }
        if self.has_palette && self.palette.is_none() {
            return Err(Error::Missing("the palette"));
        }
        let own_size = (number(&header[4..6]), number(&header[6..8]));
        let (width, height) = self.size.unwrap_or(own_size);
        check_size(width, height)?;
        let size = number(&header[1..4]);
        let gap = self.gap(data, size);
        let strips_data = data.get(10 + gap..).unwrap_or_default();
        // FFmpeg shows nothing either if so little is right.
        let first = strips_data.get(..12).ok_or(Error::UnexpectedEnd)?;
        if !(12..=size).contains(&number(&first[1..4])) {
            return Err(Error::Invalid("the size of the first strip"));
        }

        let (whole_width, whole_height) = (width.next_multiple_of(4), height.next_multiple_of(4));
        // The other strips of a key frame can say something else.
        let is_key = first[0] == 0x10;
        let mut picture = match self.picture.take() {
            Some(picture)
                if (picture.planes[0].width, picture.planes[0].height)
                    == (whole_width, whole_height) =>
            {
                picture
            }
            _ if !is_key => return Err(Error::Missing("the frame before")),
            _ => {
                let (chroma, planes) = match self.has_palette {
                    true => (ChromaFormat::Gray, 1),
                    false => (ChromaFormat::Yuv444, 3),
                };
                Arc::new(Picture::new(whole_width, whole_height, chroma, planes, 0)?)
            }
        };
        let keeps_books = header[0] & 1 > 0;
        let changed = Arc::make_mut(&mut picture);
        let result = self.read_strips(changed, strips_data, strips, keeps_books);
        self.picture = Some(picture.clone());
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;

        let mut info = FrameInfo::new(width, height, timestamp);
        info.color = Color {
            matrix: 0,
            full_range: Some(true),
            ..Color::default()
        };
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(self.colors(picture)?);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.books.clear();
        self.picture = None;
        self.is_damaged = false;
    }
}
