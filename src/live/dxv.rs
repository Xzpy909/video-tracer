//! Resolume DXV, with all of its versions. They pack textures in several ways.

use std::sync::Arc;

use super::dxv_planes::{read_pair, read_single};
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

const TOO_FAR: Error = Error::Invalid("a repetition starts too early");

/// Takes two bits at a time out of numbers that are between the other data.
#[derive(Default)]
struct Choices {
    bits: u32,
    left: u32,
}

impl Choices {
    fn next(&mut self, data: &mut Numbers) -> Result<u32> {
        if self.left == 0 {
            self.bits = data.long()?;
            self.left = 16;
        }
        let choice = self.bits & 3;
        self.bits >>= 2;
        self.left -= 1;
        Ok(choice)
    }

    /// Reads how far back to repeat something, in steps of a block. `None` stands for new data.
    fn distance(&mut self, data: &mut Numbers, block: usize) -> Result<Option<usize>> {
        Ok(Some(match self.next(data)? {
            0 => return Ok(None),
            1 => block,
            2 => block * (usize::from(data.byte()?) + 2),
            _ => block * (usize::from(data.word()?) + 0x102),
        }))
    }
}

/// A texture that is being unpacked. It is made of numbers with four bytes.
struct Texture {
    words: Vec<u32>,
    size: usize,
}

impl Texture {
    /// How many numbers are missing.
    fn left(&self) -> usize {
        self.size - self.words.len()
    }

    fn repeat(&mut self, distance: usize, count: usize) -> Result<()> {
        for _ in 0..count.min(self.left()) {
            let at = self.words.len().checked_sub(distance).ok_or(TOO_FAR)?;
            self.words.push(self.words[at]);
        }
        Ok(())
    }

    fn add(&mut self, data: &mut Numbers, count: usize) -> Result<()> {
        for _ in 0..count.min(self.left()) {
            self.words.push(data.long()?);
        }
        Ok(())
    }

    /// Adds two numbers, either both from the same place or each from its own. `block` is how many
    /// numbers a block has.
    fn add_pair(&mut self, data: &mut Numbers, choices: &mut Choices, block: usize) -> Result<()> {
        if let Some(distance) = choices.distance(data, block)? {
            return self.repeat(distance, 2);
        }
        for _ in 0..2 {
            match choices.distance(data, block)? {
                Some(distance) => self.repeat(distance, 1)?,
                None => self.add(data, 1)?,
            }
        }
        Ok(())
    }

    fn read_colors(&mut self, data: &mut Numbers) -> Result<()> {
        self.add(data, 2)?;
        let mut choices = Choices::default();
        while self.left() > 0 {
            self.add_pair(data, &mut choices, 2)?;
        }
        Ok(())
    }

    /// The same with transparency, which comes first in each block.
    fn read_transparent(&mut self, data: &mut Numbers) -> Result<()> {
        self.add(data, 4)?;
        let mut choices = Choices::default();
        // For how many blocks the transparency stays the same.
        let mut same = 0;
        while self.left() > 0 {
            if same > 0 {
                same -= 1;
                self.repeat(4, 2)?;
            } else {
                match choices.next(data)? {
                    0 => {
                        let blocks = data.length()? + 1;
                        self.repeat(4, blocks.saturating_mul(4))?;
                        continue;
                    }
                    1 => {
                        same = data.length()?;
                        self.repeat(4, 2)?;
                    }
                    2 => self.repeat(8 + 4 * usize::from(data.word()?), 2)?,
                    _ => self.add(data, 2)?,
                }
            }
            self.add_pair(data, &mut choices, 4)?;
        }
        Ok(())
    }
}

/// How a texture is packed.
enum Packed {
    Not,
    /// Like other data, which has nothing to do with textures.
    Simply,
    /// In a way that is different for each kind of texture.
    Specially,
}

/// What the picture consists of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Contents {
    Color,
    Multiplied,
    /// Luma and colors apart from each other.
    Planes,
    /// The same with transparency next to luma.
    TransparentPlanes,
}

/// Unpacks the textures for the picture. What is missing stays 0. Each size is the number of
/// blocks.
fn read_textures(
    data: &[u8],
    contents: Contents,
    packed: &Packed,
    sizes: [usize; 2],
) -> (Vec<Vec<u8>>, Result<()>) {
    let kinds: &[usize] = match contents {
        Contents::Color => &[8],
        Contents::Multiplied => &[16],
        Contents::Planes => &[8, 16],
        Contents::TransparentPlanes => &[16, 16],
    };
    let sizes: Vec<_> = kinds.iter().zip(sizes).map(|(a, b)| a * b).collect();
    let mut data = Numbers(data);
    let mut result = Ok(());
    let textures = sizes.iter().enumerate().map(|(index, &size)| {
        if result.is_err() {
            return vec![0; size];
        }
        let (mut texture, own) = match (packed, contents) {
            (Packed::Not, _) => {
                let (texture, rest) = data.0.split_at(size.min(data.0.len()));
                data.0 = rest;
                let is_short = texture.len() < size;
                let result = if is_short {
                    Err(Error::UnexpectedEnd)
                } else {
                    Ok(())
                };
                (texture.to_vec(), result)
            }
            (Packed::Simply, _) => unpack::lzf(data.0, size),
            (_, Contents::Color | Contents::Multiplied) => {
                let mut texture = Texture {
                    words: Vec::with_capacity(size / 4),
                    size: size / 4,
                };
                let result = match contents {
                    Contents::Color => texture.read_colors(&mut data),
                    _ => texture.read_transparent(&mut data),
                };
                let words = texture.words.iter();
                (words.flat_map(|word| word.to_le_bytes()).collect(), result)
            }
            (_, Contents::Planes) if index == 0 => read_single(&mut data, size),
            _ => read_pair(&mut data, size),
        };
        texture.resize(size, 0);
        result = own;
        texture
    });
    (textures.collect(), result)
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

        let mut data = Numbers(data);
        let start = data.array()?;
        let known = match &start {
            b"1TXD" => Some(Contents::Color),
            b"5TXD" => Some(Contents::Multiplied),
            b"6GCY" => Some(Contents::Planes),
            b"01GY" => Some(Contents::TransparentPlanes),
            _ => None,
        };
        let (contents, packed, size);
        if let Some(known) = known {
            contents = known;
            let [_, _, is_not_packed, _] = data.array()?;
            packed = match is_not_packed {
                0 => Packed::Specially,
                _ => Packed::Not,
            };
            size = data.long()?;
        } else {
            // The first versions only have a size and a byte that tells the rest.
            let [a, b, c, kind] = start;
            contents = match kind {
                _ if kind & 0x40 > 0 => Contents::Multiplied,
                _ if kind & 0x20 > 0 || kind & 15 == 2 => Contents::Color,
                _ => return Err(Error::Invalid("the kind of texture")),
            };
            packed = match kind & 0x80 {
                0 => Packed::Simply,
                _ => Packed::Not,
            };
            size = u32::from_le_bytes([a, b, c, 0]);
        }
        if size as usize != data.0.len() {
            return Err(Error::Invalid("the size of the texture"));
        }

        let has_planes = matches!(contents, Contents::Planes | Contents::TransparentPlanes);
        // With planes the colors are textures too, with half the size.
        let step = if has_planes { 8 } else { 4 };
        let (across, down) = (width.div_ceil(step), height.div_ceil(step));
        let blocks = across * down;
        let sizes = if has_planes {
            [4 * blocks, blocks]
        } else {
            [blocks, 0]
        };
        let (textures, result) = read_textures(data.0, contents, &packed, sizes);

        let chroma = match has_planes {
            true => ChromaFormat::Yuv420,
            false => ChromaFormat::Yuv444,
        };
        let count = match contents {
            Contents::Color | Contents::Planes => 3,
            _ => 4,
        };
        let mut picture = Picture::new(step * across, step * down, chroma, count, 0)?;
        let decoded: &[_] = match contents {
            Contents::Color => &[(0, Kind::Color, 0)],
            Contents::Multiplied => &[(0, Kind::Multiplied, 0)],
            Contents::Planes => &[
                (0, Kind::Single, 0),
                (1, Kind::First, 2),
                (1, Kind::Second, 1),
            ],
            Contents::TransparentPlanes => &[
                (0, Kind::First, 0),
                (0, Kind::Second, 3),
                (1, Kind::First, 2),
                (1, Kind::Second, 1),
            ],
        };
        for &(texture, kind, plane) in decoded {
            let planes = &mut picture.planes[plane..];
            texture::decode(self.threads, kind, &textures[texture], planes);
        }

        let mut info = FrameInfo::new(width, height, timestamp);
        info.color = Color {
            // Cb and Cr are really Cg and Co.
            matrix: if has_planes { 8 } else { 0 },
            full_range: Some(true),
            ..Color::default()
        };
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
