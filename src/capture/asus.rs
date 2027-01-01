//! ASUS V1 and V2, from graphics cards. All blocks are like those of an intra picture in MPEG-1, but
//! have codes of their own.

use std::sync::Arc;

use super::{LowBits, LowCodes, put, show, swap};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::idct::Block;
use crate::mpeg2::tables::INTRA_MATRIX;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::vlc::Vlc;

/// The places of the coefficients, in groups of four.
#[rustfmt::skip]
const ORDER: [u8; 64] = [
    0, 8, 1, 9, 16, 24, 17, 25, 2, 10, 3, 11, 18, 26, 19, 27,
    4, 12, 5, 13, 32, 40, 33, 41, 6, 14, 7, 15, 20, 28, 21, 29,
    34, 42, 35, 43, 48, 56, 49, 57, 22, 30, 23, 31, 36, 44, 37, 45,
    50, 58, 51, 59, 38, 46, 39, 47, 52, 60, 53, 61, 54, 62, 55, 63,
];

/// The codes of V1 for which coefficients of a group are there, and the one for the end.
#[rustfmt::skip]
pub(super) const GROUPS_1: [(u32, u32); 17] = [
    (2, 2), (7, 5), (11, 5), (3, 5), (13, 5), (5, 5), (9, 5), (1, 5), (14, 5),
    (6, 5), (10, 5), (2, 5), (12, 5), (4, 5), (8, 5), (3, 2), (15, 5),
];
const END: u16 = 16;

/// The codes of V1 for coefficients from -3 to 3. The one in the middle stands for a number with
/// 8 bits.
pub(super) const VALUES_1: [(u32, u32); 7] =
    [(3, 4), (3, 3), (3, 2), (0, 3), (2, 2), (2, 3), (2, 4)];

/// The codes of V2 for the first group, which has only three coefficients.
pub(super) const FIRST_GROUPS_2: [(u32, u32); 8] = [
    (2, 2),
    (11, 4),
    (15, 4),
    (3, 4),
    (5, 3),
    (7, 4),
    (1, 3),
    (0, 2),
];

/// The same for the other groups.
#[rustfmt::skip]
pub(super) const GROUPS_2: [(u32, u32); 16] = [
    (0, 2), (55, 6), (5, 4), (23, 6), (2, 3), (39, 6), (15, 6), (7, 6), (6, 3),
    (47, 6), (1, 4), (31, 5), (9, 4), (13, 4), (11, 4), (3, 4),
];

/// The codes of V2 for coefficients from -31 to 31. The one in the middle stands for a number with
/// 8 bits.
#[rustfmt::skip]
pub(super) const VALUES_2: [(u32, u32); 63] = [
    (0x3f0, 10), (0x3d0, 10), (0x3b0, 10), (0x390, 10), (0x370, 10), (0x350, 10), (0x330, 10),
    (0x310, 10), (0x2f0, 10), (0x2d0, 10), (0x2b0, 10), (0x290, 10), (0x270, 10), (0x250, 10),
    (0x230, 10), (0x210, 10), (0x0f8, 8), (0x0e8, 8), (0x0d8, 8), (0x0c8, 8), (0x0b8, 8),
    (0x0a8, 8), (0x098, 8), (0x088, 8), (0x03c, 6), (0x034, 6), (0x02c, 6), (0x024, 6),
    (0x00e, 4), (0x00a, 4), (0x003, 2), (0x000, 5), (0x001, 2), (0x002, 4), (0x006, 4),
    (0x004, 6), (0x00c, 6), (0x014, 6), (0x01c, 6), (0x008, 8), (0x018, 8), (0x028, 8),
    (0x038, 8), (0x048, 8), (0x058, 8), (0x068, 8), (0x078, 8), (0x010, 10), (0x030, 10),
    (0x050, 10), (0x070, 10), (0x090, 10), (0x0b0, 10), (0x0d0, 10), (0x0f0, 10), (0x110, 10),
    (0x130, 10), (0x150, 10), (0x170, 10), (0x190, 10), (0x1b0, 10), (0x1d0, 10), (0x1f0, 10),
];

enum Codes {
    V1 { groups: Vlc, values: Vlc },
    V2(Box<[LowCodes; 3]>),
}

/// Where the blocks are read from.
enum Bits<'a> {
    V1(BitReader<'a>, &'a Vlc, &'a Vlc),
    V2(LowBits<'a>, &'a [LowCodes; 3]),
}

pub(crate) struct Asus {
    codes: Codes,
    /// What coefficients are multiplied with, in the order of [`ORDER`].
    weights: [i32; 64],
    size: Option<(usize, usize)>,
}

impl Asus {
    pub fn v1() -> Asus {
        let vlc = |codes: &[(u32, u32)]| {
            let codes = codes.iter().zip(0..);
            Vlc::new(codes.map(|(&(code, length), value)| (code, length as u8, value)))
        };
        Asus {
            codes: Codes::V1 {
                groups: vlc(&GROUPS_1),
                values: vlc(&VALUES_1),
            },
            weights: weights(64, 6),
            size: None,
        }
    }

    pub fn v2() -> Asus {
        Asus {
            codes: Codes::V2(Box::new([
                LowCodes::new(FIRST_GROUPS_2, 4),
                LowCodes::new(GROUPS_2, 6),
                LowCodes::new(VALUES_2, 10),
            ])),
            weights: weights(128, 10),
            size: None,
        }
    }
}

fn weights(scale: i32, quality: u8) -> [i32; 64] {
    ORDER.map(|at| scale * i32::from(INTRA_MATRIX[usize::from(at)]) / i32::from(quality))
}

impl Bits<'_> {
    fn read_value(&mut self) -> Result<i32> {
        Ok(match self {
            Bits::V1(bits, _, values) => match values.read(bits)? {
                3 => bits.take_signed(8),
                value => i32::from(value) - 3,
            },
            Bits::V2(bits, codes) => match codes[2].read(bits)? {
                31 => (bits.take(8) as u8 as i8).into(),
                value => i32::from(value) - 31,
            },
        })
    }

    fn read_block(&mut self, weights: &[i32; 64]) -> Result<Block> {
        let mut block = [0; 64];
        let count = match self {
            Bits::V1(bits, ..) => {
                block[0] = 8 * bits.take(8) as i16;
                11
            }
            Bits::V2(bits, _) => {
                let count = bits.take(4) as usize + 1;
                block[0] = 8 * bits.take(8) as i16;
                count
            }
        };
        for group in 0..count {
            let coded = match self {
                Bits::V1(bits, groups, _) => match groups.read(bits)? {
                    END => break,
                    coded if coded > 0 && group == 10 => {
                        return Err(Error::Invalid("a block has too many coefficients"));
                    }
                    coded => coded as u8,
                },
                Bits::V2(bits, codes) => codes[group.min(1)].read(bits)?,
            };
            for index in 0..4 {
                if coded & 8 >> index != 0 {
                    let at = 4 * group + index;
                    let value = (self.read_value()? * weights[at]) >> 4;
                    block[usize::from(ORDER[at])] = value as i16;
                }
            }
        }
        Ok(block)
    }

    fn check(&self) -> Result<()> {
        match self {
            Bits::V1(bits, ..) => bits.check(),
            Bits::V2(bits, _) => bits.check(),
        }
    }
}

impl Format for Asus {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    /// The first byte is the quality.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let (scale, usual) = match self.codes {
            Codes::V1 { .. } => (64, 6),
            Codes::V2(_) => (128, 10),
        };
        let quality = config.first().copied().filter(|&quality| quality > 0);
        self.weights = weights(scale, quality.unwrap_or(usual));
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let (columns, rows) = (size.0.div_ceil(16), size.1.div_ceil(16));
        if data.len() * 8 < columns * rows * 13 {
            return Err(Error::UnexpectedEnd);
        }
        let swapped;
        let mut bits = match &self.codes {
            Codes::V1 { groups, values } => {
                swapped = swap(data);
                Bits::V1(BitReader::new(&swapped), groups, values)
            }
            Codes::V2(codes) => Bits::V2(LowBits::new(data), codes),
        };
        let chroma = ChromaFormat::Yuv420;
        let mut picture = Picture::new(16 * columns, 16 * rows, chroma, 3, 0)?;
        // Macroblocks that are not shown as a whole come last: first those on the right, and then
        // those at the bottom.
        let whole = (size.0 / 16, size.1 / 16);
        let places = (0..whole.1).flat_map(|y| (0..whole.0).map(move |x| (x, y)));
        let right = (0..whole.1).flat_map(|y| (whole.0..columns).map(move |x| (x, y)));
        let bottom = (whole.1..rows).flat_map(|y| (0..columns).map(move |x| (x, y)));
        let result = places.chain(right).chain(bottom).try_for_each(|(x, y)| {
            for index in 0..6 {
                let block = bits.read_block(&self.weights)?;
                let (plane, place) = match index {
                    0..4 => (0, (16 * x + index % 2 * 8, 16 * y + index / 2 * 8)),
                    _ => (index - 3, (8 * x, 8 * y)),
                };
                put(&mut picture.planes[plane], place, block);
            }
            bits.check()
        });
        show(
            Arc::new(picture),
            size,
            timestamp,
            (true, result.is_err()),
            output,
        );
        result
    }

    fn reset(&mut self) {}
}
