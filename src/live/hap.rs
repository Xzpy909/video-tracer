//! Hap. Its textures can be packed with Snappy, either as a whole or in several parts.

use std::sync::Arc;

use super::texture::{self, Kind};
use super::{Numbers, unpack};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

pub(crate) struct Decoder {
    threads: usize,
    size: Option<(usize, usize)>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
        }
    }
}

/// Takes a section with its type.
fn read_section<'a>(data: &mut Numbers<'a>) -> Result<(u8, &'a [u8])> {
    let [a, b, c, kind] = data.array()?;
    let size = match u32::from_le_bytes([a, b, c, 0]) {
        0 => data.long()?,
        size => size,
    };
    Ok((kind, data.take(size as usize)?))
}

const NOT_PACKED: u8 = 0xa;
const SNAPPY: u8 = 0xb;

/// Adds a part of the texture.
fn unpack(how: u8, data: &[u8], size: usize, output: &mut Vec<u8>) -> Result<()> {
    let most = size - output.len();
    match how {
        NOT_PACKED if data.len() > most => Err(Error::Invalid("the texture is too large")),
        NOT_PACKED => {
            output.extend(data);
            Ok(())
        }
        SNAPPY => unpack::snappy(data, most, output),
        _ => Err(Error::Invalid("the way in which a texture is packed")),
    }
}

/// Unpacks a texture with several parts.
fn read_parts(data: &[u8], size: usize, output: &mut Vec<u8>) -> Result<()> {
    let mut data = Numbers(data);
    let (kind, tables) = read_section(&mut data)?;
    if kind != 1 {
        return Err(Error::Invalid("the parts of the texture"));
    }
    let (mut ways, mut sizes, mut places) = (None, None, None);
    let mut tables = Numbers(tables);
    while !tables.0.is_empty() {
        let (kind, table) = read_section(&mut tables)?;
        let numbers = || {
            let numbers = table.as_chunks().0.iter();
            numbers.map(|&number| u32::from_le_bytes(number) as usize)
        };
        match kind {
            2 => ways = Some(table),
            3 => sizes = Some(numbers()),
            4 => places = Some(numbers()),
            _ => {}
        }
    }
    let (Some(ways), Some(sizes)) = (ways, sizes) else {
        return Err(Error::Missing("the tables with the parts of the texture"));
    };
    let count = places.as_ref().map_or(ways.len(), |places| places.len());
    if ways.len() != sizes.len() || ways.len() != count {
        return Err(Error::Invalid("the number of parts of the texture"));
    }
    let mut next = 0;
    for (&way, length) in ways.iter().zip(sizes) {
        // Without places the parts follow each other.
        let at = places.as_mut().map_or(Some(next), |places| places.next());
        let part = at.and_then(|at| data.0.get(at..)?.get(..length));
        unpack(way, part.ok_or(Error::UnexpectedEnd)?, size, output)?;
        next += length;
    }
    Ok(())
}

/// Unpacks a texture. What is missing stays 0.
fn read_texture(way: u8, data: &[u8], size: usize) -> (Vec<u8>, Result<()>) {
    let mut output = Vec::with_capacity(size);
    let mut result = match way {
        0xc => read_parts(data, size, &mut output),
        _ => unpack(way, data, size, &mut output),
    };
    if output.len() < size {
        output.resize(size, 0);
        result = result.and(Err(Error::UnexpectedEnd));
    }
    (output, result)
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        let (across, down) = (width.div_ceil(4), height.div_ceil(4));

        let mut data = Numbers(data);
        let mut textures = Vec::new();
        let (kind, section) = read_section(&mut data)?;
        if kind & 15 == 0xd {
            let mut sections = Numbers(section);
            while !sections.0.is_empty() {
                textures.push(read_section(&mut sections)?);
            }
        } else {
            textures.push((kind, section));
        }

        let (mut color, mut shades) = (None, None);
        for (kind, data) in textures {
            let (place, texture) = match kind & 15 {
                0x1 => (&mut shades, Kind::Single),
                0xb => (&mut color, Kind::Color),
                0xe => (&mut color, Kind::Transparent),
                0xf => (&mut color, Kind::Scaled),
                0x2 | 0x3 | 0xc => return Err(Error::Unsupported("this kind of texture")),
                _ => return Err(Error::Invalid("the kind of texture")),
            };
            *place = Some((texture, kind >> 4, data));
        }
        let (chroma, count) = match (&color, &shades) {
            (Some((Kind::Transparent, ..)), _) | (Some(_), Some(_)) => (ChromaFormat::Yuv444, 4),
            (Some(_), None) => (ChromaFormat::Yuv444, 3),
            (None, Some(_)) => (ChromaFormat::Gray, 1),
            (None, None) => return Err(Error::Missing("the texture")),
        };
        let mut picture = Picture::new(4 * across, 4 * down, chroma, count, 0)?;
        let mut result = Ok(());
        for (first, texture) in [(0, color), (count - 1, shades)] {
            let Some((kind, way, data)) = texture else {
                continue;
            };
            let (data, own) = read_texture(way, data, across * down * kind.size());
            texture::decode(self.threads, kind, &data, &mut picture.planes[first..]);
            result = result.and(own);
        }

        let mut info = FrameInfo::new(width, height, timestamp);
        if count > 1 {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        if count == 4 {
            info.alpha_depth = 8;
        }
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
