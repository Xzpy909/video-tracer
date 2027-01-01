//! The headers in front of the video.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{Color, reduce};
use crate::picture::{ChromaFormat, check_size};
use crate::vlc::Vlc;

use super::{vp3, vp4};

/// What the first header says. VP3 does not have it, so this comes from the container there.
#[derive(Debug, Clone)]
pub struct Info {
    /// The size of all that is coded.
    pub coded_width: usize,
    pub coded_height: usize,
    pub width: usize,
    pub height: usize,
    /// Where the visible part starts.
    pub left: usize,
    pub top: usize,
    pub chroma: ChromaFormat,
    pub pixel_aspect: Option<(u32, u32)>,
    pub color: Color,
    pub is_vp3: bool,
    pub is_vp4: bool,
}

impl Info {
    /// Reads the header after its name.
    pub fn new(data: &[u8]) -> Result<Info> {
        let mut bits = BitReader::new(data);
        let version = [0; 3].map(|_| bits.take(8));
        if version[0] != 3 || version[1] != 2 {
            return Err(Error::Unsupported("another version of Theora"));
        }
        let [coded_width, coded_height] = [0; 2].map(|_| 16 * bits.take(16) as usize);
        let [width, height] = [0; 2].map(|_| bits.take(24) as usize);
        let [left, bottom] = [0; 2].map(|_| bits.take(8) as usize);
        bits.skip(64); // the frame rate
        let aspect = [0; 2].map(|_| bits.take(24));
        let color = bits.take(8);
        bits.skip(24 + 6 + 5); // bit rate, quality and the distance of key frames
        let chroma = match bits.take(2) {
            0 => ChromaFormat::Yuv420,
            2 => ChromaFormat::Yuv422,
            3 => ChromaFormat::Yuv444,
            _ => return Err(Error::Invalid("the kind of chroma")),
        };
        bits.check()?;
        check_size(coded_width, coded_height)?;
        check_size(width, height)?;
        // Rows are counted from the bottom.
        let top = coded_height.checked_sub(height + bottom);
        let (Some(top), true) = (top, left + width <= coded_width) else {
            return Err(Error::Invalid("the visible part of the picture"));
        };
        Ok(Info {
            coded_width,
            coded_height,
            width,
            height,
            left,
            top,
            chroma,
            pixel_aspect: match aspect {
                [0, _] | [_, 0] => None,
                [x, y] => Some(reduce(x, y)),
            },
            // The primaries of both kinds of television, with the rest the same.
            color: match color {
                1 | 2 => Color {
                    primaries: 3 + color as u8,
                    transfer: 1,
                    matrix: 5,
                    full_range: Some(false),
                },
                _ => Color::default(),
            },
            is_vp3: false,
            is_vp4: false,
        })
    }

    /// VP3 or VP4 with this visible size. What is not visible is at the bottom and on the right.
    pub fn for_vp3(width: usize, height: usize, is_vp4: bool) -> Result<Info> {
        check_size(width, height)?;
        let [coded_width, coded_height] = [width, height].map(|size| size.next_multiple_of(16));
        check_size(coded_width, coded_height)?;
        Ok(Info {
            coded_width,
            coded_height,
            width,
            height,
            left: 0,
            top: 0,
            chroma: ChromaFormat::Yuv420,
            pixel_aspect: None,
            color: Color::default(),
            is_vp3: true,
            is_vp4,
        })
    }
}

/// The codes for one kind of coefficients.
#[derive(Debug)]
pub enum Codes {
    /// There is only one token, which takes no bits.
    Same(u16),
    Table(Vlc),
}

impl Codes {
    fn new(bits: &mut BitReader) -> Result<Codes> {
        let mut codes = Vec::new();
        read_tree(bits, 0, 0, &mut codes)?;
        Ok(match codes[..] {
            [(_, 0, token)] => Codes::Same(token),
            _ => Codes::Table(Vlc::new(codes)),
        })
    }

    /// Takes the tokens and the lengths of their codes, in the order of the codes.
    pub fn from_lengths(tokens: &[(u8, u8)]) -> Codes {
        let mut next = 0u64;
        Codes::Table(Vlc::new(tokens.iter().map(|&(token, length)| {
            let code = next >> (32 - length);
            next += 1 << (32 - length);
            (code as u32, length, token.into())
        })))
    }

    #[inline(always)]
    pub fn read(&self, bits: &mut BitReader) -> Result<u16> {
        match self {
            Codes::Same(token) => Ok(*token),
            Codes::Table(codes) => codes.read(bits),
        }
    }
}

/// Reads a tree of codes: 1 and a token, or 0 and two other trees.
fn read_tree(
    bits: &mut BitReader,
    code: u32,
    length: u8,
    codes: &mut Vec<(u32, u8, u16)>,
) -> Result<()> {
    if bits.flag() {
        if codes.len() == 32 {
            return Err(Error::Invalid("too many codes"));
        }
        codes.push((code, length, bits.take(5) as u16));
        return Ok(());
    }
    if length == 32 {
        return Err(Error::Invalid("a code is too long"));
    }
    for bit in 0..2 {
        read_tree(bits, code << 1 | bit, length + 1, codes)?;
    }
    Ok(())
}

/// What coefficients are multiplied with: for blocks without and with prediction, and for
/// each plane. They are in the order of the rows, not in that of the zigzag.
pub type Factors = [[[i16; 64]; 3]; 2];

/// What the third header says.
#[derive(Debug)]
pub struct Tables {
    /// How strong the filter between blocks is for each quality.
    pub limits: [u8; 64],
    /// For each quality.
    pub factors: Vec<Factors>,
    /// 16 for the first coefficients, and then 16 for each of four groups of others.
    pub codes: Vec<Codes>,
}

/// The matrices for some qualities, and how far each is from the next one.
#[derive(Debug, Clone, Default)]
struct Ranges {
    sizes: Vec<usize>,
    /// One more than there are sizes.
    matrices: Vec<usize>,
}

impl Tables {
    /// Reads the header after its name.
    pub fn new(data: &[u8]) -> Result<Tables> {
        Tables::read(data, 62).or_else(|error| {
            // An early encoder had one more bit in some places. FFmpeg expects that too.
            Tables::read(data, 63).map_err(|_| error)
        })
    }

    /// The numbers of qualities have as many bits as the largest one needs, which is
    /// `most_qualities` less those that came before.
    fn read(data: &[u8], most_qualities: usize) -> Result<Tables> {
        let mut bits = BitReader::new(data);
        let bits = &mut bits;
        let size = bits.take(3);
        let limits = [0; 64].map(|_| bits.take(size) as u8);
        let [ac_scales, dc_scales] = [0; 2].map(|_| {
            let size = bits.take(4) + 1;
            [0; 64].map(|_| bits.take(size))
        });
        let count = bits.take(9) as usize + 1;
        if count > 384 {
            return Err(Error::Invalid("the number of matrices"));
        }
        let matrices: Vec<_> = (0..count).map(|_| [0; 64].map(|_| bits.take(8))).collect();
        let mut ranges: Vec<Ranges> = Vec::with_capacity(6);
        for index in 0..6 {
            if index > 0 && !bits.flag() {
                // The same as for the last plane, or for this one without prediction.
                let from = if index >= 3 && bits.flag() { 3 } else { 1 };
                ranges.push(ranges[index - from].clone());
                continue;
            }
            ranges.push(Ranges::new(bits, count, most_qualities)?);
        }
        let mut codes = Vec::with_capacity(80);
        for _ in 0..80 {
            codes.push(Codes::new(bits)?);
        }
        bits.check()?;
        let scales = [ac_scales, dc_scales];
        Ok(Tables {
            limits,
            factors: Tables::factors(scales, &matrices, &ranges),
            codes,
        })
    }

    /// Those that VP3 always has.
    pub fn for_vp3() -> Tables {
        let ranges = [0, 1, 1, 2, 2, 2].map(|matrix| Ranges {
            sizes: vec![63],
            matrices: vec![matrix; 2],
        });
        let scales = [vp3::AC_SCALES, vp3::DC_SCALES];
        Tables {
            limits: vp3::LIMITS,
            factors: Tables::factors(scales, &vp3::MATRICES, &ranges),
            codes: vp3::CODES
                .iter()
                .map(|tokens| Codes::from_lengths(tokens))
                .collect(),
        }
    }

    /// Those that VP4 always has.
    pub fn for_vp4() -> Tables {
        let factors = (0..64).map(|quality| {
            [3, 6].map(|bias| {
                [0, 1, 1].map(|plane: usize| {
                    std::array::from_fn(|place| {
                        let value = vp4::MATRIX[place];
                        let factor = match place {
                            0 => {
                                let factor = vp4::DC_SCALES[plane][quality] * value / 100;
                                (4 * factor).clamp(16 * bias / 3, 4096)
                            }
                            _ => 4 * (vp4::AC_SCALES[quality] * (value - bias) / 100 + bias),
                        };
                        factor as i16
                    })
                })
            })
        });
        Tables {
            limits: vp4::LIMITS,
            factors: factors.collect(),
            codes: vp4::CODES
                .iter()
                .map(|tokens| Codes::from_lengths(tokens))
                .collect(),
        }
    }

    /// Finds what to multiply with for each quality. There are ranges for each plane, first
    /// without prediction and then with it.
    fn factors(
        [ac_scales, dc_scales]: [[u32; 64]; 2],
        matrices: &[[u32; 64]],
        ranges: &[Ranges],
    ) -> Vec<Factors> {
        let mut factors: Vec<Factors> = vec![[[[0; 64]; 3]; 2]; 64];
        for (quality, factors) in factors.iter_mut().enumerate() {
            for (index, ranges) in ranges.iter().enumerate() {
                let is_inter = index >= 3;
                let matrix = ranges.matrix(matrices, quality);
                let factors = &mut factors[usize::from(is_inter)][index % 3];
                for (place, (factor, value)) in factors.iter_mut().zip(matrix).enumerate() {
                    let (scale, least) = match place {
                        0 => (dc_scales[quality], 16),
                        _ => (ac_scales[quality], 8),
                    };
                    let least = least << u32::from(is_inter);
                    let value = u64::from(scale) * u64::from(value) / 100 * 4;
                    *factor = value.clamp(least, 4096) as i16;
                }
            }
        }
        factors
    }
}

impl Ranges {
    fn new(bits: &mut BitReader, count: usize, most_qualities: usize) -> Result<Ranges> {
        // As many bits as the largest number needs.
        let length = |most: usize| usize::BITS - most.leading_zeros();
        let mut ranges = Ranges::default();
        let mut quality = 0;
        loop {
            let matrix = bits.take(length(count - 1)) as usize;
            if matrix >= count {
                return Err(Error::Invalid("the number of a matrix"));
            }
            ranges.matrices.push(matrix);
            if quality == 63 {
                return Ok(ranges);
            }
            let size = bits.take(length(most_qualities - quality)) as usize + 1;
            quality += size;
            if quality > 63 {
                return Err(Error::Invalid("the ranges of qualities"));
            }
            ranges.sizes.push(size);
        }
    }

    /// The matrix for a quality, which can be between two others.
    fn matrix(&self, matrices: &[[u32; 64]], quality: usize) -> [u32; 64] {
        let mut start = 0;
        let mut index = 0;
        while quality > start + self.sizes[index] {
            start += self.sizes[index];
            index += 1;
        }
        let size = self.sizes[index];
        let after = (quality - start) as u32;
        let before = size as u32 - after;
        let [first, second] = [0, 1].map(|next| &matrices[self.matrices[index + next]]);
        std::array::from_fn(|i| {
            (2 * before * first[i] + 2 * after * second[i] + size as u32) / (2 * size as u32)
        })
    }
}
