//! Codes of different lengths, as JPEG describes them.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::vlc::Vlc;

/// How many codes there are of each length, from 1 to 16, and what they stand
/// for. The codes themselves follow from that.
pub(super) struct Codes<'a> {
    pub counts: [u8; 16],
    pub values: &'a [u8],
}

impl Codes<'_> {
    /// The bits, the length and the meaning of each code.
    pub fn list(&self) -> Result<Vec<(u32, u8, u16)>> {
        let mut codes = Vec::new();
        let mut values = self.values.iter();
        let mut next = 0;
        for (length, &count) in (1..).zip(&self.counts) {
            next <<= 1;
            for _ in 0..count {
                if next >> length != 0 {
                    return Err(Error::Invalid("there are too many codes"));
                }
                let value = values.next().ok_or(Error::UnexpectedEnd)?;
                codes.push((next, length, u16::from(*value)));
                next += 1;
            }
        }
        Ok(codes)
    }

    pub fn table(&self) -> Result<Vlc> {
        Ok(Vlc::new(self.list()?))
    }
}

/// Takes a number whose size in bits is known. Those that start with 0 are
/// negative.
#[inline(always)]
pub(super) fn take_number(bits: &mut BitReader, size: u32) -> i32 {
    let value = bits.take(size) as i32;
    // The smallest positive number of this size.
    let half = 1 << size >> 1;
    if value < half {
        value + 1 - (1 << size)
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_all_sizes() {
        let mut bits = BitReader::new(&[0b0_1_00_11_01, 0b1000_0111]);
        assert_eq!(take_number(&mut bits, 0), 0);
        let numbers = [1, 1, 2, 2, 2, 4, 4].map(|size| take_number(&mut bits, size));
        assert_eq!(numbers, [-1, 1, -3, 3, -2, 8, -8]);
    }

    #[test]
    fn too_many_codes() {
        let mut counts = [0; 16];
        counts[..2].copy_from_slice(&[1, 2]);
        let codes = |counts, values| Codes { counts, values }.list();
        assert_eq!(
            codes(counts, &[7, 8, 9]),
            Ok(vec![(0, 1, 7), (2, 2, 8), (3, 2, 9)])
        );
        assert_eq!(codes(counts, &[7, 8]), Err(Error::UnexpectedEnd));
        counts[2] = 1;
        assert!(codes(counts, &[7, 8, 9, 10]).is_err());
    }
}
