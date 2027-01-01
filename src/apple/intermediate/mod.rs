//! Apple Intermediate Codec. Macroblocks have the transform of MPEG video. Their coefficients are
//! split into coarse and fine ones, and several macroblocks in a row store these together.

mod tables;

use std::sync::Arc;

use super::Numbers;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::idct::{self, Block};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};

use tables::{COARSE_LUMA, COARSE_OTHER, FINE_LUMA, FINE_OTHER, MATRIX};

pub(super) const HEADER: usize = 24;

/// How many coefficients a macroblock has in each part: the coarse ones of luma and of chroma, and
/// the fine ones.
pub(super) const COUNTS: [usize; 4] = [64, 32, 192, 96];

/// How many macroblocks are stored together. `columns` is for the whole picture.
pub(super) fn slice_width(columns: usize) -> usize {
    let count = (1..columns).find(|count| columns.is_multiple_of(*count) && columns / count <= 32);
    count.map_or(16, |count| columns / count)
}

/// How a number is stored.
struct Code {
    is_golomb: bool,
    /// The number of bits that follow without a code.
    bits: u32,
}

impl Code {
    fn new(bits: &mut BitReader) -> Code {
        Code {
            is_golomb: bits.flag(),
            bits: bits.take(3),
        }
    }

    #[inline(always)]
    fn read(&self, bits: &mut BitReader) -> Result<u32> {
        let zeros = bits.peek(32).leading_zeros();
        let first = if self.is_golomb {
            if zeros > 12 {
                return Err(Error::Invalid("the size of a number"));
            }
            bits.take(2 * zeros + 1) - 1
        } else {
            bits.skip(zeros.min(30) + 1);
            zeros.min(31)
        };
        Ok(first << self.bits | bits.take(self.bits))
    }
}

/// Reads one part of the coefficients for some macroblocks.
fn read_part(bits: &mut BitReader, values: &mut [i16], count: usize, order: &[u8]) -> Result<()> {
    let has_zeros = bits.flag();
    let code = Code::new(bits);
    let zeros = has_zeros.then(|| Code::new(bits));
    for values in values.chunks_exact_mut(count) {
        let mut at = 0;
        while at < count {
            if let Some(zeros) = &zeros {
                at += zeros.read(bits)? as usize;
                if at >= count {
                    break;
                }
            }
            let value = code.read(bits)? + u32::from(has_zeros);
            let value = u16::try_from(value).map_err(|_| Error::Invalid("a coefficient"))?;
            values[usize::from(order[at])] = value as i16;
            at += 1;
        }
        bits.check()?;
    }
    Ok(())
}

/// Puts a block together out of its coarse coefficients and the others. The sign is the lowest
/// bit.
fn combine(coarse: &[i16], fine: &[i16], quantizer: i32) -> Block {
    // All rows that have coarse coefficients have four of them.
    let rows = coarse.len() / 4;
    std::array::from_fn(|at| {
        let (x, y) = (at % 8, at / 8);
        let value = match (y < rows, x < 4) {
            (true, true) => coarse[4 * y + x],
            (true, false) => fine[4 * y + x - 4],
            _ => fine[at - 4 * rows],
        };
        let value = i32::from(value as u16);
        let sign = value & 1;
        let scaled = (value >> 1 ^ -sign) * quantizer * i32::from(MATRIX[at]);
        ((scaled >> 4) + sign) as i16
    })
}

/// Writes a block with samples around 0.
fn put(mut block: Block, samples: &mut [u8], stride: usize) {
    idct::simple(&mut block);
    for value in &mut block {
        *value = value.saturating_add(128);
    }
    idct::put(&block, samples, stride);
}

/// What applies to the whole picture.
struct Header {
    quantizer: i32,
    is_interlaced: bool,
}

/// Decodes some macroblocks. `x` is where the first one is.
fn read_slice(
    data: &[u8],
    header: &Header,
    planes: &mut [Plane<u8>; 3],
    (x, width): (usize, usize),
) -> Result<()> {
    let bits = &mut BitReader::new(data);
    let orders: [&[u8]; 4] = match header.is_interlaced {
        true => [&COARSE_LUMA, &COARSE_OTHER, &FINE_LUMA, &FINE_OTHER],
        false => [&COARSE_OTHER, &COARSE_OTHER, &FINE_OTHER, &FINE_OTHER],
    };
    let mut parts = COUNTS.map(|count| vec![0; count * width]);
    for ((part, count), order) in parts.iter_mut().zip(COUNTS).zip(orders) {
        read_part(bits, part, count, order)?;
    }
    let [coarse_luma, coarse_chroma, fine_luma, fine_chroma] = &parts;
    for index in 0..width {
        let coarse = &coarse_luma[COUNTS[0] * index..][..COUNTS[0]];
        let fine = &fine_luma[COUNTS[2] * index..][..COUNTS[2]];
        for part in 0..4 {
            // Interlaced macroblocks have all coarse coefficients in the blocks of one field.
            let (coarse, fine) = match (header.is_interlaced, part) {
                (false, _) => (&coarse[16 * part..][..16], &fine[48 * part..][..48]),
                (true, 0 | 1) => (&coarse[32 * part..][..32], &fine[32 * part..][..32]),
                (true, _) => (&coarse[..0], &fine[64 * (part - 1)..][..64]),
            };
            let plane = &mut planes[0];
            let (step, down) = match header.is_interlaced {
                true => (2, part / 2),
                false => (1, 8 * (part / 2)),
            };
            let at = down * plane.width + 16 * (x + index) + 8 * (part % 2);
            let block = combine(coarse, fine, header.quantizer);
            put(block, &mut plane.samples[at..], step * plane.width);
        }
        for (part, plane) in planes[1..].iter_mut().enumerate() {
            let coarse = &coarse_chroma[COUNTS[1] * index + 16 * part..][..16];
            let fine = &fine_chroma[COUNTS[3] * index + 48 * part..][..48];
            let block = combine(coarse, fine, header.quantizer);
            put(block, &mut plane.samples[8 * (x + index)..], plane.width);
        }
    }
    Ok(())
}

/// A row of macroblocks.
struct Row<'a> {
    slices: Vec<&'a [u8]>,
    planes: [Plane<u8>; 3],
    missing: usize,
    error: Option<Error>,
}

pub(crate) struct Decoder {
    threads: usize,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder { threads }
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut header = Numbers(data);
        if header.byte()? != 1 {
            return Err(Error::Unsupported("other versions"));
        }
        if usize::from(header.byte()?) != HEADER - 2 {
            return Err(Error::Invalid("the size of the header"));
        }
        header.long()?;
        let [width, height] = [header.word()?, header.word()?].map(usize::from);
        header.array::<5>()?;
        let quantizer = header.byte()?;
        let kind = header.byte()?;
        header.array::<7>()?;
        check_size(width, height)?;
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        let slice_width = slice_width(columns);
        let across = columns.div_ceil(slice_width);

        // The sizes of all slices come first.
        let sizes = header.0;
        let start = (HEADER + 2 * across * rows).next_multiple_of(4);
        let mut rest = data.get(start..).ok_or(Error::UnexpectedEnd)?;
        let mut sizes = sizes.as_chunks().0.iter();
        let mut next = || {
            let size = 4 * usize::from(u16::from_le_bytes(*sizes.next().unwrap()));
            let (slice, others) = rest.split_at(size.min(rest.len()));
            rest = others;
            slice
        };
        let plane = |width, height| Plane {
            width,
            height,
            samples: vec![128; width * height],
        };
        let mut all: Vec<_> = (0..rows)
            .map(|_| Row {
                slices: (0..across).map(|_| next()).collect(),
                planes: [
                    plane(16 * columns, 16),
                    plane(8 * columns, 8),
                    plane(8 * columns, 8),
                ],
                missing: 0,
                error: None,
            })
            .collect();
        let header = Header {
            quantizer: quantizer.into(),
            is_interlaced: kind >> 4 == 3,
        };
        parallel::for_each(self.threads, all.iter_mut().collect(), |row| {
            for (index, data) in row.slices.iter().enumerate() {
                let x = index * slice_width;
                let count = slice_width.min(columns - x);
                if let Err(error) = read_slice(data, &header, &mut row.planes, (x, count)) {
                    row.missing += count;
                    row.error = row.error.or(Some(error));
                }
            }
        });

        let format = ChromaFormat::Yuv420;
        let mut picture = Picture::new(16 * columns, 16 * rows, format, 3, 128)?;
        for (y, row) in all.iter().enumerate() {
            for (index, (plane, own)) in picture.planes.iter_mut().zip(&row.planes).enumerate() {
                // The last row ends with the picture, and covers a part of the one before.
                let height = if index > 0 {
                    height.div_ceil(2)
                } else {
                    height
                };
                let top = match y > 0 && y == rows - 1 {
                    true => height - own.height,
                    false => y * own.height,
                };
                plane.samples[top * plane.width..][..own.samples.len()]
                    .copy_from_slice(&own.samples);
            }
        }
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = true;
        info.missing_macroblocks = all.iter().map(|row| row.missing).sum();
        info.is_damaged = info.missing_macroblocks > 0;
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        all.iter().find_map(|row| row.error).map_or(Ok(()), Err)
    }

    fn reset(&mut self) {}
}
