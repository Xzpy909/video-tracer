//! TrueMotion 2 Real Time. Each picture stands on its own, and each sample is stored as the
//! difference to another one, with a few bits that are always as many.

use super::{read_header, show};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::Bits;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// What the numbers in the stream stand for, if they have 2, 3 or 4 bits.
const STEPS: [&[i32]; 3] = [
    &[5, -7, 36, -36],
    &[2, -3, 8, -8, 18, -18, 36, -36],
    &[
        1, -1, 2, -3, 8, -8, 18, -18, 36, -36, 54, -54, 96, -96, 144, -144,
    ],
];

#[derive(Default)]
pub(crate) struct Decoder;

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (header, data) = read_header(data)?;
        let size = u32::from(header[1]);
        let steps = match size {
            2..=4 => STEPS[size as usize - 2],
            _ => return Err(Error::Invalid("the number of bits for a sample")),
        };
        // Only every second sample of a row may be there.
        let step = if header[3] > 0 { 2 } else { 1 };
        let [height, width] =
            [5, 7].map(|at| usize::from(u16::from_le_bytes([header[at], header[at + 1]])));
        check_size(width, height)?;
        if width % 4 > 0 || height % 4 > 0 {
            return Err(Error::Unsupported("sizes that do not fit the chroma"));
        }
        if width.div_ceil(step) * height * size as usize > 8 * data.len() {
            return Err(Error::UnexpectedEnd);
        }
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv410, 3, 128)?;
        // The size of the data is not needed.
        let mut data = data.get(4..).ok_or(Error::UnexpectedEnd)?.to_vec();
        // Some files lack the last few bits, which are zeros then.
        data.extend([0; 4]);
        let result = read_samples(Bits::new(&data), &mut picture, steps, step);
        show(picture, None, timestamp, (true, result.is_err()), output);
        result
    }

    fn reset(&mut self) {}
}

/// Only every `step`th sample is there, and comes that many times.
fn read_samples(
    mut bits: Bits,
    picture: &mut Picture<u8>,
    steps: &[i32],
    step: usize,
) -> Result<()> {
    let size = steps.len().ilog2();
    for (index, plane) in picture.planes.iter_mut().enumerate() {
        let mut above = vec![if index == 0 { 0 } else { 128 }; plane.width];
        for row in plane.samples.chunks_exact_mut(plane.width) {
            let mut difference = 0;
            for (samples, above) in row.chunks_mut(step).zip(&mut above) {
                difference += steps[bits.number(size)?];
                let sample = (*above + difference).clamp(0, 255);
                *above = sample;
                // At the end there is more contrast.
                samples.fill(match index {
                    0 => (sample + (sample - 128) / 3).clamp(0, 255) as u8,
                    _ => (sample + (sample - 128) / 8) as u8,
                });
            }
        }
    }
    Ok(())
}
