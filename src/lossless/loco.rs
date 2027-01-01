//! LOCO. Samples are predicted from those around them, and the differences have codes whose
//! length follows the last few.

use super::{Lossless, Read, rgb, turn_over, yuv};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::FrameInfo;
use crate::picture::{ChromaFormat, Picture, Plane};

#[derive(Default)]
pub(crate) struct Loco {
    setup: Option<Setup>,
}

#[derive(Debug, Clone, Copy)]
struct Setup {
    kind: u32,
    /// How much is added to each difference that is not 0, as the encoder left it out.
    loss: u32,
}

/// Reads differences.
struct Differences<'a> {
    bits: BitReader<'a>,
    loss: u32,
    /// How many zeros are still to come.
    zeros: u32,
    /// Runs of zeros are only stored as such if they saved enough so far.
    saved: i64,
    zeros_without_run: i64,
    sum: u32,
    count: u32,
}

/// Counts zeros before a one, and then takes `more` bits.
#[inline(always)]
fn read_code(bits: &mut BitReader, more: u32) -> Result<u32> {
    let mut zeros = 0;
    loop {
        let count = bits.peek(32).leading_zeros();
        zeros += count;
        bits.skip(count);
        if count < 32 {
            break;
        }
        bits.check()?;
    }
    bits.skip(1);
    Ok((zeros << more) + bits.take(more))
}

impl<'a> Differences<'a> {
    fn new(data: &'a [u8], loss: u32) -> Differences<'a> {
        Differences {
            bits: BitReader::new(data),
            loss,
            zeros: 0,
            saved: 0,
            zeros_without_run: 0,
            sum: 8,
            count: 1,
        }
    }

    /// Takes note of the size of a difference.
    #[inline(always)]
    fn add(&mut self, size: u32) {
        self.sum = self.sum.saturating_add(size);
        self.count += 1;
        if self.count == 16 {
            self.sum /= 2;
            self.count = 8;
        }
    }

    #[inline(always)]
    fn next(&mut self) -> Result<u8> {
        if self.zeros > 0 {
            self.zeros -= 1;
            self.add(0);
            return Ok(0);
        }
        let more = (0..9).find(|&more| self.sum <= self.count << more);
        let value = read_code(&mut self.bits, more.unwrap_or(9))?;
        self.add(value.div_ceil(2));
        if value == 0 {
            if self.saved >= 0 {
                self.zeros = read_code(&mut self.bits, 2)?;
                match self.zeros {
                    0 | 1 => self.saved -= 3,
                    zeros => self.saved += i64::from(zeros) + 1,
                }
            } else {
                self.zeros_without_run += 1;
            }
            return Ok(0);
        }
        match self.zeros_without_run {
            0 => {}
            1 | 2 => self.saved -= 3,
            zeros => self.saved += zeros,
        }
        self.zeros_without_run = 0;
        let size = ((value >> 1) + self.loss) as u8;
        Ok(if value & 1 > 0 { !size } else { size })
    }
}

/// Reads a plane and returns what comes after it.
fn read_plane<'a>(data: &'a [u8], plane: &mut Plane<u8>, loss: u32) -> Result<&'a [u8]> {
    let mut differences = Differences::new(data, loss);
    let width = plane.width;
    for at in 0..plane.samples.len() {
        let difference = differences.next()?;
        let samples = &plane.samples;
        let expected = match (at % width, at / width) {
            (0, 0) => 0x80,
            (_, 0) => samples[at - 1],
            (0, _) => samples[at - width],
            _ => {
                let (left, above) = (samples[at - 1], samples[at - width]);
                let sum = i16::from(left) + i16::from(above) - i16::from(samples[at - width - 1]);
                let [low, high] = [left.min(above), left.max(above)];
                sum.clamp(low.into(), high.into()) as u8
            }
        };
        plane.samples[at] = expected.wrapping_add(difference);
        if at % width == width - 1 {
            differences.bits.check()?;
        }
    }
    let end = differences.bits.position().div_ceil(8);
    Ok(&data[end..])
}

/// If the width is odd, encoders forget that there is a gap after each row, and so each one
/// starts a sample later than the one before.
fn straighten(plane: &mut Plane<u8>) {
    let width = plane.width;
    for at in 0..plane.samples.len() {
        if let Some(&sample) = plane.samples.get(at + at / width) {
            plane.samples[at] = sample;
        }
    }
}

impl Lossless for Loco {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let &[version, kind, loss] = config
            .as_chunks()
            .0
            .first_chunk::<3>()
            .ok_or(Error::UnexpectedEnd)?;
        let loss = match u32::from_le_bytes(version) {
            1 => 0,
            _ => u32::from_le_bytes(loss),
        };
        if loss > 1 << 16 {
            return Err(Error::Invalid("the amount of loss"));
        }
        // Negative ones mean the same as positive ones.
        let kind = i32::from_le_bytes(kind);
        let kind = match kind {
            -3..=-1 => [1, 3, 4][(-kind - 1) as usize],
            -4 => 5,
            1..=5 => kind as u32,
            _ => return Err(Error::Unsupported("this kind of samples")),
        };
        self.setup = Some(Setup { kind, loss });
        Ok(())
    }

    fn read(&self, data: &[u8], size: (usize, usize), info: &mut FrameInfo) -> Result<Read> {
        let Setup { kind, loss } = self.setup.ok_or(Error::Missing("the configuration"))?;
        let (mut picture, order) = match kind {
            1 | 2 => (yuv(size, ChromaFormat::Yuv422)?, &[0, 1, 2][..]),
            5 => (yuv(size, ChromaFormat::Yuv420)?, &[0, 2, 1][..]),
            _ => {
                info.color = rgb();
                let planes = if kind == 4 { 4 } else { 3 };
                let picture = Picture::tight(size.0, size.1, ChromaFormat::Yuv444, planes, 0)?;
                // Blue, green and red.
                (picture, &[1, 0, 2, 3][..planes])
            }
        };
        let mut data = data;
        let mut result = Ok(());
        for &plane in order {
            match read_plane(data, &mut picture.planes[plane], loss) {
                Ok(rest) => data = rest,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        if kind == 3 && size.0 % 2 == 1 {
            picture.planes.iter_mut().for_each(straighten);
        }
        if matches!(kind, 3 | 4) {
            turn_over(&mut picture);
        }
        if kind == 4 {
            info.alpha_depth = 8;
        }
        Ok((picture, result))
    }
}

/// How many bytes a plane with so many samples takes.
#[cfg(test)]
pub(super) fn measure(data: &[u8], samples: usize, loss: u32) -> usize {
    let mut differences = Differences::new(data, loss);
    (0..samples).for_each(|_| _ = differences.next().unwrap());
    differences.bits.check().unwrap();
    differences.bits.position().div_ceil(8)
}
