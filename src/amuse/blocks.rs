//! Pictures in blocks, which are stored with a transform as in JPEG.

use crate::error::{Error, Result};
use crate::idct::{self, Block};
use crate::inflate::Bits;
use crate::mjpeg::WEIGHTS;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::scan::ZIGZAG;

/// What comes before the blocks of a picture.
struct Header {
    /// The size that is stored.
    size: (usize, usize),
    /// The values of a row of blocks are mixed: first the same one of each, then the next.
    is_mixed: bool,
    has_motion: bool,
    quality: u32,
    sizes: [usize; 3],
}

impl Header {
    fn read(data: &mut &[u8], (width, height): (usize, usize)) -> Result<Header> {
        let mut number = || super::number(data).map(|number| number as i32);
        let (wide, high) = (number()?, number()?);
        let size = (wide.unsigned_abs() as usize, high.unsigned_abs() as usize);
        let fits = size.0.is_multiple_of(8) && size.1.is_multiple_of(8);
        if size.0 < width || size.1 < height || !fits {
            return Err(Error::Invalid("the size of the picture"));
        }
        check_size(size.0, size.1)?;
        let quality = number()?;
        if !(0..=100).contains(&quality) {
            return Err(Error::Invalid("the quality"));
        }
        let mut sizes = [0; 3];
        for size in &mut sizes {
            *size = usize::try_from(number()?).map_err(|_| Error::UnexpectedEnd)?;
        }
        Ok(Header {
            size,
            is_mixed: high < 0,
            has_motion: wide < 0,
            quality: quality as u32,
            sizes,
        })
    }

    /// The weight of each value, in the order of the data. Rows are upside down, which changes
    /// the sign of every second one.
    fn weights(&self, is_luma: bool, is_key: bool) -> [i32; 64] {
        let scale = (2.0 * f64::from(self.quality) - 100.0) / 100.0;
        let factor = 1.0 - scale.abs();
        let is_flat = !is_key && self.has_motion;
        std::array::from_fn(|number| {
            let place = usize::from(ZIGZAG[number]);
            let base = WEIGHTS[usize::from(!is_luma)][place % 8 * 8 + place / 8];
            let weight = match (is_flat, scale >= 0.0) {
                (true, true) => 16.0 * factor,
                (true, false) => 16.0 - scale * 32.0,
                (false, true) => f64::from(base) * factor,
                (false, false) => 255.0 - f64::from(255 - base) * factor,
            };
            let weight = weight.max(1.0) as i32;
            if place / 8 % 2 > 0 { -weight } else { weight }
        })
    }
}

/// A value, and how many zeros come after it.
struct Code {
    value: i32,
    zeros: usize,
    /// It is not one of the codes for zeros.
    is_value: bool,
}

/// Runs of zeros have other lengths if values of blocks are mixed.
fn read_code(bits: &mut Bits, is_mixed: bool) -> Result<Code> {
    let next = bits.peek(5);
    let (length, taken) = match next & 15 {
        1 | 9 => (1, 3),
        5 | 13 => (2, 3),
        2 => (3, 4),
        6 => (4, 4),
        10 => (5, 4),
        14 => (6, 4),
        3 => (7, 4),
        7 => (8, 4),
        11 => (9, 4),
        15 => (10 + (next as u32 >> 4), 5),
        _ => {
            bits.number(3)?;
            let zeros = match (next & 4 != 0, is_mixed) {
                (true, false) => bits.number(10)?,
                (false, false) => bits.number(4)?,
                (false, true) => 0,
                (true, true) => match bits.number(4)? {
                    0 => bits.number(10)?,
                    1 => bits.number(16)?,
                    zeros => zeros,
                },
            };
            return Ok(Code {
                value: 0,
                zeros,
                is_value: false,
            });
        }
    };
    bits.number(taken)?;
    let value = bits.number(length)? as i32;
    let middle = 1 << (length - 1);
    Ok(Code {
        value: if value < middle {
            -middle - value
        } else {
            value
        },
        zeros: 0,
        is_value: true,
    })
}

/// Reads the values of the blocks of a plane.
struct Values<'a> {
    bits: Bits<'a>,
    weights: [i32; 64],
    is_mixed: bool,
    is_key: bool,
    /// How many zeros are left.
    zeros: usize,
    /// The last average of a block.
    average: i32,
}

impl Values<'_> {
    /// Reads a value of a block. Returns it with its weight, and whether there was a code for it.
    #[inline(always)]
    fn next(&mut self, number: usize) -> Result<(i16, bool)> {
        let (mut value, mut is_value) = (0, false);
        if self.zeros > 0 {
            self.zeros -= 1;
        } else {
            let code = read_code(&mut self.bits, self.is_mixed)?;
            (value, self.zeros, is_value) = (code.value, code.zeros, code.is_value);
        }
        if number == 0 && self.is_key {
            self.average = self.average.wrapping_add(value);
            value = self.average;
        }
        Ok((value.wrapping_mul(self.weights[number]) as i16, is_value))
    }

    /// Fills a row of blocks, and tells which ones have any values.
    fn read_row(&mut self, blocks: &mut [Block], has_values: &mut [bool]) -> Result<()> {
        blocks.fill([0; 64]);
        has_values.fill(false);
        if self.is_mixed {
            for (number, &place) in ZIGZAG.iter().enumerate() {
                for (block, has_values) in blocks.iter_mut().zip(&mut *has_values) {
                    let (value, is_value) = self.next(number)?;
                    block[usize::from(place)] = value;
                    *has_values |= is_value;
                }
            }
            return Ok(());
        }
        for (block, has_values) in blocks.iter_mut().zip(has_values) {
            for (number, &place) in ZIGZAG.iter().enumerate() {
                let (value, is_value) = self.next(number)?;
                block[usize::from(place)] = value;
                *has_values |= is_value;
            }
        }
        Ok(())
    }
}

/// How blocks of the last picture moved, for every 16 columns and rows.
struct Motion {
    vectors: Vec<(i32, i32)>,
}

impl Motion {
    fn read(data: &[u8], (width, height): (usize, usize)) -> Result<(Motion, &[u8])> {
        let mut bits = Bits::new(data);
        let count = width.div_ceil(16) * height.div_ceil(16);
        let mut read = || -> Result<Vec<i32>> {
            let mut values = vec![0; count];
            let mut number = 0;
            while number < count {
                let code = read_code(&mut bits, true)?;
                values[number] = code.value;
                number += 1 + code.zeros;
            }
            Ok(values)
        };
        let (x, y) = (read()?, read()?);
        if bits.left() == 0 {
            return Err(Error::UnexpectedEnd);
        }
        let taken = (8 * data.len() - bits.left()) / 8 + 1;
        let vectors = x.into_iter().zip(y).collect();
        Ok((Motion { vectors }, &data[taken..]))
    }
}

/// Copies a block of the last picture to this place in another one.
fn copy(
    plane: &mut Plane<u8>,
    last: &Plane<u8>,
    (x, y): (usize, usize),
    vector: (i32, i32),
) -> Result<()> {
    const ERROR: Error = Error::Invalid("the place of a block in the last picture");
    let (from_x, from_y) = (x as i32 + vector.0, y as i32 - vector.1);
    let from_x = usize::try_from(from_x).map_err(|_| ERROR)?;
    let from_y = usize::try_from(from_y).map_err(|_| ERROR)?;
    if from_x + 8 > last.width || (from_y + 8) * last.width > last.samples.len() {
        return Err(ERROR);
    }
    for row in 0..8 {
        let to = (y + row) * plane.width + x;
        let from = &last.samples[(from_y + row) * last.width + from_x..][..8];
        plane.samples[to..to + 8].copy_from_slice(from);
    }
    Ok(())
}

/// Decodes a plane, whose blocks start at the bottom.
fn read_plane(
    mut values: Values,
    offset: i16,
    shift: usize,
    plane: &mut Plane<u8>,
    last: Option<&Plane<u8>>,
    motion: Option<(&Motion, usize)>,
) -> Result<()> {
    let stride = plane.width;
    let (columns, rows) = (stride / 8, plane.samples.len() / stride / 8);
    let mut blocks = vec![[0; 64]; columns];
    let mut has_values = vec![false; columns];
    for row in 0..rows {
        let y = (rows - 1 - row) * 8;
        values.read_row(&mut blocks, &mut has_values)?;
        for (column, (block, &has_values)) in blocks.iter_mut().zip(&has_values).enumerate() {
            let start = y * stride + 8 * column;
            if last.is_none() {
                block[0] = block[0].wrapping_add(offset);
                idct::simple(block);
                idct::put(block, &mut plane.samples[start..], stride);
                continue;
            }
            let vector = match motion {
                Some((motion, columns)) => {
                    let place = (row >> shift) * columns + (column >> shift);
                    Some(motion.vectors.get(place).copied().unwrap_or_default())
                }
                None => None,
            };
            if let (Some(vector), Some(last)) = (vector, last) {
                if vector.0 < -32 {
                    if has_values {
                        idct::simple(block);
                        idct::put(block, &mut plane.samples[start..], stride);
                    }
                    continue;
                }
                let divisor = if shift == 0 { 2 } else { 1 };
                let vector = (vector.0 / divisor, vector.1 / divisor);
                copy(plane, last, (8 * column, y), vector)?;
            }
            if has_values {
                idct::simple(block);
                if vector.is_some() {
                    for value in block.iter_mut() {
                        *value = value.wrapping_add(1) & !3;
                    }
                }
                idct::add(block, &mut plane.samples[start..], stride);
            }
        }
    }
    Ok(())
}

/// Makes a picture. `is_signed` is for versions without an offset for all samples.
pub(super) fn read(
    mut data: &[u8],
    size: (usize, usize),
    is_signed: bool,
    last: Option<&Picture<u8>>,
) -> Result<(Picture<u8>, Result<()>)> {
    let header = Header::read(&mut data, size)?;
    let (width, height) = header.size;
    let mut picture = match last {
        Some(last)
            if last.planes[0].width != width || last.planes[0].samples.len() != width * height =>
        {
            return Err(Error::Invalid("the size of the picture changes"));
        }
        // Blocks that are not stored stay as they are.
        Some(last) => last.clone(),
        None => Picture::tight(width, height, ChromaFormat::Yuv420, 3, 0x80)?,
    };
    let all = header
        .sizes
        .iter()
        .try_fold(0, |all: usize, &size| all.checked_add(size));
    let all = all
        .filter(|all| *all <= data.len())
        .ok_or(Error::UnexpectedEnd)?;
    let motion = match last.is_some() && header.has_motion {
        true => Some(Motion::read(&data[..data.len() - all], header.size)?),
        false => None,
    };
    if let Some((_, rest)) = &motion {
        // The planes come after the vectors. What is behind them has no meaning.
        data = &data[data.len() - all - rest.len()..];
    }
    let mut result = Ok(());
    for (&size, plane) in header.sizes.iter().zip([0, 2, 1]) {
        let (own, rest) = data.split_at(size);
        data = rest;
        let values = Values {
            bits: Bits::new(own),
            weights: header.weights(plane == 0, last.is_none()),
            is_mixed: header.is_mixed,
            is_key: last.is_none(),
            zeros: 0,
            average: 0,
        };
        let new = read_plane(
            values,
            if is_signed { 0 } else { 1024 },
            usize::from(plane == 0),
            &mut picture.planes[plane],
            last.map(|last| &last.planes[plane]),
            motion.as_ref().map(|(motion, _)| (motion, width / 16)),
        );
        result = result.and(new);
    }
    Ok((picture, result))
}
