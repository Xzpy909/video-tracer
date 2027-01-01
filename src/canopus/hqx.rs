//! Canopus HQX, with 12 bits.

use std::sync::Arc;

use super::tables::{HQX_CHROMA, HQX_COEFFICIENTS, HQX_DIFFERENCES, HQX_LUMA};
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

/// A macroblock chooses four of these quantizers, and each block one of them.
pub(super) const QUANTIZERS: [[i32; 4]; 16] = [
    [1, 2, 4, 8],
    [1, 3, 6, 12],
    [2, 4, 8, 16],
    [3, 6, 12, 24],
    [4, 8, 16, 32],
    [6, 12, 24, 48],
    [8, 16, 32, 64],
    [10, 20, 40, 80],
    [12, 24, 48, 96],
    [16, 32, 64, 128],
    [24, 48, 96, 192],
    [32, 64, 128, 256],
    [48, 96, 192, 384],
    [64, 128, 256, 512],
    [96, 192, 384, 768],
    [128, 256, 512, 1024],
];

/// How many slices each picture has.
pub(super) const SLICES: usize = 16;

/// How many bytes there are before the slices.
const HEADER: usize = 8 + 3 * (SLICES + 1);

/// The codes for differences between the first coefficients, with 9 bits or more.
pub(super) fn difference_codes(bits: usize) -> Vec<(u32, u8, u16)> {
    let mut codes = Vec::new();
    let mut value: u16 = 0;
    for &(count, length, first) in HQX_DIFFERENCES[bits - 9] {
        for index in 0..count {
            let code = u32::from(first + 2 * index);
            codes.push((code, length, value));
            if value > 0 && value < 1 << (bits - 1) {
                codes.push((code + 1, length, value.wrapping_neg()));
            }
            value += 1;
        }
    }
    codes
}

/// Which codes the coefficients have. This depends on the quantizer.
pub(super) fn table(quantizer: i32) -> usize {
    (quantizer.ilog2().max(2) as usize - 2).min(5)
}

/// What applies to the whole picture.
struct Header {
    is_interlaced: bool,
    chroma: ChromaFormat,
    has_alpha: bool,
    /// How many bits the first coefficient of a block has.
    first_bits: usize,
}

pub(crate) struct Decoder {
    threads: usize,
    coefficients: [Vlc; 6],
    differences: [Vlc; 3],
    coded: Vlc,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            coefficients: HQX_COEFFICIENTS.map(coefficient_codes),
            differences: [9, 10, 11].map(|bits| Vlc::new(difference_codes(bits))),
            coded: coded_codes(),
        }
    }

    fn read_macroblock(
        &self,
        bits: &mut BitReader,
        header: &Header,
        blocks: &mut Vec<[u16; 64]>,
    ) -> Result<bool> {
        let coded = match header.has_alpha {
            true => self.coded.read(bits)?,
            false => 15,
        };
        let is_field = coded > 0 && header.is_interlaced && bits.flag();
        let quantizers = match coded {
            0 => [0; 4],
            _ => QUANTIZERS[bits.take(4) as usize],
        };
        let mut last = 0;
        let planes = planes(header.chroma, header.has_alpha);
        for_each_block(planes, coded, |plane, is_first, is_coded| {
            if is_first {
                last = 0;
            }
            if !is_coded {
                blocks.push([0; 64]);
                return Ok(());
            }
            let difference = self.differences[header.first_bits - 9].read(bits)?;
            last += i32::from(difference as i16);
            let quantizer = quantizers[bits.take(2) as usize];
            let mut block = [0; 64];
            // Only the lowest 12 bits count, and the upper one of these is the sign.
            block[0] = ((last << (16 - header.first_bits)) as i16) >> 4;
            read_coefficients(
                bits,
                &self.coefficients[table(quantizer)],
                &mut block,
                63,
                |_, value| value * quantizer,
            )?;
            let is_chroma = matches!(plane, 1 | 2);
            let factors = if is_chroma { &HQX_CHROMA } else { &HQX_LUMA };
            blocks.push(transform(block, factors));
            Ok(())
        })?;
        Ok(is_field)
    }
}

/// Multiplies two numbers with others, adds the results, and divides them by a power of 2.
fn rotate(a: i32, b: i32, [x, y]: [i32; 2], shift: u32) -> i32 {
    a.wrapping_mul(x).wrapping_add(b.wrapping_mul(y)) >> shift
}

/// What the two halves of the transform share. `shift` is for the products, and `half` is 1 if
/// the even coefficients are halved.
#[inline(always)]
fn butterfly(v: [i32; 8], shift: u32, half: u32) -> [i32; 8] {
    let a = rotate(v[3], v[5], [19266, 12873], shift);
    let b = rotate(v[5], v[3], [19266, -12873], shift);
    let c = rotate(v[7], v[1], [4520, 22725], shift) - a;
    let d = rotate(v[1], v[7], [4520, -22725], shift) - b;
    let odd = [
        2 * a + c,
        rotate(c + d, 0, [11585, 0], 14),
        rotate(c - d, 0, [11585, 0], 14),
        2 * b + d,
    ];
    let e = rotate(v[2], v[6], [8867, -21407], 14) >> half;
    let f = rotate(v[6], v[2], [8867, 21407], 14) >> half;
    let low = (v[0] >> half) - (v[4] >> half);
    let high = (v[0] >> half) + (v[4] >> half);
    let even = [high + f, low + e, low - e, high - f];
    std::array::from_fn(|at| match at {
        0..4 => even[at] + odd[at],
        _ => even[7 - at] - odd[7 - at],
    })
}

fn transform(mut block: Block, factors: &[u8; 64]) -> [u16; 64] {
    for x in 0..8 {
        let column =
            std::array::from_fn(|y| i32::from(block[8 * y + x]) * i32::from(factors[8 * y + x]));
        for (y, value) in butterfly(column, 15, 1).into_iter().enumerate() {
            block[8 * y + x] = value as i16;
        }
    }
    let mut samples = [0; 64];
    let rows = block.as_chunks::<8>().0;
    for (row, samples) in rows.iter().zip(samples.as_chunks_mut::<8>().0) {
        *samples = butterfly(row.map(i32::from), 14, 0)
            .map(|value| (i32::from(((value + 4) >> 3) as i16) + 0x800).clamp(0, 0xfff) as u16);
    }
    samples
}

/// Where the macroblocks of a slice are. They are counted through tiles, of which there are about
/// five next to each other and below each other, and are then spread over the slices.
pub(super) fn places(slice: usize, (columns, rows): (usize, usize)) -> Vec<(usize, usize)> {
    const ORDER: [usize; SLICES] = [0, 5, 11, 14, 2, 7, 9, 13, 1, 4, 10, 15, 3, 6, 8, 12];
    let (width, height) = (columns.div_ceil(5), rows.div_ceil(5));
    let all = columns * rows;
    let groups = all.div_ceil(480);
    // Each of the numbers in a round goes to another slice or group.
    let round = SLICES * groups;
    let count = all / round;
    let place = |index: usize| {
        let top = height * (index / (height * columns));
        let index = index % (height * columns);
        let height = height.min(rows - top);
        let left = width * (index / (height * width));
        let index = index % (height * width);
        let width = width.min(columns - left);
        (left + index % width, top + index / width)
    };
    let mut places = Vec::new();
    for group in 0..groups {
        places.extend((0..count).map(|index| {
            let own = ORDER[(index + slice) % SLICES];
            place(index * round + groups * own + group)
        }));
        // The last round is not complete.
        let last = count * round + slice * groups + group;
        places.extend((last < all).then(|| place(last)));
    }
    places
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
        let (header, _) = data
            .split_first_chunk::<HEADER>()
            .ok_or(Error::UnexpectedEnd)?;
        let &[b'H', b'Q', kind, first_bits, a, b, c, d, ref starts @ ..] = header else {
            return Err(Error::Invalid("this is not HQX"));
        };
        let chroma = match kind & 7 {
            0 | 2 => ChromaFormat::Yuv422,
            1 | 3 => ChromaFormat::Yuv444,
            _ => return Err(Error::Invalid("the kind of samples")),
        };
        let header = Header {
            is_interlaced: kind & 0x80 == 0,
            chroma,
            has_alpha: kind & 2 > 0,
            first_bits: 8 + usize::from(first_bits & 3),
        };
        if header.first_bits == 8 {
            return Err(Error::Invalid("the number of bits"));
        }
        let [width, height] = [[a, b], [c, d]].map(|size| usize::from(u16::from_be_bytes(size)));
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        if columns * rows > 4 * data.len() {
            return Err(Error::UnexpectedEnd);
        }
        let count = if header.has_alpha { 4 } else { 3 };
        let mut picture = Picture::new(16 * columns, 16 * rows, chroma, count, 0x800)?;
        let starts = starts.as_chunks().0.iter();
        let starts: Vec<_> = starts
            .map(|&[a, b, c]| u32::from_be_bytes([0, a, b, c]) as usize)
            .collect();
        let slices = split(data, &starts)
            .into_iter()
            .enumerate()
            .map(|(index, data)| Slice::new(data, places(index, (columns, rows))))
            .collect();
        let (missing, error) = decode(
            self.threads,
            &mut picture,
            planes(chroma, header.has_alpha),
            slices,
            |bits, blocks| self.read_macroblock(bits, &header, blocks),
        );
        (info.width, info.height) = (width, height);
        info.bit_depth = 12;
        if header.has_alpha {
            info.alpha_depth = 12;
        }
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = missing > 0;
        let samples = Samples::Words(Arc::new(picture));
        output.show(Frame { samples, info });
        error.map_or(Ok(()), Err)
    }

    fn reset(&mut self) {}
}
