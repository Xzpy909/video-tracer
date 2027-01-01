//! TGQ. Each macroblock has its own size in bytes, and a simple code for its coefficients.

use std::sync::Arc;

use super::super::Bytes;
use super::{Block, PREAMBLE, new_picture, place, put, scales, show, transform};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::Bits;
use crate::output::Output;
use crate::picture::{Picture, check_size};
use crate::scan::ZIGZAG;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    last: Option<Arc<Picture<u8>>>,
}

/// What coefficients are multiplied with. The quality goes up to 100.
fn weights(quality: u8) -> [i32; 64] {
    let quality = 100 - i32::from(quality);
    let (slope, first) = (14 * quality / 100 + 1, 11 * quality / 100 + 4);
    let scales = scales();
    std::array::from_fn(|at| {
        let distance = (at / 8 + at % 8) as i32;
        ((slope * distance / 14 + first) * scales[at]) >> 10
    })
}

fn signed(value: usize, bits: u32) -> i32 {
    let value = value as i32;
    let size = 1 << bits;
    if value < size / 2 {
        value
    } else {
        value - size
    }
}

fn read_block(bits: &mut Bits, weights: &[i32; 64]) -> Result<Block> {
    let mut block = [0; 64];
    let first = signed(bits.number(8)?, 8) * weights[0] + 2048;
    block[0] = first as i16;
    let mut at = 1;
    while at < 64 {
        let value = match bits.number(2)? {
            0 => {
                // One zero or two.
                at += if bits.bit()? { 2 } else { 1 };
                continue;
            }
            1 => {
                at += bits.number(6)?;
                continue;
            }
            2 => match bits.bit()? {
                true => -1,
                false => 1,
            },
            _ => match bits.number(6)? {
                0x3f => signed(bits.number(8)?, 8),
                value => signed(value, 6),
            },
        };
        let place = usize::from(ZIGZAG[at]);
        block[place] = (value * weights[place]) as i16;
        at += 1;
    }
    match at {
        64 => Ok(block),
        _ => Err(Error::Invalid("too many coefficients")),
    }
}

/// Copies a macroblock from the last picture.
fn copy(
    picture: &mut Picture<u8>,
    last: &Picture<u8>,
    (x, y): (usize, usize),
    (from_x, from_y): (usize, usize),
) {
    for (index, (plane, last)) in picture.planes.iter_mut().zip(&last.planes).enumerate() {
        let shift = index.min(1);
        let size = 16 >> shift;
        for row in 0..size {
            let from = ((from_y >> shift) + row) * plane.width + (from_x >> shift);
            let to = (((16 * y) >> shift) + row) * plane.width + ((16 * x) >> shift);
            plane.samples[to..][..size].copy_from_slice(&last.samples[from..][..size]);
        }
    }
}

impl Decoder {
    /// Returns whether the macroblock does not depend on the last picture.
    fn read_macroblock(
        &self,
        bytes: &mut Bytes,
        weights: &[i32; 64],
        picture: &mut Picture<u8>,
        at: (usize, usize),
    ) -> Result<bool> {
        let kind = bytes.byte()?;
        let firsts = match kind {
            1 => {
                let vector = bytes.byte()?;
                let last = self.last.as_ref();
                let last = last.ok_or(Error::Missing("the picture before"))?;
                let size = self.size.unwrap_or_default();
                let from = |at: usize, number: u8, size: usize| {
                    let place = (16 * at).checked_add_signed(-signed(number.into(), 4) as isize);
                    let place = place.filter(|place| place + 16 <= size);
                    place.ok_or(Error::Invalid("a vector outside of the picture"))
                };
                let from = (
                    from(at.0, vector >> 4, size.0)?,
                    from(at.1, vector & 15, size.1)?,
                );
                copy(picture, last, at, from);
                return Ok(false);
            }
            // There are only the first coefficients here.
            3 => {
                let [luma, cb, cr] = bytes.array()?;
                [luma, luma, luma, luma, cb, cr]
            }
            6 => bytes.array()?,
            12 => {
                let values: [u8; 12] = bytes.array()?;
                std::array::from_fn(|index| values[2 * index])
            }
            ..=12 => return Err(Error::Unsupported("another kind of macroblock")),
            size => {
                // At the end of the picture it can be larger than what is left.
                let size = usize::from(size).min(bytes.0.len());
                let bits = &mut Bits::new(bytes.take(size)?);
                for index in 0..6 {
                    let (plane, place) = place(index, at);
                    let samples = transform(&read_block(bits, weights)?);
                    put(&mut picture.planes[plane], place, &samples);
                }
                return Ok(true);
            }
        };
        for (index, first) in firsts.into_iter().enumerate() {
            let value = signed(first.into(), 8) * weights[0] + 2056;
            let sample = (value >> 4).clamp(0, 255) as u8;
            let (plane, place) = place(index, at);
            put(&mut picture.planes[plane], place, &[sample; 64]);
        }
        Ok(true)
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
        let mut bytes = Bytes(data);
        let preamble: [u8; PREAMBLE] = bytes.array()?;
        // Some consoles have the most significant byte first.
        let is_large = u32::from_le_bytes(preamble[4..].try_into().unwrap()) > 0xf_ffff;
        let mut next = || match is_large {
            true => bytes.word(),
            false => bytes.small_word(),
        };
        let size = (usize::from(next()?), usize::from(next()?));
        check_size(size.0, size.1)?;
        let weights = weights(bytes.byte()?);
        bytes.take(3)?;
        let (across, down) = (size.0.div_ceil(16), size.1.div_ceil(16));
        if across * down > bytes.0.len() {
            return Err(Error::UnexpectedEnd);
        }
        if self.size != Some(size) {
            self.last = None;
        }
        self.size = Some(size);
        let mut picture = match &self.last {
            Some(last) => Picture::clone(last),
            None => new_picture(size.0, size.1)?,
        };
        let mut is_key = true;
        let mut read = 0;
        let mut result = Ok(());
        for index in 0..across * down {
            let at = (index % across, index / across);
            match self.read_macroblock(&mut bytes, &weights, &mut picture, at) {
                Ok(is_new) => is_key &= is_new,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
            read += 1;
        }
        let picture = Arc::new(picture);
        self.last = Some(picture.clone());
        let missing = across * down - read;
        show(picture, size, timestamp, is_key, missing, output);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
