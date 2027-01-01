//! Mimic, which webcams in MSN Messenger used. A block can be like one in any of the last 15
//! pictures.

use std::collections::VecDeque;
use std::sync::Arc;

use super::{put, show, swap};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::idct::Block;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::vlc::Vlc;

/// The places of the coefficients, by rows. The last ones are not in the usual order.
#[rustfmt::skip]
const ORDER: [u8; 64] = [
    0, 8, 1, 2, 9, 16, 24, 17, 10, 3, 4, 11, 18, 25, 32, 40,
    33, 26, 19, 12, 5, 6, 13, 20, 27, 34, 41, 48, 56, 49, 42, 35,
    28, 21, 14, 7, 15, 22, 29, 36, 43, 50, 57, 58, 51, 44, 37, 30,
    23, 31, 38, 45, 52, 59, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// What each code stands for: in the lowest four bits how many zeros come first, and above them
/// how many bits the coefficient has. 0 is the end of a block.
#[rustfmt::skip]
const VALUES: [u8; 107] = [
    0x10, 0x20, 0x30, 0x00, 0x11, 0x40, 0x50, 0x12, 0x13, 0x21, 0x31, 0x60, 0x14, 0x15, 0x16, 0x22,
    0x41, 0x17, 0x18, 0x23, 0x24, 0x25, 0x32, 0x42, 0x51, 0x61, 0x70, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
    0x1e, 0x1f, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d, 0x2e, 0x33, 0x34, 0x35, 0x36, 0x37,
    0x38, 0x39, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b,
    0x4c, 0x4d, 0x4e, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x5b, 0x5c, 0x5d, 0x5e,
    0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x71, 0x72, 0x73,
    0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x7c, 0x7d, 0x7e,
];

/// How many codes there are of 2 bits, 3 bits and so on. From 9 bits on it is always
/// four of them, and three with 30 bits.
const COUNTS: [usize; 7] = [2, 1, 3, 2, 4, 4, 4];

/// All codes with their lengths and values.
pub(super) fn codes() -> impl Iterator<Item = (u32, u8, u16)> {
    let counts = COUNTS.into_iter().chain(std::iter::repeat(4));
    let lengths = (2u8..)
        .zip(counts)
        .flat_map(|(length, count)| std::iter::repeat_n(length, count));
    let (mut code, mut last) = (0u32, 2);
    VALUES.into_iter().zip(lengths).map(move |(value, length)| {
        code <<= length - last;
        last = length;
        code += 1;
        (code - 1, length, value.into())
    })
}

pub(crate) struct Mimic {
    codes: Vlc,
    /// Pictures as they are stored, with the last one first.
    pictures: VecDeque<Arc<Picture<u8>>>,
    is_damaged: bool,
}

/// What the header of a picture says.
struct Header {
    /// What the coefficients are multiplied with, for luma and for the other planes.
    scales: [i32; 2],
    /// How many coefficients a block can have.
    count: usize,
    is_key: bool,
}

impl Mimic {
    pub fn new() -> Mimic {
        Mimic {
            codes: Vlc::new(codes()),
            pictures: VecDeque::new(),
            is_damaged: false,
        }
    }

    fn read_block(&self, bits: &mut BitReader, count: usize, scale: i32) -> Result<Block> {
        let mut block = [0; 64];
        block[0] = (bits.take(8) << 3) as i16;
        let mut at = 1;
        while at < count {
            let value = self.codes.read(bits)?;
            if value == 0 {
                break;
            }
            at += usize::from(value & 15);
            let place = *ORDER
                .get(at)
                .ok_or(Error::Invalid("too many coefficients"))?;
            let size = u32::from(value >> 4);
            let stored = bits.take(size);
            let value = (1 << size) - 1 - (stored >> 1) as i32;
            // The lowest bit is the sign.
            let value = if stored & 1 == 1 { value } else { -value };
            let value = match at {
                ..3 => 16 * value,
                _ => value * scale / 1001,
            };
            block[usize::from(place)] = value as i16;
            at += 1;
        }
        Ok(block)
    }

    /// Reads a block of a plane.
    fn read(
        &self,
        bits: &mut BitReader,
        header: &Header,
        plane: &mut Plane<u8>,
        index: usize,
        (x, y): (usize, usize),
    ) -> Result<()> {
        let is_chroma = index > 0;
        let mut from = 1;
        if header.is_key || bits.flag() == is_chroma {
            if header.is_key || is_chroma || !bits.flag() {
                let scale = header.scales[usize::from(is_chroma)];
                put(plane, (x, y), self.read_block(bits, header.count, scale)?);
                return Ok(());
            }
            from = bits.take(4) as usize;
        }
        let last = from.checked_sub(1).and_then(|from| self.pictures.get(from));
        let last = last.ok_or(Error::Missing("a picture before"))?;
        for y in y..y + 8 {
            let range = y * plane.width + x..y * plane.width + x + 8;
            plane.samples[range.clone()].copy_from_slice(&last.planes[index].samples[range]);
        }
        Ok(())
    }

    /// The last row comes first, and Cr before Cb.
    fn turn(picture: &Picture<u8>, height: usize) -> Picture<u8> {
        let planes = [(0, height), (2, height / 2), (1, height / 2)];
        let planes = planes.map(|(index, height)| {
            let plane = &picture.planes[index];
            let rows = plane.samples.chunks_exact(plane.width).take(height);
            Plane {
                samples: rows.rev().flatten().copied().collect(),
                width: plane.width,
                height,
            }
        });
        Picture {
            chroma: picture.chroma,
            planes: planes.into(),
        }
    }
}

impl Format for Mimic {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (header, data) = data.split_at_checked(20).ok_or(Error::UnexpectedEnd)?;
        let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let size @ (width, height) = (usize::from(word(4)), usize::from(word(6)));
        if !matches!(size, (160, 120) | (320, 240)) {
            return Err(Error::Invalid("the size of a picture"));
        }
        let scale = |least| 4 * (10000 - i32::from(word(2))).clamp(least, 10000);
        let header = Header {
            scales: [scale(2000), scale(1000)],
            count: header[16].into(),
            is_key: header[12..16] == [0; 4],
        };
        // There is a whole block at the end of Cb and Cr.
        let mut picture = Picture::new(
            width,
            height.next_multiple_of(16),
            ChromaFormat::Yuv420,
            3,
            0,
        )?;
        match self.pictures.front() {
            None if !header.is_key => return Err(Error::Missing("the picture before")),
            Some(last) if last.planes[0].width != width => {
                if !header.is_key {
                    return Err(Error::Invalid("the size changes without a key frame"));
                }
                self.pictures.clear();
            }
            Some(last) if !header.is_key => picture = (**last).clone(),
            _ => {}
        }
        let data = swap(data);
        let bits = &mut BitReader::new(&data);
        let mut result = Ok(());
        'planes: for (index, plane) in picture.planes.iter_mut().enumerate() {
            let shift = index.min(1);
            for y in (0..height >> shift).step_by(8) {
                for x in (0..width >> shift).step_by(8) {
                    result = self.read(bits, &header, plane, index, (x, y));
                    if result.is_err() {
                        break 'planes;
                    }
                }
            }
        }
        let result = result.and(bits.check());
        self.is_damaged = result.is_err() || self.is_damaged && !header.is_key;
        let flags = (header.is_key, self.is_damaged);
        show(
            Arc::new(Mimic::turn(&picture, height)),
            size,
            timestamp,
            flags,
            output,
        );
        self.pictures.push_front(Arc::new(picture));
        self.pictures.truncate(15);
        result
    }

    fn reset(&mut self) {
        self.pictures.clear();
        self.is_damaged = false;
    }
}
