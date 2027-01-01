//! NewTek SpeedHQ, which NDI uses too. It is close to MPEG-2, but without motion, and each byte
//! is read from its lowest bit on.

use std::sync::Arc;

use super::Numbers;
use super::speedhq_tables::COEFFICIENTS;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::idct;
use crate::inflate::Bits;
use crate::mpeg2::tables::{DC_SIZES_CHROMA, DC_SIZES_LUMA, END, ESCAPE, INTRA_MATRIX};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::scan::ZIGZAG;

/// Codes that start with the lowest bit.
struct Codes {
    /// What the next bits stand for, and how long the code is. Without one the length is 0.
    first: Vec<(u16, u8)>,
    /// The same for codes that are longer.
    all: Vec<(u16, u8)>,
}

const FIRST_BITS: u32 = 9;
const ALL_BITS: u32 = 16;

impl Codes {
    fn new(codes: &[(u32, u8, u16)]) -> Codes {
        let table = |size: u32| {
            let mut table = vec![(0, 0); 1 << size];
            for &(code, length, value) in codes {
                if u32::from(length) <= size {
                    let start = (code.reverse_bits() >> (32 - length)) as usize;
                    let entries = table[start..].iter_mut();
                    entries
                        .step_by(1 << length)
                        .for_each(|entry| *entry = (value, length));
                }
            }
            table
        };
        Codes {
            first: table(FIRST_BITS),
            all: table(ALL_BITS),
        }
    }

    #[inline(always)]
    fn read(&self, bits: &mut Bits) -> Result<u16> {
        let next = bits.peek(ALL_BITS);
        let mut entry = self.first[next % (1 << FIRST_BITS)];
        if entry.1 == 0 {
            entry = self.all[next];
        }
        if entry.1 == 0 {
            return Err(Error::Invalid("there is no such code"));
        }
        bits.number(entry.1.into())?;
        Ok(entry.0)
    }
}

/// How transparency is stored.
#[derive(Clone, Copy, PartialEq)]
enum Alpha {
    None,
    /// As differences to the row above, with how many zeros come between them.
    Differences,
    /// In the same way as luma.
    Transformed,
}

pub(crate) struct Decoder {
    threads: usize,
    size: Option<(usize, usize)>,
    chroma: ChromaFormat,
    alpha: Alpha,
    /// For luma, and for Cb and Cr.
    dc_sizes: [Codes; 2],
    coefficients: Codes,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
            // Programs write this most often.
            chroma: ChromaFormat::Yuv422,
            alpha: Alpha::None,
            dc_sizes: [&DC_SIZES_LUMA, &DC_SIZES_CHROMA].map(|codes| Codes::new(codes)),
            coefficients: Codes::new(&COEFFICIENTS),
        }
    }

    fn read_block(
        &self,
        bits: &mut Bits,
        weights: &[i32; 64],
        is_chroma: bool,
        dc: &mut i32,
    ) -> Result<[u8; 64]> {
        let size = self.dc_sizes[usize::from(is_chroma)].read(bits)?;
        if size > 0 {
            let value = bits.number(size.into())? as i32;
            let is_negative = value >> (size - 1) == 0;
            // This is the other way around in most formats.
            *dc = dc.wrapping_sub(value - if is_negative { (1 << size) - 1 } else { 0 });
        }
        let mut block = [0; 64];
        block[0] = *dc as i16;
        let mut at = 0;
        loop {
            let code = self.coefficients.read(bits)?;
            let (run, level) = match code {
                END => break,
                ESCAPE => (bits.number(6)?, bits.number(12)? as i32 - 2048),
                _ => {
                    let level = i32::from(code & 0xff);
                    let is_negative = bits.bit()?;
                    (
                        usize::from(code >> 8),
                        if is_negative { -level } else { level },
                    )
                }
            };
            at += run + 1;
            let place = *ZIGZAG
                .get(at)
                .ok_or(Error::Invalid("too many coefficients"))?;
            let place = usize::from(place);
            block[place] = ((level * weights[place]) >> 4) as i16;
        }
        idct::simple(&mut block);
        Ok(block.map(|value| value.clamp(0, 255) as u8))
    }

    /// Reads a macroblock and adds its blocks. `last` has the first coefficients of the last
    /// blocks, and `row` the last row of transparency.
    fn read_macroblock(
        &self,
        bits: &mut Bits,
        weights: &[i32; 64],
        last: &mut [i32; 4],
        row: &mut [u8; 16],
        blocks: &mut Vec<[u8; 64]>,
    ) -> Result<()> {
        for &plane in self.planes() {
            if plane == 3 && self.alpha == Alpha::Differences {
                let first = blocks.len();
                blocks.resize(first + 4, [0; 64]);
                for blocks in blocks[first..].as_chunks_mut::<2>().0 {
                    read_alpha(bits, row, blocks)?;
                }
                break;
            }
            let is_chroma = matches!(plane, 1 | 2);
            blocks.push(self.read_block(bits, weights, is_chroma, &mut last[plane])?);
        }
        Ok(())
    }

    /// The planes of the blocks of a macroblock in the order of the stream.
    fn planes(&self) -> &'static [usize] {
        let all: &[usize] = match self.chroma {
            ChromaFormat::Yuv420 => &[0, 0, 0, 0, 1, 2, 3, 3, 3, 3],
            ChromaFormat::Yuv422 => &[0, 0, 0, 0, 1, 2, 1, 2, 3, 3, 3, 3],
            _ => &[0, 0, 0, 0, 1, 2, 1, 2, 1, 2, 1, 2, 3, 3, 3, 3],
        };
        match self.alpha {
            Alpha::None => &all[..all.len() - 4],
            _ => all,
        }
    }

    /// How many blocks to the right and down a block of a macroblock is. `index` counts those of
    /// the same plane. With 4:4:4, Cb and Cr go down first.
    fn place(plane: usize, index: usize) -> (usize, usize) {
        match plane {
            1 | 2 => (index / 2, index % 2),
            _ => (index % 2, index / 2),
        }
    }

    fn read_slice(&self, slice: &mut Slice, weights: &[i32; 64]) -> Result<()> {
        let bits = &mut Bits::new(slice.data);
        let (mut last, mut row) = ([0; 4], [0; 16]);
        let mut line = None;
        for &(_, y) in &slice.places {
            if line.replace(y) != Some(y) {
                (last, row) = ([1024; 4], [255; 16]);
            }
            self.read_macroblock(bits, weights, &mut last, &mut row, &mut slice.blocks)?;
            slice.count += 1;
        }
        Ok(())
    }
}

/// Reads two blocks of transparency that are next to each other.
fn read_alpha(bits: &mut Bits, row: &mut [u8; 16], blocks: &mut [[u8; 64]; 2]) -> Result<()> {
    let mut differences = [0u8; 128];
    let mut at = 0;
    loop {
        if bits.bit()? {
            if !bits.bit()? {
                at += 1 + bits.number(2)?;
            } else if bits.bit()? {
                at += bits.number(7)?;
            } else {
                break;
            }
        }
        let difference = if bits.bit()? {
            (1, bits.bit()?)
        } else if bits.bit()? {
            let is_negative = bits.bit()?;
            (2 + bits.number(2)? as u8, is_negative)
        } else {
            (bits.number(8)? as u8, false)
        };
        let place = differences.get_mut(at);
        *place.ok_or(Error::Invalid("too much transparency"))? = match difference {
            (value, true) => value.wrapping_neg(),
            (value, false) => value,
        };
        at += 1;
    }
    for (y, differences) in differences.as_chunks::<16>().0.iter().enumerate() {
        for (x, (value, difference)) in row.iter_mut().zip(differences).enumerate() {
            *value = value.wrapping_sub(*difference);
            blocks[x / 8][8 * y + x % 8] = *value;
        }
    }
    Ok(())
}

/// One of the four parts of a frame or a field. Each has every fourth row of macroblocks.
struct Slice<'a> {
    data: &'a [u8],
    /// Which lines it has: every one, or the even or odd ones.
    field: usize,
    places: Vec<(usize, usize)>,
    /// Those of all macroblocks. These are `count`.
    blocks: Vec<[u8; 64]>,
    count: usize,
    error: Option<Error>,
}

/// Cuts a frame or a field into its slices. Each one starts with its size.
fn split(data: &[u8]) -> [&[u8]; 4] {
    let mut rest = Numbers(data);
    std::array::from_fn(|index| {
        let size = rest.take(3).map_or(0, |size| {
            usize::from(size[0]) | usize::from(size[1]) << 8 | usize::from(size[2]) << 16
        });
        // The last one has all that is left.
        let size = if index < 3 {
            size.saturating_sub(3)
        } else {
            rest.0.len()
        };
        rest.take(size).unwrap_or_default()
    })
}

fn put(plane: &mut Plane<u8>, block: &[u8; 64], start: usize, step: usize) {
    let rows = plane.samples[start..].chunks_mut(step * plane.width);
    for (row, samples) in rows.zip(block.as_chunks::<8>().0) {
        row[..8].copy_from_slice(samples);
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        (self.chroma, self.alpha) = match fourcc[3] {
            b'0' => (ChromaFormat::Yuv420, Alpha::None),
            b'1' => (ChromaFormat::Yuv420, Alpha::Differences),
            b'3' => (ChromaFormat::Yuv422, Alpha::Differences),
            b'4' => (ChromaFormat::Yuv444, Alpha::None),
            b'5' => (ChromaFormat::Yuv444, Alpha::Differences),
            b'7' => (ChromaFormat::Yuv422, Alpha::Transformed),
            b'9' => (ChromaFormat::Yuv444, Alpha::Transformed),
            _ => (ChromaFormat::Yuv422, Alpha::None),
        };
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (width, height) = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(width, height)?;
        let &[quality, a, b, c, ..] = data else {
            return Err(Error::UnexpectedEnd);
        };
        let scale = 100_i32
            .checked_sub(quality.into())
            .filter(|&scale| scale > 0);
        let scale = scale.ok_or(Error::Invalid("the quality"))?;
        // The smallest macroblock has more than 8 bits, and no slice is smaller than this.
        if data.len() < width * height / 256 {
            return Err(Error::UnexpectedEnd);
        }
        let weights = INTRA_MATRIX.map(|weight| i32::from(weight) * scale);

        // If there is only one field, the second one seems to start at the same place, or at the
        // end.
        let second = u32::from_le_bytes([a, b, c, 0]) as usize;
        let fields = match second {
            _ if second == 4 || second + 4 == data.len() => vec![&data[4..]],
            _ => {
                let fields = data.get(4..second).zip(data.get(second..));
                let (first, second) = fields.ok_or(Error::Invalid("the places of the fields"))?;
                vec![first, second]
            }
        };
        let step = fields.len();
        // If half a macroblock is left at the right, it comes in the end, except with 4:4:4.
        let is_half = self.chroma != ChromaFormat::Yuv444 && (1..=8).contains(&(width % 16));
        let columns = width.div_ceil(16);
        let rows = height.div_ceil(16 * step);
        let mut slices = Vec::new();
        for (field, data) in fields.iter().enumerate() {
            for (index, data) in split(data).into_iter().enumerate() {
                let columns = columns - usize::from(is_half);
                let own = (index..rows).step_by(4);
                let mut places: Vec<_> = own
                    .flat_map(|y| (0..columns).map(move |x| (x, y)))
                    .collect();
                if is_half && index == 3 {
                    places.extend((0..rows).map(|y| (columns, y)));
                }
                slices.push(Slice {
                    data,
                    field,
                    places,
                    blocks: Vec::new(),
                    count: 0,
                    error: None,
                });
            }
        }
        parallel::for_each(self.threads, slices.iter_mut().collect(), |slice| {
            slice.error = self.read_slice(slice, &weights).err();
        });

        let count = if self.alpha == Alpha::None { 3 } else { 4 };
        let size = (16 * columns, 16 * step * rows);
        let mut picture = Picture::new(size.0, size.1, self.chroma, count, 0)?;
        let planes = self.planes();
        for slice in &slices {
            let macroblocks = slice.blocks.chunks_exact(planes.len()).take(slice.count);
            for (blocks, &(x, y)) in macroblocks.zip(&slice.places) {
                let mut counts = [0; 4];
                for (block, &plane) in blocks.iter().zip(planes) {
                    let (right, down) = Decoder::place(plane, counts[plane]);
                    counts[plane] += 1;
                    let (shift_x, shift_y) = self.chroma.shifts(plane);
                    let plane = &mut picture.planes[plane];
                    let line = (((16 * y) >> shift_y) + 8 * down) * step + slice.field;
                    let start = line * plane.width + ((16 * x) >> shift_x) + 8 * right;
                    put(plane, block, start, step);
                }
            }
        }
        let missing: usize = slices.iter().map(|s| s.places.len() - s.count).sum();
        let error = slices.iter().find_map(|slice| slice.error);
        let mut info = FrameInfo::new(width, height, timestamp);
        // NDI turns RGB into this.
        info.color = Color {
            matrix: 5,
            ..Color::default()
        };
        info.interlaced = (step == 2).then_some(FieldOrder::TopFirst);
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = error.is_some();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        error.map_or(Ok(()), Err)
    }

    fn reset(&mut self) {}
}
