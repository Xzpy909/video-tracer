//! Canopus Lossless. Samples are stored as the difference to the one before, with codes that
//! each picture brings along.

use super::{Lossless, Read, rgb, yuv};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{FieldOrder, FrameInfo, reduce};
use crate::picture::{ChromaFormat, Picture};
use crate::vlc::Vlc;

#[derive(Default)]
pub(crate) struct Canopus;

/// Takes the part about the shape of pixels, which comes first if there is one. Returns the rest.
pub(crate) fn read_info<'a>(data: &'a [u8], info: &mut FrameInfo) -> Result<&'a [u8]> {
    let Some(rest) = data.strip_prefix(b"INFO") else {
        return Ok(data);
    };
    let (length, rest) = rest.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
    let length = u32::from_le_bytes(*length) as usize;
    let (part, rest) = rest.split_at_checked(length).ok_or(Error::UnexpectedEnd)?;
    let number = |place: usize| {
        let bytes = part.get(place..)?.first_chunk()?;
        Some(u32::from_le_bytes(*bytes))
    };
    if let (Some(x @ 1..), Some(y @ 1..)) = (number(8), number(12)) {
        info.pixel_aspect = Some(reduce(x, y));
    }
    info.interlaced = match number(40) {
        Some(0) => Some(FieldOrder::TopFirst),
        Some(1) => Some(FieldOrder::BottomFirst),
        _ => None,
    };
    Ok(rest)
}

/// Codes with up to this many bits are allowed.
const LONGEST: u32 = 14;

/// Reads how many codes of each length there are, and what they stand for.
fn read_codes(bits: &mut BitReader) -> Result<Vlc> {
    let longest = bits.take(5);
    if longest > LONGEST {
        return Err(Error::Invalid("the codes are too long"));
    }
    let mut codes = Vec::new();
    let mut next = 0;
    for length in 1..=longest {
        for _ in 0..bits.take(9) {
            if next >> LONGEST > 0 {
                return Err(Error::Invalid("there are too many codes"));
            }
            let value = bits.take(8) as u16;
            codes.push((next >> (LONGEST - length), length as u8, value));
            next += 1 << (LONGEST - length);
        }
    }
    bits.check()?;
    Ok(Vlc::new(codes))
}

/// Reads rows that take turns between the planes. `codes` has the table for each plane, and
/// `order` tells which plane comes next.
fn read_rows(
    bits: &mut BitReader,
    picture: &mut Picture<u8>,
    codes: [&Vlc; 3],
    order: [usize; 3],
) -> Result<()> {
    let mut above = [0x80; 3];
    for y in 0..picture.planes[0].height {
        for (index, plane) in order.into_iter().enumerate() {
            let plane = &mut picture.planes[plane];
            let row = &mut plane.samples[y * plane.width..][..plane.width];
            let mut last: u8 = above[index];
            for sample in &mut *row {
                last = last.wrapping_add(codes[index].read(bits)? as u8);
                *sample = last;
            }
            above[index] = row[0];
            bits.check()?;
        }
    }
    Ok(())
}

/// Reads pixels with transparency. Where nothing can be seen, there is no color.
fn read_transparent(bits: &mut BitReader, picture: &mut Picture<u8>, codes: &[Vlc]) -> Result<()> {
    let width = picture.planes[0].width;
    let mut planes = picture.planes.iter_mut();
    let [green, blue, red, opacity] = [(); 4].map(|()| &mut planes.next().unwrap().samples[..]);
    let mut above = [0, 0x80, 0x80, 0x80];
    for start in (0..green.len()).step_by(width) {
        let mut last: [u8; 4] = above;
        for at in start..start + width {
            last[0] = last[0].wrapping_add(codes[0].read(bits)? as u8);
            if last[0] > 0 {
                for (last, codes) in last.iter_mut().zip(codes).skip(1) {
                    *last = last.wrapping_add(codes.read(bits)? as u8);
                }
                [opacity[at], red[at], green[at], blue[at]] = last;
            }
        }
        above[0] = opacity[start];
        if above[0] > 0 {
            above = [opacity[start], red[start], green[start], blue[start]];
        }
        bits.check()?;
    }
    Ok(())
}

impl Lossless for Canopus {
    fn read(&self, data: &[u8], size: (usize, usize), info: &mut FrameInfo) -> Result<Read> {
        let data = read_info(data, info)?;
        // Two bytes at a time are in the wrong order.
        let data: Vec<_> = data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&[first, second]| [second, first])
            .collect();
        let (width, height) = size;
        if 8 * data.len() < width * height {
            return Err(Error::UnexpectedEnd);
        }
        let bits = &mut BitReader::new(&data);
        let kind = bits.take(8);
        let has_blocks = bits.take(8) > 0;
        if kind == 0 {
            if has_blocks {
                return Err(Error::Unsupported("Canopus Lossless with blocks"));
            }
            let mut picture = yuv(size, ChromaFormat::Yuv422)?;
            let [luma, chroma] = [read_codes(bits)?, read_codes(bits)?];
            let codes = [&luma, &chroma, &chroma];
            let result = read_rows(bits, &mut picture, codes, [0, 1, 2]);
            return Ok((picture, result));
        }
        if kind > 3 {
            return Err(Error::Unsupported("this variant of Canopus Lossless"));
        }
        info.color = rgb();
        let planes = if kind == 3 { 4 } else { 3 };
        let codes = (0..planes).map(|_| read_codes(bits));
        let codes = codes.collect::<Result<Vec<_>>>()?;
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, planes, 0)?;
        let result = match &codes[..] {
            [red, green, blue] => read_rows(bits, &mut picture, [red, green, blue], [2, 0, 1]),
            _ => {
                info.alpha_depth = 8;
                read_transparent(bits, &mut picture, &codes)
            }
        };
        Ok((picture, result))
    }
}
