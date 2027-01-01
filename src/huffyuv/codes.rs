//! Codes with different lengths. Unlike in other formats, the files bring their own. Ut Video
//! and MagicYUV use this too.

use crate::bits::BitReader;
use crate::error::{Error, Result};

use super::tables;

/// How many bits the first look at a code takes.
const FIRST_BITS: u32 = 12;

/// The most numbers that have codes. Samples with more bits have the lowest two after the
/// code.
pub const MOST_CODES: usize = 1 << 14;

#[derive(Debug, Clone, Copy)]
struct Code {
    /// The bits of the code, followed by zeros.
    bits: u32,
    length: u8,
    value: u16,
}

/// Codes that cover everything that can be in the data.
#[derive(Debug, Clone)]
pub struct Codes {
    /// The lengths and values for the first bits. Longer codes have the length 0.
    short: Vec<(u8, u16)>,
    /// All codes in the order of their bits.
    all: Vec<Code>,
}

impl Codes {
    /// Takes the length of the code of every value, which is 32 at most. The longest codes
    /// start with the most zeros.
    pub fn from_lengths(lengths: &[u8]) -> Result<Codes> {
        let mut counts = [0u32; 33];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        let mut next = [0u32; 33];
        for length in (1..33).rev() {
            let end = next[length] + counts[length];
            if end % 2 > 0 {
                return Err(Error::Invalid("the lengths of codes"));
            }
            next[length - 1] = end / 2;
        }
        if next[0] != 1 {
            return Err(Error::Invalid("the lengths of codes"));
        }
        let codes = lengths.iter().enumerate();
        let codes = codes.filter(|&(_, &length)| length > 0);
        Ok(Codes::new(codes.map(|(value, &length)| {
            let code = &mut next[usize::from(length)];
            *code += 1;
            (*code - 1, length, value as u16)
        })))
    }

    /// Those of files that say nothing about them.
    pub fn classic(lengths: &[u8], codes: &[u8; 256]) -> Codes {
        let lengths = read_lengths(&mut BitReader::new(lengths), codes.len());
        let lengths = lengths.expect("the table is fine");
        let values = 0..codes.len() as u16;
        let codes = codes.iter().zip(lengths).zip(values);
        Codes::new(codes.map(|((&code, length), value)| (code.into(), length, value)))
    }

    /// The codes have to be complete, so that everything starts with one of them.
    pub fn new(codes: impl Iterator<Item = (u32, u8, u16)>) -> Codes {
        let mut all: Vec<Code> = codes
            .map(|(code, length, value)| Code {
                bits: code << (32 - u32::from(length)),
                length,
                value,
            })
            .collect();
        all.sort_unstable_by_key(|code| code.bits);
        let mut short = vec![(0, 0); 1 << FIRST_BITS];
        for code in &all {
            if let Some(rest) = FIRST_BITS.checked_sub(code.length.into()) {
                let first = (code.bits >> (32 - FIRST_BITS)) as usize;
                short[first..first + (1 << rest)].fill((code.length, code.value));
            }
        }
        Codes { short, all }
    }

    #[inline(always)]
    pub fn read(&self, bits: &mut BitReader) -> u16 {
        let (length, value) = self.short[bits.peek(FIRST_BITS) as usize];
        if length == 0 {
            return self.read_long(bits);
        }
        bits.skip(length.into());
        value
    }

    fn read_long(&self, bits: &mut BitReader) -> u16 {
        let next = bits.peek(32);
        // The first code is all zeros.
        let after = self.all.partition_point(|code| code.bits <= next);
        let code = self.all[after - 1];
        bits.skip(code.length.into());
        code.value
    }
}

/// Reads the lengths of `count` codes. Runs of the same length are stored as one number.
fn read_lengths(bits: &mut BitReader, count: usize) -> Result<Vec<u8>> {
    let mut lengths = Vec::with_capacity(count);
    while lengths.len() < count {
        let mut run = bits.take(3);
        let length = bits.take(5) as u8;
        if run == 0 {
            run = bits.take(8);
        }
        bits.check()?;
        lengths.resize(lengths.len() + run as usize, length);
    }
    match lengths.len() == count {
        true => Ok(lengths),
        false => Err(Error::Invalid("the lengths of codes")),
    }
}

/// Reads the codes for several planes, each for this many values.
pub fn read(bits: &mut BitReader, planes: usize, values: usize) -> Result<Vec<Codes>> {
    let codes = (0..planes).map(|_| Codes::from_lengths(&read_lengths(bits, values)?));
    codes.collect()
}

/// The codes of the oldest files for luma and both kinds of chroma, or for blue, green and
/// red.
pub fn classic(is_rgb: bool) -> Vec<Codes> {
    let luma = Codes::classic(tables::LUMA_LENGTHS, &tables::LUMA_CODES);
    let chroma = match is_rgb {
        true => luma.clone(),
        false => Codes::classic(tables::CHROMA_LENGTHS, &tables::CHROMA_CODES),
    };
    vec![luma, chroma.clone(), chroma]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_codes_have_no_gaps() {
        for codes in [&classic(false)[0], &classic(false)[1]] {
            assert_eq!(codes.all.len(), 256);
            let end = codes.all.iter().fold(0, |end, code| {
                assert_eq!(u64::from(code.bits), end);
                end + (1 << (32 - code.length))
            });
            assert_eq!(end, 1 << 32);
        }
    }

    #[test]
    fn long_codes_come_first() {
        let mut lengths: Vec<u8> = (1..=20).collect();
        lengths.push(20);
        let codes = Codes::from_lengths(&lengths).unwrap();
        // 1, then 01, then 19 zeros and 1, and then 20 zeros.
        let mut bits = BitReader::new(&[0b1010_0000, 0, 0b0000_0010, 0, 0]);
        let values = [0; 4].map(|_| codes.read(&mut bits));
        assert_eq!(values, [0, 1, 20, 19]);
        assert_eq!(bits.position(), 43);
        assert!(Codes::from_lengths(&[1, 2]).is_err());
        assert!(Codes::from_lengths(&[1, 1, 1, 1]).is_err());
        assert!(Codes::from_lengths(&[0; 256]).is_err());
    }
}
