//! TQI. All pictures are like the key frames of MPEG-1.

use std::sync::Arc;

use super::super::Bytes;
use super::{
    coefficient_codes, new_picture, place, put, read_coefficients, scales, show, transform,
};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::mpeg2::tables::{DC_SIZES_CHROMA, DC_SIZES_LUMA, INTRA_MATRIX};
use crate::output::Output;
use crate::picture::check_size;
use crate::vlc::Vlc;

pub(crate) struct Decoder {
    /// For luma, and for Cb and Cr.
    dc_sizes: [Vlc; 2],
    coefficients: Vlc,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            dc_sizes: [DC_SIZES_LUMA, DC_SIZES_CHROMA].map(Vlc::new),
            coefficients: coefficient_codes(),
        }
    }
}

/// What coefficients are multiplied with.
fn weights(quality: u8) -> [i32; 64] {
    let scale = 5 * (215 - 2 * i64::from(quality));
    let scales = scales();
    let mut weights = std::array::from_fn(|at| {
        let weight = i64::from(scales[at]) * i64::from(INTRA_MATRIX[at]) * scale;
        i32::from(((weight + 32) >> 14) as u16)
    });
    weights[0] = 16;
    weights
}

/// How many zeros there are before a value, and the value.
fn escape(bits: &mut BitReader) -> (usize, i32) {
    let zeros = bits.take(6) as usize;
    let value = match bits.take_signed(8) {
        0 => bits.take(8) as i32,
        -128 => bits.take(8) as i32 - 256,
        value => value,
    };
    (zeros, value)
}

impl Decoder {
    fn read_macroblock(
        &self,
        bits: &mut BitReader,
        weights: &[i32; 64],
        last: &mut [i32; 3],
    ) -> Result<[[u8; 64]; 6]> {
        let mut blocks = [[0; 64]; 6];
        for (index, samples) in blocks.iter_mut().enumerate() {
            let plane = index.saturating_sub(3);
            let size = u32::from(self.dc_sizes[plane.min(1)].read(bits)?);
            let value = bits.take(size) as i32;
            let is_negative = size > 0 && value >> (size - 1) == 0;
            let first = &mut last[plane];
            *first = first.wrapping_add(value - if is_negative { (1 << size) - 1 } else { 0 });
            let mut block = [0; 64];
            block[0] = first.wrapping_mul(weights[0]) as i16;
            read_coefficients(bits, &self.coefficients, weights, &mut block, escape)?;
            *samples = transform(&block);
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
        let size = (bytes.small_word()?.into(), bytes.small_word()?.into());
        let weights = weights(bytes.byte()?);
        bytes.take(3)?;
        check_size(size.0, size.1)?;
        let (across, down) = (size.0.div_ceil(16), size.1.div_ceil(16));
        // Even an empty macroblock has 26 bits.
        if across * down > bytes.0.len() {
            return Err(Error::UnexpectedEnd);
        }
        let words = bytes.0.as_chunks::<4>().0.iter();
        let data: Vec<u8> = words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect();
        let bits = &mut BitReader::new(&data);
        let mut picture = new_picture(size.0, size.1)?;
        let mut last = [0; 3];
        let mut read = 0;
        let mut result = Ok(());
        for index in 0..across * down {
            let blocks = match self.read_macroblock(bits, &weights, &mut last) {
                Ok(blocks) => blocks,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            for (number, samples) in blocks.iter().enumerate() {
                let (plane, place) = place(number, (index % across, index / across));
                put(&mut picture.planes[plane], place, samples);
            }
            read += 1;
        }
        let missing = across * down - read;
        show(Arc::new(picture), size, timestamp, true, missing, output);
        result
    }

    fn reset(&mut self) {}
}
