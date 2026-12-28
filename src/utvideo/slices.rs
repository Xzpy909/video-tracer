//! The parts of planes that do not depend on each other.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::huffyuv::codes::Codes as Table;
use crate::picture::Sample;

/// The largest value of a sample.
const fn most<S>() -> u16 {
    if size_of::<S>() == 1 { 0xff } else { 0x3ff }
}

/// The value in the middle of all values.
const fn middle<S>() -> u16 {
    most::<S>() / 2 + 1
}

/// Adds a difference that is stored without a sign: what is in the middle stands for 0.
pub fn sum<S: Sample>(difference: S, sample: S) -> S {
    add(add(difference, sample.to_word()), middle::<S>())
}

#[inline(always)]
fn add<S: Sample>(difference: S, sample: u16) -> S {
    S::from_word(difference.to_word().wrapping_add(sample) & most::<S>())
}

/// The codes of a plane.
#[derive(Debug, Clone)]
pub enum Codes {
    /// All differences are the same, and nothing is stored for them.
    Same(u16),
    Table(Table),
}

impl Codes {
    /// Takes the length of the code of every value.
    pub fn new(lengths: &[u8]) -> Result<Codes> {
        if let Some(value) = lengths.iter().position(|&length| length == 0) {
            return Ok(Codes::Same(value as u16));
        }
        let wrong = Error::Invalid("the lengths of codes");
        // Values that do not occur have no code.
        let values = 0..lengths.len() as u16;
        let lengths = lengths.iter().copied().zip(values);
        let mut lengths: Vec<_> = lengths.filter(|&(length, _)| length < 255).collect();
        if lengths.iter().any(|&(length, _)| length > 32) {
            return Err(wrong);
        }
        // The longest codes start with the most zeros. Among codes of the same length those of
        // large values do.
        lengths.sort_unstable_by(|a, b| b.cmp(a));
        let mut next = 0u64;
        let mut codes = Vec::with_capacity(lengths.len());
        for (length, value) in lengths {
            let free = 32 - u32::from(length);
            if next >> 32 > 0 || next.trailing_zeros() < free {
                return Err(wrong);
            }
            codes.push(((next >> free) as u32, length, value));
            next += 1 << free;
        }
        match next == 1 << 32 {
            true => Ok(Codes::Table(Table::new(codes.into_iter()))),
            false => Err(wrong),
        }
    }

    pub fn read_slice<S: Sample>(&self, data: &[u8], samples: &mut [S]) -> Result<()> {
        let table = match self {
            Codes::Same(value) => {
                samples.fill(S::from_word(*value));
                return Ok(());
            }
            Codes::Table(table) => table,
        };
        // Four bytes at a time are in the wrong order.
        let mut data = data.to_vec();
        data.resize(data.len().next_multiple_of(4), 0);
        for bytes in data.as_chunks_mut::<4>().0 {
            bytes.reverse();
        }
        let mut bits = BitReader::new(&data);
        for sample in samples {
            *sample = S::from_word(table.read(&mut bits));
        }
        bits.check()
    }
}

/// Reads groups of eight differences. `sizes` tells with three bits how many bits each
/// difference of a group has.
pub fn read_groups<S: Sample>(
    sizes: &[u8],
    mut data: &[u8],
    samples: &mut [S],
    width: usize,
) -> Result<()> {
    // Rows are filled up, but how far is only seen from the number of groups.
    let rows = samples.len() / width;
    let groups = [64, 32, 16, 8].map(|step| width.next_multiple_of(step) / 8);
    let groups = groups
        .into_iter()
        .find(|groups| (3 * groups * rows).div_ceil(8) <= sizes.len());
    let groups = groups.ok_or(Error::UnexpectedEnd)?;
    let sizes = sizes.chunks(3).flat_map(|bytes| {
        let bits = bytes
            .iter()
            .rev()
            .fold(0, |bits, &byte| bits << 8 | u32::from(byte));
        (0..8).map(move |group| bits >> (3 * group) & 7)
    });
    let mut sizes = sizes.map(|size| if size == 0 { 0 } else { size as usize + 1 });
    for row in samples.chunks_exact_mut(width) {
        for group in 0..groups {
            // One byte for each bit of a difference, because there are eight of them.
            let size = sizes.next().unwrap_or(0);
            let (bytes, rest) = data.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
            data = rest;
            let Some(samples) = row.get_mut(8 * group..) else {
                continue;
            };
            let bits = bytes
                .iter()
                .rev()
                .fold(0, |bits, &byte| bits << 8 | u64::from(byte));
            for (place, sample) in samples.iter_mut().take(8).enumerate() {
                *sample = S::from_word(match size {
                    0 => 0,
                    _ => {
                        let value = bits >> (size * place) & ((1 << size) - 1);
                        (value as u16).wrapping_sub(1 << (size - 1)) & most::<S>()
                    }
                });
            }
        }
    }
    Ok(())
}

/// What a sample is expected to be like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prediction {
    /// Samples are stored as they are.
    None,
    /// The sample to the left.
    Left,
    /// The sum of the one to the left and the one above, without the one between them.
    Gradient,
    /// What is in the middle of the left one, the one above, and the sum of `Gradient`.
    Median,
}

impl Prediction {
    /// Turns the differences of a slice into samples.
    pub fn add<S: Sample>(self, samples: &mut [S], width: usize) {
        let first = match self {
            Prediction::None => return,
            // The sample to the left of a row is the last one of the row before.
            Prediction::Left => samples.len(),
            _ => width.min(samples.len()),
        };
        let mut left = middle::<S>();
        for sample in &mut samples[..first] {
            *sample = add(*sample, left);
            left = sample.to_word();
        }
        let is_median = self == Prediction::Median;
        let mut left_above = 0;
        for start in (first..samples.len()).step_by(width) {
            let (above, row) = samples.split_at_mut(start);
            let above = &above[start - width..];
            let mut pairs = row.iter_mut().zip(above);
            if !is_median || start == first {
                // There is nothing to the left.
                if let Some((sample, above)) = pairs.next() {
                    left_above = above.to_word();
                    *sample = add(*sample, left_above);
                    left = sample.to_word();
                }
            }
            for (sample, above) in pairs {
                let above = above.to_word();
                let gradient = left.wrapping_add(above).wrapping_sub(left_above) & most::<S>();
                let expected = match is_median {
                    true => left.max(above).min(left.min(above).max(gradient)),
                    false => gradient,
                };
                *sample = add(*sample, expected);
                (left, left_above) = (sample.to_word(), above);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_codes_come_first() {
        let codes = Codes::new(&[2, 255, 3, 1, 3]).unwrap();
        // 000 for the last one, then 001, 01 and 1.
        let mut samples = [0u8; 4];
        let data = [0, 0, 0, 0b0000_0101];
        codes.read_slice(&data, &mut samples[..3]).unwrap();
        assert_eq!(samples, [4, 2, 0, 0]);
        assert!(Codes::new(&[2, 255, 2, 1, 3]).is_err());
        assert!(Codes::new(&[1, 255]).is_err());
        assert!(matches!(Codes::new(&[7, 0, 3]), Ok(Codes::Same(1))));
    }

    #[test]
    fn samples_come_from_their_neighbors() {
        let mut samples = [2u8, 1, 5, 0, 1, 255];
        Prediction::Left.add(&mut samples, 3);
        assert_eq!(samples, [130, 131, 136, 136, 137, 136]);
        let mut samples = [2u8, 1, 5, 0, 1, 255];
        Prediction::Gradient.add(&mut samples, 3);
        assert_eq!(samples, [130, 131, 136, 130, 132, 136]);
        let mut samples = [2u8, 1, 5, 0, 1, 255];
        Prediction::Median.add(&mut samples, 3);
        assert_eq!(samples, [130, 131, 136, 130, 132, 135]);
    }
}
