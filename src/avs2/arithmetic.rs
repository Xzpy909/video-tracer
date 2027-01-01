//! The arithmetic decoder of AVS2, and what it has learned about each kind of bit.
//!
//! It works with logarithms. So taking likely bits only needs additions, and the value from the
//! stream is only brought into that form once after each unlikely bit.

use super::offsets::OffsetContexts;
use crate::bits::BitReader;
use crate::error::{Error, Result};

/// What is known about one kind of bit.
#[derive(Debug, Clone, Copy)]
pub struct Context {
    /// How likely the other value is: the logarithm, with 10 bits for the fraction.
    pub cost: u16,
    pub likely: bool,
    /// How often it was used, up to 3.
    uses: u8,
}

/// Before anything is known, both values are about as likely.
pub const START: Context = Context {
    cost: 1023,
    likely: false,
    uses: 0,
};

impl Context {
    /// How slowly it learns.
    fn rate(self) -> u32 {
        [3, 3, 4, 5][usize::from(self.uses)]
    }

    /// Learns from a bit.
    #[inline(always)]
    pub fn see(&mut self, is_other: bool) {
        match is_other {
            true => self.see_other(),
            false => self.see_likely(),
        }
    }

    #[inline(always)]
    fn see_likely(&mut self) {
        let rate = self.rate();
        self.cost -= (self.cost >> rate) + (self.cost >> (rate + 2));
        self.uses = self.uses.max(1);
    }

    #[inline(always)]
    fn see_other(&mut self) {
        self.cost += [197, 197, 95, 46][usize::from(self.uses)];
        self.uses = (self.uses + 1).min(3);
        if self.cost >= 1024 {
            self.cost = 2047 - self.cost;
            self.likely = !self.likely;
        }
    }
}

/// An arithmetic decoder that learns in this way.
pub trait Coder {
    fn bit(&mut self, context: &mut Context) -> bool;

    /// A bit where both values are as likely.
    fn even_bit(&mut self) -> bool;
}

/// More zeros than this cannot be counted at once.
const MOST_ZEROS: u32 = 254;

/// Reads a slice.
pub struct Arithmetic<'a> {
    bits: BitReader<'a>,
    /// The range: a number of whole bits, and the fraction.
    range: (u32, u32),
    /// The same for the value, if it is a logarithm.
    value: (u32, u32),
    is_plain: bool,
    /// Whether the value is smaller than what can be counted.
    is_tiny: bool,
}

impl<'a> Arithmetic<'a> {
    /// Starts at the next byte.
    pub fn new(mut bits: BitReader<'a>) -> Arithmetic<'a> {
        bits.align();
        let first = bits.take(9);
        Arithmetic {
            bits,
            range: (0, 255),
            value: (0, first),
            is_plain: true,
            is_tiny: false,
        }
    }

    /// Fails if the data has ended. A few bits after the end are always looked at.
    pub fn check(&self) -> Result<()> {
        match self.bits.check() {
            Err(_) if self.past_end() => Err(Error::UnexpectedEnd),
            _ => Ok(()),
        }
    }

    #[cold]
    fn past_end(&self) -> bool {
        let mut early = self.bits.clone();
        early.back_to(self.bits.position().saturating_sub(64));
        early.check().is_err()
    }

    /// Turns the value into a logarithm if needed.
    #[inline(always)]
    fn prepare(&mut self) {
        if self.is_plain || (self.range.0 == MOST_ZEROS && self.is_tiny) {
            self.range.0 = 0;
            self.value.0 = 0;
            if self.value.1 == 0 {
                self.count_zeros();
            } else {
                let missing = (self.value.1.leading_zeros()).saturating_sub(23);
                self.value.1 = self.value.1 << missing | self.bits.take(missing);
                self.value.0 = missing;
            }
            self.is_tiny = self.value.1 < 256;
            self.value.1 &= 255;
        }
    }

    #[cold]
    fn count_zeros(&mut self) {
        while self.value.1 < 256 && self.value.0 < MOST_ZEROS {
            self.value.1 = self.value.1 << 1 | self.bits.take(1);
            self.value.0 += 1;
        }
    }

    /// Takes a bit that has the likely value or not. `cost` is the logarithm of how likely the
    /// other one is. Returns whether it is the other one.
    #[inline(always)]
    fn is_other(&mut self, cost: u32) -> bool {
        self.prepare();
        let borrow = u32::from(self.range.1 < cost);
        let whole = self.range.0 + borrow;
        let part = self.range.1 + (borrow << 8) - cost;
        let is_other = whole > self.value.0
            || (whole == self.value.0 && self.value.1 >= part && !self.is_tiny);
        self.is_plain = is_other;
        if !is_other {
            self.range = (whole, part);
            return false;
        }
        self.take_rest(whole, part);
        // The range is small now, and both get more bits.
        let size = match borrow {
            0 => cost,
            _ => self.range.1 + cost,
        };
        let missing = size.max(1).leading_zeros().saturating_sub(23);
        self.value.1 = self.value.1 << missing | self.bits.take(missing);
        self.range = (0, size << missing & 255);
        true
    }

    /// Takes away the part of the range that belongs to the likely value.
    #[inline(always)]
    fn take_rest(&mut self, whole: u32, part: u32) {
        self.value.1 = match whole == self.value.0 {
            true => self.value.1 - part,
            false => (self.value.1 << 1 | self.bits.take(1)) + 256 - part,
        };
    }

    #[inline(always)]
    pub fn bit(&mut self, context: &mut Context) -> bool {
        let is_other = self.is_other(u32::from(context.cost >> 2));
        let bit = context.likely ^ is_other;
        context.see(is_other);
        bit
    }

    /// A bit that is nearly always false, such as whether the slice ends.
    pub fn rare_bit(&mut self) -> bool {
        self.is_other(1)
    }

    /// A bit where both values are as likely.
    #[inline(always)]
    pub fn even_bit(&mut self) -> bool {
        if self.is_plain || (self.range.0 == MOST_ZEROS && self.is_tiny) {
            self.range.0 = 0;
            self.value.1 = self.value.1 << 1 | self.bits.take(1);
            let size = 256 + self.range.1;
            let bit = self.value.1 >= size;
            if bit {
                self.value.1 -= size;
            }
            return bit;
        }
        let (whole, part) = (self.range.0 + 1, self.range.1);
        let bit = whole > self.value.0
            || (whole == self.value.0 && self.value.1 >= part && !self.is_tiny);
        self.is_plain = bit;
        match bit {
            true => self.take_rest(whole, part),
            false => self.range.0 = whole,
        }
        bit
    }

    /// How many bits are false before one that is true. There are `most` at most, and each has
    /// its own context, as far as there are enough.
    #[inline(always)]
    pub fn count(&mut self, contexts: &mut [Context], most: u32) -> u32 {
        let last = contexts.len() - 1;
        let mut count = 0;
        while count < most && !self.bit(&mut contexts[last.min(count as usize)]) {
            count += 1;
        }
        count
    }

    /// A number of any size.
    pub fn number(&mut self) -> Result<u32> {
        let mut order = 0;
        let mut number = 0;
        while !self.even_bit() {
            number += 1 << order;
            order += 1;
            if order > 20 {
                return Err(Error::Invalid("a large number"));
            }
        }
        for bit in (0..order).rev() {
            number += u32::from(self.even_bit()) << bit;
        }
        Ok(number)
    }
}

impl Coder for Arithmetic<'_> {
    #[inline(always)]
    fn bit(&mut self, context: &mut Context) -> bool {
        Arithmetic::bit(self, context)
    }

    #[inline(always)]
    fn even_bit(&mut self) -> bool {
        Arithmetic::even_bit(self)
    }
}

/// All contexts. They start anew in each slice.
#[derive(Clone)]
pub struct Contexts {
    pub block_kind: [Context; 6],
    pub intra_shape: Context,
    pub split: [Context; 3],
    pub transform_split: [Context; 3],
    pub uneven_shape: [Context; 2],
    pub reference: [Context; 3],
    pub pattern: [Context; 9],
    pub vector: [[Context; 3]; 2],
    pub direction: [Context; 15],
    pub small_direction: [Context; 2],
    pub skip_kind: [Context; 4],
    pub weighted_skip: [Context; 3],
    pub quantizer: [Context; 4],
    pub luma_mode: [Context; 7],
    pub chroma_mode: [Context; 3],
    /// For luma and chroma.
    pub runs: [[[Context; 11]; 3]; 2],
    pub levels: [[Context; 20]; 2],
    pub last_group: [[Context; 6]; 2],
    pub has_group: [[Context; 2]; 2],
    pub last_place: [[Context; 48]; 2],
    pub offsets: OffsetContexts,
    pub alf: Context,
}

impl Contexts {
    pub fn new() -> Contexts {
        Contexts {
            block_kind: [START; 6],
            intra_shape: START,
            split: [START; 3],
            transform_split: [START; 3],
            uneven_shape: [START; 2],
            reference: [START; 3],
            pattern: [START; 9],
            vector: [[START; 3]; 2],
            direction: [START; 15],
            small_direction: [START; 2],
            skip_kind: [START; 4],
            weighted_skip: [START; 3],
            quantizer: [START; 4],
            luma_mode: [START; 7],
            chroma_mode: [START; 3],
            runs: [[[START; 11]; 3]; 2],
            levels: [[START; 20]; 2],
            last_group: [[START; 6]; 2],
            has_group: [[START; 2]; 2],
            last_place: [[START; 48]; 2],
            offsets: OffsetContexts::new(),
            alf: START,
        }
    }
}
