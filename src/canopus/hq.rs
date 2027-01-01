//! Canopus HQ, which has a few fixed sizes, and HQA, which can have any size and transparency.

use std::sync::Arc;

use super::tables::{HQ_COEFFICIENTS, HQ_FACTORS, HQ_QUANTIZERS, SIZES, Size};
use super::{Block, Slice, coded_codes, coefficient_codes, for_each_block, planes};
use super::{decode, read_coefficients, split};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::lossless::canopus::read_info;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture};
use crate::vlc::Vlc;

/// The factors for the coefficients of luma, and those for Cb and Cr.
type Factors = [[i32; 64]; 2];

pub(crate) struct Decoder {
    threads: usize,
    coefficients: Vlc,
    coded: Vlc,
    factors: Vec<[Factors; 4]>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        let factors = |quantizer: u16| {
            HQ_FACTORS.map(|factors| {
                factors.map(|factor| {
                    ((u64::from(factor) * u64::from(quantizer) + 0x1000) >> 13) as i32
                })
            })
        };
        Decoder {
            threads,
            coefficients: coefficient_codes(HQ_COEFFICIENTS),
            coded: coded_codes(),
            factors: HQ_QUANTIZERS.iter().map(|all| all.map(factors)).collect(),
        }
    }

    /// Reads a block with something in it.
    fn read_block(
        &self,
        bits: &mut BitReader,
        factors: &[Factors; 4],
        is_chroma: bool,
        has_alpha: bool,
    ) -> Result<Block> {
        let mut block = [0; 64];
        let first = (!has_alpha).then(|| bits.take_signed(9));
        let factors = &factors[bits.take(2) as usize][usize::from(is_chroma)];
        block[0] = 64 * first.unwrap_or_else(|| bits.take_signed(9)) as i16;
        // Even a full block has a code for its end.
        read_coefficients(bits, &self.coefficients, &mut block, 64, |at, value| {
            value.wrapping_mul(factors[at]) >> 12
        })?;
        Ok(block)
    }

    fn read_macroblock(
        &self,
        bits: &mut BitReader,
        quantizer: Option<usize>,
        blocks: &mut Vec<[u8; 64]>,
    ) -> Result<bool> {
        let has_alpha = quantizer.is_some();
        let coded = match has_alpha {
            true => self.coded.read(bits)?,
            false => 15,
        };
        let factors = &self.factors[quantizer.unwrap_or_else(|| bits.take(4) as usize)];
        let is_field = coded > 0 && bits.flag();
        let planes = planes(ChromaFormat::Yuv422, has_alpha);
        for_each_block(planes, coded, |plane, _, is_coded| {
            blocks.push(match is_coded {
                true => {
                    let is_chroma = matches!(plane, 1 | 2);
                    transform(self.read_block(bits, factors, is_chroma, has_alpha)?)
                }
                // FFmpeg has 64 here. But in a real file the parts next to these are transparent,
                // and HQX has 0 too.
                false => [0; 64],
            });
            Ok(())
        })?;
        Ok(is_field)
    }
}

fn multiply(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b) >> 16
}

/// What the two halves of the transform share: `middle` is how the even coefficients were put
/// together, `odd` has sums and differences of the others, and `scale` is how much smaller
/// products are than their factors.
#[inline(always)]
fn butterfly(middle: [i32; 4], odd: [i32; 4], scale: i32) -> [i32; 8] {
    const A: i32 = 17734;
    const B: i32 = 30274;
    const C: i32 = 23170;
    const D: i32 = 21407;
    let [low, high, cross, sum] = odd;
    let turned = multiply(low + high, B);
    let first = multiply(high, A) - turned;
    let second = (turned - 2 * multiply(low, D)) * scale - sum;
    let third = multiply(cross, C) * scale - second;
    let fourth = first * scale + third;
    let [a, b, c, d] = middle;
    [
        a + sum,
        b + second,
        c + third,
        d - fourth,
        d + fourth,
        c - third,
        b - second,
        a - sum,
    ]
}

fn transform(mut block: Block) -> [u8; 64] {
    const C: i32 = 23170;
    for row in block.as_chunks_mut::<8>().0 {
        let v = row.map(i32::from);
        let (sum, other) = (v[1] + v[7], v[5] + v[3]);
        let even = v[2] + v[6];
        let turned = multiply(v[2] - v[6], C) * 4 - even;
        let middle = [
            v[0] + v[4] + even,
            v[0] - v[4] + turned,
            v[0] - v[4] - turned,
            v[0] + v[4] - even,
        ];
        let odd = [v[5] - v[3], v[1] - v[7], sum - other, sum + other];
        *row = butterfly(middle, odd, 4).map(|value| value as i16);
    }
    let mut samples = [0; 64];
    for x in 0..8 {
        let v: [i32; 8] = std::array::from_fn(|y| block[8 * y + x].into());
        let (sum, other) = (2 * v[1] + (v[7] >> 2), v[5] + v[3]);
        let even = (v[2] + (v[6] >> 1)) >> 1;
        let turned = multiply(v[2] - (v[6] >> 1), C) * 2 - even;
        // This moves the samples to the middle of their range and rounds them.
        let [low, high] = [v[0] >> 1, v[4] >> 1];
        let (plus, minus) = (low + high + 0x2020, low - high + 0x2020);
        let middle = [plus + even, minus + turned, minus - turned, plus - even];
        let odd = [
            v[5] - v[3],
            2 * v[1] - (v[7] >> 2),
            sum - other,
            (sum + other) >> 1,
        ];
        for (y, value) in butterfly(middle, odd, 2).into_iter().enumerate() {
            samples[8 * y + x] = (value >> 6).clamp(0, 255) as u8;
        }
    }
    samples
}

/// Where the macroblocks of each slice are. The picture is cut into tiles, and the macroblocks of
/// all tiles take turns. In each tile they go row by row, once to the right and once to the left.
pub(super) fn places(size: &Size) -> Vec<Vec<(usize, usize)>> {
    let (across, down) = size.tiles;
    let width = size.width.div_ceil(16) / across;
    let tiles = across * down;
    let count = width * size.height.div_ceil(16) / down;
    let place = |index: usize| {
        let (turn, tile) = (index / tiles, index % tiles);
        let (column, row) = (tile % across, tile / across);
        let shift = (column + row) % 2 * size.shift;
        let at = row * count + (tile + turn + shift) % count;
        let (x, y) = (at % width, at / width);
        let first = if size.starts_left {
            row * (count / width)
        } else {
            0
        };
        let x = match (y - first) % 2 {
            0 => x,
            _ => width - 1 - x,
        };
        (column * width + x, y)
    };
    let start = |slice: usize| count * slice / size.slices * tiles;
    (0..size.slices)
        .map(|slice| (start(slice)..start(slice + 1)).map(place).collect())
        .collect()
}

/// The same for HQA. Each slice has every eighth macroblock of a row.
pub(super) fn places_with_alpha(
    slice: usize,
    (columns, rows): (usize, usize),
) -> Vec<(usize, usize)> {
    (0..rows)
        .flat_map(|y| {
            let first = (slice + 3 * y) % 8;
            (first..columns).step_by(8).map(move |x| (x, y))
        })
        .collect()
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut info = FrameInfo::new(0, 0, timestamp);
        let data = read_info(data, &mut info)?;
        let (width, height, quantizer, slices);
        if let Some(rest) = data.strip_prefix(b"HQA1") {
            const SLICES: usize = 8;
            let (header, rest) = rest.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
            let &[a, b, c, d, index, _, _, _] = header;
            width = usize::from(u16::from_be_bytes([a, b]));
            height = usize::from(u16::from_be_bytes([c, d]));
            quantizer = Some(usize::from(index));
            if usize::from(index) >= HQ_QUANTIZERS.len() {
                return Err(Error::Invalid("there is no such quantizer"));
            }
            let starts = rest.get(..4 * (SLICES + 1)).ok_or(Error::UnexpectedEnd)?;
            let starts = starts.as_chunks().0.iter();
            let starts: Vec<_> = starts.map(|&at| u32::from_be_bytes(at) as usize).collect();
            let size = (width.div_ceil(16), height.div_ceil(16));
            slices = split(data, &starts)
                .into_iter()
                .enumerate()
                .map(|(index, data)| Slice::new(data, places_with_alpha(index, size)))
                .collect();
        } else if let Some(rest) = data.strip_prefix(b"UVC") {
            let (&number, rest) = rest.split_first().ok_or(Error::UnexpectedEnd)?;
            let size = SIZES.get(usize::from(number));
            let size = size.ok_or(Error::Unsupported("this size"))?;
            (width, height) = (size.width, size.height);
            quantizer = None;
            let starts = rest.get(..3 * (size.slices + 1));
            let starts = starts.ok_or(Error::UnexpectedEnd)?.as_chunks().0.iter();
            let starts: Vec<_> = starts
                .map(|&[a, b, c]| u32::from_be_bytes([0, a, b, c]) as usize)
                .collect();
            slices = split(data, &starts)
                .into_iter()
                .zip(places(size))
                .map(|(data, places)| Slice::new(data, places))
                .collect();
        } else {
            return Err(Error::Invalid("this is neither HQ nor HQA"));
        }

        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        if columns * rows > 4 * data.len() {
            return Err(Error::UnexpectedEnd);
        }
        let has_alpha = quantizer.is_some();
        let chroma = ChromaFormat::Yuv422;
        let count = if has_alpha { 4 } else { 3 };
        let mut picture = Picture::new(16 * columns, 16 * rows, chroma, count, 128)?;
        let (missing, error) = decode(
            self.threads,
            &mut picture,
            planes(chroma, has_alpha),
            slices,
            |bits, blocks| self.read_macroblock(bits, quantizer, blocks),
        );
        (info.width, info.height) = (width, height);
        if has_alpha {
            info.alpha_depth = 8;
        }
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = missing > 0;
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        error.map_or(Ok(()), Err)
    }

    fn reset(&mut self) {}
}
