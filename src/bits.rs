//! Reads bits, the most significant one of each byte first.

use crate::error::{Error, Result};

/// A place in some data. Behind the end there are zeros, and
/// [`check`](Self::check) tells whether any of them were taken.
#[derive(Debug, Clone)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// The number of bits before the next one.
    position: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, position: 0 }
    }

    /// The next bits without taking them, up to 32.
    #[inline(always)]
    pub fn peek(&self, count: u32) -> u32 {
        debug_assert!(count <= 32);
        let byte = self.position >> 3;
        let word = match self.data.get(byte..byte + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()),
            None => self.word_at_end(byte),
        };
        // In two steps, because `count` can be 0.
        let word = word << (self.position & 7);
        (word >> 1 >> (63 - count)) as u32
    }

    #[cold]
    fn word_at_end(&self, byte: usize) -> u64 {
        let mut word = [0; 8];
        let rest = self.data.get(byte..).unwrap_or(&[]);
        word[..rest.len()].copy_from_slice(rest);
        u64::from_be_bytes(word)
    }

    #[inline(always)]
    pub fn skip(&mut self, count: u32) {
        self.position += count as usize;
    }

    /// Takes up to 32 bits.
    #[inline(always)]
    pub fn take(&mut self, count: u32) -> u32 {
        let bits = self.peek(count);
        self.skip(count);
        bits
    }

    /// Takes a number in two's complement.
    #[inline(always)]
    pub fn take_signed(&mut self, count: u32) -> i32 {
        debug_assert!(count > 0);
        (self.take(count) << (32 - count)) as i32 >> (32 - count)
    }

    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        self.take(1) != 0
    }

    /// Takes a bit that is always 1.
    pub fn marker(&mut self) -> Result<()> {
        match self.flag() {
            true => Ok(()),
            false => Err(Error::Invalid("a marker bit is 0")),
        }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    /// Goes back to an earlier position.
    #[inline(always)]
    pub fn back_to(&mut self, position: usize) {
        self.position = position;
    }

    /// Goes to the start of the next byte, unless this is one.
    pub fn align(&mut self) {
        self.position = self.position.next_multiple_of(8);
    }

    /// The number of bits that are left.
    pub fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.position)
    }

    /// Fails if more was taken than there is.
    #[inline(always)]
    pub fn check(&self) -> Result<()> {
        match self.position <= self.data.len() * 8 {
            true => Ok(()),
            false => Err(Error::UnexpectedEnd),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_the_end() {
        let mut bits = BitReader::new(&[0b1010_0000, 0xff, 0x80, 1, 2, 3, 4, 5, 6]);
        assert_eq!(bits.peek(0), 0);
        assert_eq!(bits.take(3), 0b101);
        assert_eq!(bits.take_signed(6), 1);
        assert_eq!(bits.take_signed(7), -1);
        assert_eq!(bits.peek(32), 0x8001_0203);
        bits.align();
        assert_eq!((bits.position(), bits.left()), (16, 56));
        assert!(bits.flag() && bits.marker().is_err());
        bits.skip(46);
        assert_eq!(bits.take(32), 6 << 24);
        assert_eq!((bits.left(), bits.check()), (0, Err(Error::UnexpectedEnd)));
        bits.skip(1 << 20);
        assert_eq!(bits.take(32), 0);
    }
}
