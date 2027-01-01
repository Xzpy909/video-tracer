//! RoQ, the videos of several games. Blocks come from the picture before, or from a
//! list of small blocks.

use std::sync::Arc;

use super::Bytes;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

// What the chunks are.
const LISTS: u16 = 0x1002;
const PICTURE: u16 = 0x1011;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// Blocks of 2x2 samples: four of luma, then Cb and Cr.
    small: [[u8; 6]; 256],
    /// Blocks of 4x4 samples, with the numbers of four small ones.
    large: [[u8; 4]; 256],
    /// The last picture, and the one before.
    last: [Option<Arc<Picture<u8>>>; 2],
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            small: [[0; 6]; 256],
            large: [[0; 4]; 256],
            last: [None, None],
            is_damaged: false,
        }
    }
}

/// How to make a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// It stays as it was two pictures ago.
    Stay,
    /// It is somewhere else in the last picture.
    Move,
    /// It is in the list.
    List,
    /// It has four parts.
    Split,
}

struct Reader<'a> {
    bytes: Bytes<'a>,
    /// The ways for the next blocks, two bits for each.
    ways: u16,
    left: u32,
    /// What all vectors have in common, across and down.
    vector: [i32; 2],
    is_damaged: bool,
}

impl Reader<'_> {
    fn way(&mut self) -> Result<Way> {
        if self.left == 0 {
            self.ways = self.bytes.small_word()?;
            self.left = 8;
        }
        self.left -= 1;
        Ok([Way::Stay, Way::Move, Way::List, Way::Split]
            [usize::from(self.ways >> (2 * self.left) & 3)])
    }

    /// Copies a block from the last picture.
    fn copy(
        &mut self,
        picture: &mut Picture<u8>,
        last: Option<&Picture<u8>>,
        (x, y): (usize, usize),
        size: usize,
    ) -> Result<()> {
        let vector = self.bytes.byte()?;
        let left = x as i32 + 8 - i32::from(vector >> 4) - self.vector[0];
        let top = y as i32 + 8 - i32::from(vector & 15) - self.vector[1];
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let is_inside = |at: i32, size_of_all: usize| at >= 0 && at as usize + size <= size_of_all;
        let (Some(last), true, true) = (last, is_inside(left, width), is_inside(top, height))
        else {
            self.is_damaged = true;
            return Ok(());
        };
        for (plane, last) in picture.planes.iter_mut().zip(&last.planes) {
            for row in 0..size {
                let from = (top as usize + row) * width + left as usize;
                let to = (y + row) * width + x;
                plane.samples[to..][..size].copy_from_slice(&last.samples[from..][..size]);
            }
        }
        Ok(())
    }
}

impl Decoder {
    /// Writes a small block. Each of its samples is as large as `scale` in both directions.
    fn put(&self, picture: &mut Picture<u8>, (x, y): (usize, usize), number: u8, scale: usize) {
        let [luma @ .., cb, cr] = self.small[usize::from(number)];
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let rows = plane
                .samples
                .chunks_mut(plane.width)
                .skip(y)
                .take(2 * scale);
            for (row, samples) in rows.enumerate() {
                for (column, sample) in samples[x..][..2 * scale].iter_mut().enumerate() {
                    *sample = match index {
                        0 => luma[row / scale * 2 + column / scale],
                        1 => cb,
                        _ => cr,
                    };
                }
            }
        }
    }

    /// Writes four blocks with these numbers next to each other.
    fn put_four(
        &self,
        picture: &mut Picture<u8>,
        (x, y): (usize, usize),
        numbers: [u8; 4],
        scale: usize,
    ) {
        for (index, number) in numbers.into_iter().enumerate() {
            let place = (x + index % 2 * 2 * scale, y + index / 2 * 2 * scale);
            self.put(picture, place, number, scale);
        }
    }

    fn read_lists(&mut self, mut bytes: Bytes, [large, small]: [u8; 2]) -> Result<()> {
        let small = if small == 0 { 256 } else { small.into() };
        for block in &mut self.small[..small] {
            *block = bytes.array()?;
        }
        let large = match large {
            0 if !bytes.0.is_empty() => 256,
            _ => large.into(),
        };
        for block in &mut self.large[..large] {
            *block = bytes.array()?;
        }
        Ok(())
    }

    /// Draws all blocks. Some can be missing at the end, and then they stay.
    fn draw(&self, reader: &mut Reader, picture: &mut Picture<u8>) -> Result<()> {
        let last = self.last[0].as_deref();
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        for index in 0..width * height / 64 {
            let (group, part) = (index / 4, index % 4);
            let x = group % (width / 16) * 16 + part % 2 * 8;
            let y = group / (width / 16) * 16 + part / 2 * 8;
            if reader.bytes.0.is_empty() {
                return Ok(());
            }
            match reader.way()? {
                Way::Stay => {}
                Way::Move => reader.copy(picture, last, (x, y), 8)?,
                Way::List => {
                    let numbers = self.large[usize::from(reader.bytes.byte()?)];
                    self.put_four(picture, (x, y), numbers, 2);
                }
                Way::Split => {
                    for part in 0..4 {
                        if reader.bytes.0.is_empty() {
                            return Ok(());
                        }
                        let place = (x + part % 2 * 4, y + part / 2 * 4);
                        match reader.way()? {
                            Way::Stay => {}
                            Way::Move => reader.copy(picture, last, place, 4)?,
                            Way::List => {
                                let numbers = self.large[usize::from(reader.bytes.byte()?)];
                                self.put_four(picture, place, numbers, 1);
                            }
                            Way::Split => {
                                let numbers = reader.bytes.array()?;
                                self.put_four(picture, place, numbers, 1);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        if width % 16 != 0 || height % 16 != 0 {
            return Err(Error::Unsupported("a size that is not a multiple of 16"));
        }
        if data.is_empty() {
            return Ok(());
        }
        let mut bytes = Bytes(data);
        let mut reader = loop {
            let kind = bytes.small_word()?;
            let size = u32::from_le_bytes(bytes.array()?) as usize;
            let extra = bytes.array::<2>()?;
            let chunk = Bytes(bytes.take(size.min(bytes.0.len()))?);
            match kind {
                LISTS => self.read_lists(chunk, extra)?,
                PICTURE => {
                    let [down, across] = extra.map(|part| i32::from(part as i8));
                    break Reader {
                        bytes: chunk,
                        ways: 0,
                        left: 0,
                        vector: [across, down],
                        is_damaged: false,
                    };
                }
                _ => {}
            }
        };
        let [last, older] = &self.last;
        let mut picture = match older.as_ref().or(last.as_ref()) {
            Some(older) => Picture::clone(older),
            None => {
                let mut picture = Picture::new(width, height, ChromaFormat::Yuv444, 3, 128)?;
                picture.planes[0].samples.fill(0);
                picture
            }
        };
        let result = self.draw(&mut reader, &mut picture);
        self.is_damaged |= result.is_err() || reader.is_damaged;
        let picture = Arc::new(picture);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.color = Color {
            full_range: Some(true),
            ..Color::default()
        };
        info.is_key = self.last[0].is_none();
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(picture.clone());
        output.show(Frame { samples, info });
        self.last.swap(0, 1);
        self.last[0] = Some(picture);
        result
    }

    fn reset(&mut self) {
        self.last = [None, None];
        self.is_damaged = false;
    }
}
