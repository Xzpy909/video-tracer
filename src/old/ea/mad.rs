//! MAD, which is a simpler MPEG-1. The blocks of a macroblock are either new or moved ones from
//! the last picture.

use std::sync::Arc;

use super::super::Bytes;
use super::{
    coefficient_codes, new_picture, place, put, read_coefficients, scales, show, transform,
};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::mpeg2::tables::INTRA_MATRIX;
use crate::output::Output;
use crate::picture::{Picture, Plane, check_size};
use crate::vlc::Vlc;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    last: Option<Arc<Picture<u8>>>,
    coefficients: Vlc,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            last: None,
            coefficients: coefficient_codes(),
        }
    }
}

/// What coefficients are multiplied with.
fn weights(quantizer: u8) -> [i32; 64] {
    let scales = scales();
    let mut weights = std::array::from_fn(|at| {
        let weight = scales[at] * i32::from(INTRA_MATRIX[at]) * i32::from(quantizer);
        i32::from(((weight + 32) >> 10) as i16)
    });
    weights[0] = 16;
    weights
}

/// Reads a number from -16 to 16.
fn read_number(bits: &mut BitReader) -> i32 {
    if !bits.flag() {
        return 0;
    }
    let first = if bits.flag() { -16 } else { 1 };
    first + bits.take(4) as i32
}

/// How many zeros there are before a value, and the value.
fn escape(bits: &mut BitReader) -> (usize, i32) {
    let value = bits.take_signed(10);
    (bits.take(6) as usize, value)
}

/// Takes a block from the last picture. Outside of it the samples at its edges go on.
fn moved(last: &Plane<u8>, (x, y): (usize, usize), vector: (i32, i32), add: i32) -> [u8; 64] {
    let (left, top) = (x as i32 + vector.0, y as i32 + vector.1);
    std::array::from_fn(|at| {
        let x = (left + at as i32 % 8).clamp(0, last.width as i32 - 1) as usize;
        let y = (top + at as i32 / 8).clamp(0, last.height as i32 - 1) as usize;
        (i32::from(last.samples[y * last.width + x]) + add).clamp(0, 255) as u8
    })
}

impl Decoder {
    fn read_macroblock(
        &self,
        bits: &mut BitReader,
        weights: &[i32; 64],
        last: Option<&Picture<u8>>,
        at: (usize, usize),
    ) -> Result<[[u8; 64]; 6]> {
        // Which blocks are moved.
        let mut are_moved = 0;
        let mut vector = (0, 0);
        if last.is_some() {
            let is_mixed = match bits.flag() {
                true => Some(false),
                false => bits.flag().then_some(true),
            };
            if let Some(is_mixed) = is_mixed {
                are_moved = if is_mixed { bits.take(6) } else { 63 };
                vector = (read_number(bits), read_number(bits));
            }
        }
        let mut blocks = [[0; 64]; 6];
        for (index, samples) in blocks.iter_mut().enumerate() {
            *samples = match last.filter(|_| are_moved >> index & 1 > 0) {
                Some(last) => {
                    let add = 2 * read_number(bits);
                    bits.check()?;
                    let (plane, place) = place(index, at);
                    let vector = match plane {
                        0 => vector,
                        _ => (vector.0 / 2, vector.1 / 2),
                    };
                    moved(&last.planes[plane], place, vector, add)
                }
                None => {
                    let mut block = [0; 64];
                    block[0] = ((128 + bits.take_signed(8)) * weights[0]) as i16;
                    read_coefficients(bits, &self.coefficients, weights, &mut block, escape)?;
                    transform(&block)
                }
            };
        }
        Ok(blocks)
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
        let name: [u8; 4] = bytes.array()?;
        let is_key = !matches!(&name, b"MADm" | b"MADe");
        // The size of the chunk, and how long a picture is shown.
        bytes.take(12)?;
        let size = (bytes.small_word()?.into(), bytes.small_word()?.into());
        bytes.take(1)?;
        let weights = weights(bytes.byte()?);
        bytes.take(2)?;
        check_size(size.0, size.1)?;
        let (across, down) = (size.0.div_ceil(16), size.1.div_ceil(16));
        // The smallest macroblock has nine bits.
        if across * down > bytes.0.len() {
            return Err(Error::UnexpectedEnd);
        }
        if self.size != Some(size) {
            self.last = None;
        }
        self.size = Some(size);
        let is_lost = !is_key && self.last.is_none();
        let last = match &self.last {
            Some(last) => last.clone(),
            None => Arc::new(new_picture(size.0, size.1)?),
        };
        let mut picture = Picture::clone(&last);
        let words = bytes.0.as_chunks::<2>().0.iter();
        let data: Vec<u8> = words.flat_map(|&[a, b]| [b, a]).collect();
        let bits = &mut BitReader::new(&data);
        let mut read = 0;
        let mut result = match is_lost {
            true => Err(Error::Missing("the picture before")),
            false => Ok(()),
        };
        for index in 0..across * down {
            let at = (index % across, index / across);
            let from = (!is_key).then_some(&*last);
            let blocks = match self.read_macroblock(bits, &weights, from, at) {
                Ok(blocks) => blocks,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            for (number, samples) in blocks.iter().enumerate() {
                let (plane, place) = place(number, at);
                put(&mut picture.planes[plane], place, samples);
            }
            read += 1;
        }
        let picture = Arc::new(picture);
        // No other picture depends on these.
        if name != *b"MADe" {
            self.last = Some(picture.clone());
        }
        let missing = if is_lost {
            across * down
        } else {
            across * down - read
        };
        show(picture, size, timestamp, is_key, missing, output);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
