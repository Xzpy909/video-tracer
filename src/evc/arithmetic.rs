//! The arithmetic decoder of EVC, and the symbols that are made of several of its bits.

use crate::bits::BitReader;
use crate::error::{Error, Result};

/// Where the models for the bits of each kind are.
pub const SKIP: usize = 0;
pub const CANDIDATE: usize = 1;
pub const INTRA: usize = 4;
pub const DIRECT: usize = 5;
pub const DIRECTION: usize = 6;
pub const REFERENCE: usize = 8;
pub const MODE: usize = 10;
pub const SPLIT: usize = 12;
pub const ANY: usize = 13;
pub const CODED: usize = 14;
pub const RUN: usize = 17;
pub const LEVEL: usize = 21;
pub const LAST: usize = 25;
pub const DIFFERENCE: usize = 27;
pub const QUANTIZER: usize = 28;
pub const BASELINE_COUNT: usize = 29;
/// With those that only the Main profile has.
pub const COUNT: usize = 279;

/// How many bits are needed to compare with the range.
const WINDOW: u32 = 14;

pub struct Arithmetic<'a> {
    bits: BitReader<'a>,
    range: u32,
    /// The bits that were read but not used up yet.
    value: u64,
    /// How many of them come after the window.
    more: u32,
    /// The probability of the rarer bit in units of 1/512, and the more frequent bit.
    models: [u16; COUNT],
    /// Makes up the bits instead.
    #[cfg(test)]
    pub writer: Option<Box<super::random::Coder>>,
}

impl<'a> Arithmetic<'a> {
    pub fn new(bits: BitReader<'a>) -> Arithmetic<'a> {
        Arithmetic::with_models(bits, [256 << 1; COUNT])
    }

    pub fn with_models(bits: BitReader<'a>, models: [u16; COUNT]) -> Arithmetic<'a> {
        let mut coder = Arithmetic {
            bits,
            range: 1 << WINDOW,
            value: 0,
            more: 0,
            models,
            #[cfg(test)]
            writer: None,
        };
        coder.value = coder.bits.take(WINDOW).into();
        coder
    }

    /// Gives the models to what makes up the bits.
    #[cfg(test)]
    pub fn share_models(&mut self) {
        if let Some(writer) = &mut self.writer {
            writer.start(&self.models);
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.more < 16 {
            self.value = self.value << 32 | u64::from(self.bits.take(32));
            self.more += 32;
        }
    }

    /// Fails if more was used than there is.
    pub fn check(&self) -> Result<()> {
        #[cfg(test)]
        if self.writer.is_some() {
            return Ok(());
        }
        let mut bits = self.bits.clone();
        bits.back_to(bits.position() - self.more as usize);
        bits.check()
    }

    /// Reads a bit with one of the models.
    #[inline]
    pub fn bit(&mut self, model: usize) -> bool {
        #[cfg(test)]
        if let Some(writer) = &mut self.writer {
            return writer.bit(model);
        }
        self.refill();
        let model = &mut self.models[model];
        let (state, bit) = (u32::from(*model >> 1), *model & 1);
        let rare = ((state * self.range) >> 9).max(437);
        self.range -= rare;
        let limit = u64::from(self.range) << self.more;
        let bit = if self.value >= limit {
            self.value -= limit;
            self.range = rare;
            bit ^ 1
        } else {
            bit
        };
        *model = adapt(*model, bit);
        let shift = (self.range.leading_zeros() + WINDOW).saturating_sub(32);
        self.range <<= shift;
        self.more -= shift;
        bit != 0
    }

    /// Reads a bit that is 0 as often as 1.
    #[inline]
    pub fn even_bit(&mut self) -> bool {
        #[cfg(test)]
        if let Some(writer) = &mut self.writer {
            return writer.even_bit();
        }
        self.refill();
        self.range &= !1;
        let limit = u64::from(self.range >> 1) << self.more;
        let bit = self.value >= limit;
        if bit {
            self.value -= limit;
        }
        self.more -= 1;
        bit
    }

    /// Counts bits that are 1. There can be none after the limit, but it still needs a 0.
    pub fn count_even_bits(&mut self, most: usize) -> Result<usize> {
        #[cfg(test)]
        if let Some(writer) = &mut self.writer {
            return Ok(writer.count_even_bits(most));
        }
        let mut count = 0;
        while self.even_bit() {
            count += 1;
            if count > most {
                return Err(Error::Invalid("a number is too large"));
            }
        }
        Ok(count)
    }

    /// Reads a number with a fixed length.
    pub fn even_bits(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |number, _| number << 1 | u32::from(self.even_bit()))
    }

    /// Reads whether the picture ends.
    pub fn end(&mut self) -> bool {
        #[cfg(test)]
        if let Some(writer) = &mut self.writer {
            writer.end();
            return true;
        }
        self.value >= u64::from(self.range - 1) << self.more
    }

    /// Reads whether a block is split. Blocks that go over the edge of the picture have to be.
    pub fn split(&mut self, is_over: bool) -> bool {
        #[cfg(test)]
        if let Some(writer) = &mut self.writer
            && is_over
        {
            return writer.put(SPLIT, true);
        }
        let _ = is_over;
        self.bit(SPLIT)
    }

    /// Counts bits that are 1, up to a limit that needs no 0 after it. The last model is used for
    /// all that come after it.
    pub fn count_up_to(&mut self, models: std::ops::Range<usize>, most: usize) -> usize {
        let mut count = 0;
        while count < most && self.bit((models.start + count).min(models.end - 1)) {
            count += 1;
        }
        count
    }

    /// Counts bits that are 1. The second one and all others share a model.
    #[inline]
    pub fn count(&mut self, model: usize, most: u32) -> Result<u32> {
        self.count_with([model, model + 1], most)
    }

    /// The same with a single model.
    pub fn count_evenly(&mut self, model: usize, most: u32) -> Result<u32> {
        self.count_with([model; 2], most)
    }

    #[inline]
    fn count_with(&mut self, models: [usize; 2], most: u32) -> Result<u32> {
        let mut count = 0;
        loop {
            let model = models[usize::from(count > 0)];
            #[cfg(test)]
            if let Some(writer) = &mut self.writer
                && count == most
            {
                writer.put(model, false);
                return Ok(count);
            }
            if !self.bit(model) {
                return Ok(count);
            }
            count += 1;
            if count > most {
                return Err(Error::Invalid("a number is too large"));
            }
        }
    }

    /// Reads which of four candidates for a vector is used.
    pub fn candidate(&mut self) -> usize {
        let mut number = 0;
        while number < 3 && self.bit(CANDIDATE + number) {
            number += 1;
        }
        number
    }

    /// Reads which one of `count` pictures is used.
    pub fn reference(&mut self, count: usize) -> usize {
        if count < 2 || !self.bit(REFERENCE) {
            return 0;
        }
        if count < 3 || !self.bit(REFERENCE + 1) {
            return 1;
        }
        let mut number = 2;
        while number < count - 1 && self.even_bit() {
            number += 1;
        }
        number
    }

    /// Reads one part of the difference between two vectors.
    pub fn difference(&mut self) -> Result<i16> {
        if self.bit(DIFFERENCE) {
            return Ok(0);
        }
        let mut length = 1;
        let mut is_end = self.bit(DIFFERENCE);
        while !is_end {
            length += 1;
            if length > 15 {
                return Err(Error::Invalid("a vector"));
            }
            is_end = self.even_bit();
        }
        let mut size = 1;
        for _ in 0..length {
            size = size << 1 | i32::from(self.even_bit());
        }
        let size = (size - 1) as i16;
        Ok(match size != 0 && self.even_bit() {
            true => size.wrapping_neg(),
            false => size,
        })
    }
}

/// Makes the bit that was read more likely.
#[inline(always)]
pub fn adapt(model: u16, bit: u16) -> u16 {
    let (state, frequent) = (model >> 1, model & 1);
    if bit == frequent {
        return (state - ((state + 16) >> 5)) << 1 | frequent;
    }
    match state + ((512 - state + 16) >> 5) {
        state @ 257.. => (512 - state) << 1 | (frequent ^ 1),
        state => state << 1 | frequent,
    }
}
