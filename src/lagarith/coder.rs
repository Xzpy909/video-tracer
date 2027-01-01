//! The numbers in the data. They are coded with ranges, so that one which occurs often needs
//! less than a bit.

use crate::bits::BitReader;
use crate::error::{Error, Result};

/// The most bits that the sum of all frequencies can have.
const MOST_SCALE: u32 = 23;

/// How many bits the first look at a number takes.
const FIRST_BITS: u32 = 10;

/// How many bits may be missing at the end. The last ones make no difference, so encoders can
/// leave them out.
const MOST_MISSING: usize = 40;

/// Reads a number of up to 31 bits. In front of it is how many bits it has, in Fibonacci
/// coding.
fn read_number(bits: &mut BitReader) -> Result<u32> {
    let wrong = Error::Invalid("a frequency");
    // Every bit stands for a Fibonacci number, and two ones in a row are the end.
    let (mut weight, mut next) = (1, 2);
    let mut sum = 0u32;
    let mut was_set = false;
    for _ in 0..8 {
        let is_set = bits.flag();
        if is_set && was_set {
            let count = sum - 1;
            if count > 31 {
                return Err(wrong);
            }
            // The first bit is always 1, and not stored. Zero can be stored too.
            return Ok((1 << count | bits.take(count)) - 1);
        }
        if is_set {
            sum += weight;
        }
        was_set = is_set;
        (weight, next) = (next, weight + next);
    }
    Err(wrong)
}

/// Reads how often each value occurs.
fn read_frequencies(bits: &mut BitReader) -> Result<[u32; 256]> {
    let mut frequencies = [0; 256];
    let mut value = 0;
    while value < 256 {
        frequencies[value] = read_number(bits)?;
        value += 1;
        if frequencies[value - 1] == 0 {
            // How many more there are that do not occur.
            value += read_number(bits)? as usize;
        }
    }
    bits.check()?;
    Ok(frequencies)
}

/// Makes the sum of all frequencies a power of two, and returns which one.
fn scale(frequencies: &mut [u32; 256]) -> Result<u32> {
    let wrong = Error::Invalid("the sum of the frequencies");
    let sum: u64 = frequencies
        .iter()
        .map(|&frequency| u64::from(frequency))
        .sum();
    if sum == 0 || sum > 1 << MOST_SCALE {
        return Err(wrong);
    }
    let target = sum.next_power_of_two() as u32;
    if u64::from(target) != sum {
        // The encoder does this with floating-point numbers too, and it has to be rounded in
        // the same way.
        let factor = f64::from(target) / sum as f64;
        for frequency in frequencies.iter_mut() {
            *frequency = (f64::from(*frequency) * factor) as u32;
        }
        // What is missing because of that goes to the first half of the values in turn.
        let sum: u32 = frequencies.iter().sum();
        let mut missing = target.checked_sub(sum).ok_or(wrong)?;
        let (first, _) = frequencies.split_at_mut(128);
        if first.iter().all(|&frequency| frequency == 0) {
            return Err(wrong);
        }
        while missing > 0 {
            for frequency in first.iter_mut().filter(|frequency| **frequency > 0) {
                if missing > 0 {
                    *frequency += 1;
                    missing -= 1;
                }
            }
        }
    }
    Ok(target.trailing_zeros())
}

/// Decodes the values of a plane.
#[derive(Debug, Clone)]
pub struct Coder<'a> {
    bits: BitReader<'a>,
    /// The number of bits of `bits`.
    end: usize,
    low: u32,
    range: u32,
    /// The sum of all frequencies, as a power of two.
    scale: u32,
    /// The sum of the frequencies of all smaller values.
    sums: [u32; 257],
    /// For the first bits of a place between 0 and the sum of all frequencies, the smallest
    /// value that can be there.
    starts: Vec<u8>,
    /// How many bits come after these.
    rest: u32,
}

impl<'a> Coder<'a> {
    /// Takes the frequencies and everything after them.
    pub fn new(data: &'a [u8]) -> Result<Coder<'a>> {
        let mut bits = BitReader::new(data);
        let mut frequencies = read_frequencies(&mut bits)?;
        let scale = scale(&mut frequencies)?;
        bits.align();
        let mut sums = [0; 257];
        for (value, frequency) in frequencies.into_iter().enumerate() {
            sums[value + 1] = sums[value] + frequency;
        }
        let rest = scale.saturating_sub(FIRST_BITS);
        let mut start = 0;
        let starts = (0..1 << FIRST_BITS).map(|first: u32| {
            while start < 255 && sums[start + 1] <= first << rest {
                start += 1;
            }
            start as u8
        });
        Ok(Coder {
            low: bits.take(7),
            range: 0x80,
            bits,
            end: 8 * data.len(),
            scale,
            sums,
            starts: starts.collect(),
            rest,
        })
    }

    #[inline(always)]
    pub fn next(&mut self) -> Result<u8> {
        while self.range <= 0x80_0000 {
            self.low = self.low << 8 | self.bits.take(8);
            self.range <<= 8;
            if self.bits.position() > self.end + MOST_MISSING {
                return Err(Error::UnexpectedEnd);
            }
        }
        let unit = self.range >> self.scale;
        let place = self.low / unit;
        // The last value also gets what is left because of rounding.
        if place >= self.sums[255] {
            self.low -= unit * self.sums[255];
            self.range -= unit * self.sums[255];
            // This only happens in damaged data.
            self.range = self.range.max(1);
            return Ok(255);
        }
        let mut value = 0;
        if place >= self.sums[1] {
            value = usize::from(self.starts[(place >> self.rest) as usize]);
            while self.sums[value + 1] <= place {
                value += 1;
            }
        }
        self.low -= unit * self.sums[value];
        self.range = unit * (self.sums[value + 1] - self.sums[value]);
        Ok(value as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_their_size_in_front() {
        // 11 for no bits; 011 for one, and 0; 0011 for two, and 11.
        let mut bits = BitReader::new(&[0b1101_1000, 0b1111_0000]);
        let numbers = [0; 3].map(|_| read_number(&mut bits).unwrap());
        assert_eq!((numbers, bits.position()), ([0, 1, 6], 12));
        // 20 bits, which are all 0.
        let mut bits = BitReader::new(&[0b0000_0011, 0, 0, 0]);
        assert_eq!(read_number(&mut bits), Ok((1 << 20) - 1));
        assert_eq!(bits.position(), 28);
        assert!(read_number(&mut BitReader::new(&[0; 4])).is_err());
    }

    #[test]
    fn frequencies_add_up_to_a_power_of_two() {
        let mut frequencies = [0; 256];
        (frequencies[3], frequencies[100], frequencies[200]) = (1, 1, 3);
        // 8/5 and 24/5 become 1, 1 and 4. The first two get one more each.
        assert_eq!(scale(&mut frequencies), Ok(3));
        assert_eq!(
            (frequencies[3], frequencies[100], frequencies[200]),
            (2, 2, 4)
        );
        let mut frequencies = [0; 256];
        frequencies[200] = 3;
        assert!(scale(&mut frequencies).is_err());
        assert!(scale(&mut [0; 256]).is_err());
        assert!(scale(&mut [u32::MAX; 256]).is_err());
    }
}
