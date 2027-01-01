//! vMix Video. Each row of macroblocks is stored on its own. The first coefficients of its blocks
//! come together, and then all others.

use std::sync::Arc;

use super::Numbers;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::idct;
use crate::mpeg2::tables::INTRA_MATRIX;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::ZIGZAG;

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

/// Reads an exponential Golomb code.
#[inline(always)]
fn read_number(bits: &mut BitReader) -> Result<u32> {
    let zeros = bits.peek(32).leading_zeros();
    if zeros > 31 {
        return Err(Error::Invalid("a number is too large"));
    }
    bits.skip(zeros);
    Ok(bits.take(zeros + 1) - 1)
}

/// Numbers that are stored with how many zeros follow after the first zero.
struct Values<'a> {
    bits: BitReader<'a>,
    zeros: u32,
}

impl Values<'_> {
    fn new(data: &[u8]) -> Values<'_> {
        Values {
            bits: BitReader::new(data),
            zeros: 0,
        }
    }

    #[inline(always)]
    fn next(&mut self) -> Result<i32> {
        if self.zeros > 0 {
            self.zeros -= 1;
            return Ok(0);
        }
        let number = read_number(&mut self.bits)?;
        if number == 0 {
            self.zeros = read_number(&mut self.bits)?;
        }
        // The lowest bit is the sign.
        Ok((number >> 1) as i32 ^ -((number & 1) as i32))
    }

    /// Reads the coefficients of a block after the first one.
    #[inline(always)]
    fn read_block(&mut self, weights: &[i32; 64], block: &mut idct::Block) -> Result<()> {
        // The first one is there too, but has no meaning.
        let mut at = 0;
        while at < 64 {
            if self.zeros > 0 {
                let skipped = self.zeros.min(64 - at);
                self.zeros -= skipped;
                at += skipped;
                continue;
            }
            let value = self.next()?;
            let place = usize::from(ZIGZAG[at as usize]);
            block[place] = (value.wrapping_mul(weights[place]) >> 4) as i16;
            at += 1;
        }
        Ok(())
    }

    /// Goes to the next plane, which starts with a whole byte.
    fn align(&mut self) -> Result<()> {
        self.bits.check()?;
        self.bits.align();
        Ok(())
    }
}

/// The part of a plane that is in a row of macroblocks.
struct Lines<'a> {
    samples: &'a mut [u8],
    stride: usize,
    /// How many blocks are next to each other.
    across: usize,
}

/// A row of macroblocks.
struct Row<'a> {
    /// The data for the first coefficients, and that for the others.
    data: [&'a [u8]; 2],
    planes: Vec<Lines<'a>>,
    /// How many blocks of luma could be read.
    count: usize,
    error: Option<Error>,
}

fn read_row(row: &mut Row, weights: &[i32; 64], shift: u32) -> Result<()> {
    let [mut first, mut others] = row.data.map(Values::new);
    for (index, lines) in row.planes.iter_mut().enumerate() {
        // Gray is 0 in luma. Cb and Cr already have it in their first coefficients.
        let middle = if index == 0 { 1024 } else { 0 };
        let mut dc = 0i32;
        for samples in lines.samples.chunks_exact_mut(8 * lines.stride) {
            for x in 0..lines.across {
                let mut block = [0; 64];
                dc = dc.wrapping_add(first.next()?);
                others.read_block(weights, &mut block)?;
                block[0] = (dc << shift).wrapping_add(middle) as i16;
                idct::simple(&mut block);
                idct::put(&block, &mut samples[8 * x..], lines.stride);
                row.count += usize::from(index == 0);
            }
        }
        first.align()?;
        others.align()?;
    }
    Ok(())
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
        let (width, height) = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(width, height)?;
        let mut data = Numbers(data);
        let shift = match data.byte()? {
            1 => 0,
            3 => {
                let shift = data.byte()?;
                data.byte()?;
                shift
            }
            _ => return Err(Error::Unsupported("another version of vMix Video")),
        };
        if shift > 31 {
            return Err(Error::Invalid("the scale of the first coefficients"));
        }
        let quality = i32::from(data.byte()?);
        data.byte()?;
        let scale = match quality {
            ..36 => 1,
            _ => (100 - quality).max(1),
        };
        let weights = INTRA_MATRIX.map(|weight| i32::from(weight) * scale);

        let rows = height.div_ceil(16);
        let mut take_all = || {
            let all = (0..rows).map(|_| {
                let size = data.long()? as usize;
                data.take(size)
            });
            all.collect::<Result<Vec<_>>>()
        };
        let (first, others) = (take_all()?, take_all()?);
        let chroma = ChromaFormat::Yuv422;
        let size = (width.next_multiple_of(16), 16 * rows);
        let mut picture = Picture::new(size.0, size.1, chroma, 3, 0)?;
        let mut all: Vec<_> = first
            .into_iter()
            .zip(others)
            .map(|(first, others)| Row {
                data: [first, others],
                planes: Vec::new(),
                count: 0,
                error: None,
            })
            .collect();
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let stride = plane.width;
            let across = (width >> chroma.shifts(index).0).div_ceil(8);
            for (row, samples) in all.iter_mut().zip(plane.samples.chunks_mut(16 * stride)) {
                row.planes.push(Lines {
                    samples,
                    stride,
                    across,
                });
            }
        }
        parallel::for_each(self.threads, all.iter_mut().collect(), |row| {
            row.error = read_row(row, &weights, shift.into()).err();
        });
        let error = all.iter().find_map(|row| row.error);
        // Cb and Cr of a row come after luma, so it can have errors without missing blocks.
        let missing = all.iter().map(|row| match row.error {
            Some(_) => (width.div_ceil(16) - row.count / 4).max(1),
            None => 0,
        });
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = true;
        info.missing_macroblocks = missing.sum();
        info.is_damaged = error.is_some();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        error.map_or(Ok(()), Err)
    }

    fn reset(&mut self) {}
}
