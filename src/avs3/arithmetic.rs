//! The arithmetic decoder of AVS3, and what it has learned about each kind of bit. It learns in
//! the same way as that of AVS2, but it does not need logarithms.

use crate::avs2::arithmetic::{Coder, Context, START};
use crate::avs2::offsets::OffsetContexts;
use crate::error::{Error, Result};

/// Reads a patch.
pub struct Arithmetic<'a> {
    data: &'a [u8],
    /// The next byte that is not in the value.
    next: usize,
    range: u32,
    /// The value, and some bits after it.
    value: u64,
    spare: u32,
}

/// How many bytes after the end can be looked at.
const MOST_MISSING: usize = 8;

impl<'a> Arithmetic<'a> {
    /// Fails if the value is not within the range, which no encoder writes.
    pub fn new(data: &'a [u8], start: usize) -> Result<Arithmetic<'a>> {
        let mut decoder = Arithmetic {
            data,
            next: start,
            range: 511,
            value: 0,
            spare: 0,
        };
        decoder.fill();
        // The value has 9 bits.
        decoder.spare -= 9;
        match decoder.value >> decoder.spare < decoder.range.into() {
            true => Ok(decoder),
            false => Err(Error::Invalid("the start of a patch")),
        }
    }

    #[inline(always)]
    fn fill(&mut self) {
        if self.spare < 16 {
            let bytes = match self.data.get(self.next..self.next + 4) {
                Some(bytes) => bytes.try_into().unwrap(),
                None => self.last_bytes(),
            };
            self.value = self.value << 32 | u64::from(u32::from_be_bytes(bytes));
            self.spare += 32;
            self.next += 4;
        }
    }

    #[cold]
    fn last_bytes(&self) -> [u8; 4] {
        let rest = self.data.get(self.next..).unwrap_or(&[]);
        std::array::from_fn(|at| rest.get(at).copied().unwrap_or(0))
    }

    /// Fails if the data has ended.
    pub fn check(&self) -> Result<()> {
        match self.next - self.spare as usize / 8 > self.data.len() + MOST_MISSING {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        }
    }

    /// Takes a bit where `cost` of the range belongs to the other value. Returns whether it is
    /// that one.
    #[inline(always)]
    fn is_other(&mut self, cost: u32) -> bool {
        let likely = self.range - cost;
        // Then the range gets one bit more.
        let more = u32::from(likely < 256);
        let likely = likely | 256;
        self.spare -= more;
        let limit = u64::from(likely) << self.spare;
        let is_other = self.value >= limit;
        if is_other {
            self.value -= limit;
            self.range = (self.range << more) - likely;
            let missing = self.range.max(1).leading_zeros() - 23;
            self.range <<= missing;
            self.spare -= missing;
        } else {
            self.range = likely;
        }
        self.fill();
        is_other
    }

    /// Takes a bit that two contexts know something about.
    #[inline(always)]
    pub fn bit_of_two(&mut self, one: &mut Context, other: &mut Context) -> bool {
        let (a, b) = (u32::from(one.cost), u32::from(other.cost));
        let (likely, cost) = if one.likely == other.likely {
            (one.likely, (a + b) >> 1)
        } else {
            let likely = if a < b { one.likely } else { other.likely };
            (likely, 1023 - (a.abs_diff(b) >> 1))
        };
        let bit = likely ^ self.is_other(cost >> 2);
        one.see(bit != one.likely);
        other.see(bit != other.likely);
        bit
    }

    /// A bit that is nearly always false, such as whether the patch ends.
    pub fn rare_bit(&mut self) -> bool {
        self.is_other(1)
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

    /// Some bits where both values are as likely.
    pub fn even_bits(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |bits, _| bits << 1 | u32::from(self.even_bit()))
    }

    /// A number of any size.
    pub fn number(&mut self) -> Result<u32> {
        let mut order = 0;
        while !self.even_bit() {
            order += 1;
            if order > 15 {
                return Err(Error::Invalid("a large number"));
            }
        }
        Ok((1 << order) - 1 + self.even_bits(order))
    }

    /// Where the next whole byte starts after the bits that were used.
    pub fn next_byte(&self) -> usize {
        self.next - self.spare as usize / 8
    }

    /// Goes on at another byte with a new range and the same contexts.
    pub fn restart(&mut self, start: usize) -> Result<()> {
        *self = Arithmetic::new(self.data, start)?;
        Ok(())
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }
}

impl Coder for Arithmetic<'_> {
    #[inline(always)]
    fn bit(&mut self, context: &mut Context) -> bool {
        let is_other = self.is_other(u32::from(context.cost >> 2));
        let bit = context.likely ^ is_other;
        context.see(is_other);
        bit
    }

    #[inline(always)]
    fn even_bit(&mut self) -> bool {
        self.spare -= 1;
        let limit = u64::from(self.range) << self.spare;
        let bit = self.value >= limit;
        if bit {
            self.value -= limit;
        }
        self.fill();
        bit
    }
}

/// All contexts. They start anew in each patch.
#[derive(Clone)]
pub struct Contexts {
    pub skip: [Context; 4],
    pub skip_index: [Context; 11],
    pub direct: [Context; 2],
    pub is_near: Context,
    pub near_base: Context,
    pub near_step: Context,
    pub near_direction: [Context; 2],
    pub quarter_split: [Context; 4],
    pub split: [Context; 9],
    pub split_kind: [Context; 3],
    pub split_direction: [Context; 5],
    pub has_coefficients: [Context; 3],
    pub has_nothing: [Context; 2],
    pub intra: [Context; 6],
    pub only_intra: Context,
    pub transform_split: Context,
    pub quantizer: [Context; 4],
    pub direction: [Context; 3],
    pub reference: [Context; 3],
    pub edge_filter: Context,
    pub precision: [Context; 4],
    pub affine_precision: [Context; 2],
    pub from_history: Context,
    pub vector: [[Context; 3]; 2],
    /// Whether the mode is one of the two expected ones, its number, and which of the two it is.
    pub mode: [Context; 7],
    pub chroma_mode: [Context; 3],
    pub affine: Context,
    pub affine_index: [Context; 4],
    pub symmetric: Context,
    pub parts: [Context; 6],
    pub offsets: OffsetContexts,
    pub adaptive_filter: Context,
    /// For luma and chroma.
    pub coefficients: [CoefficientContexts; 2],
}

/// What is known about coefficients, by the size of the one before.
#[derive(Clone)]
pub struct CoefficientContexts {
    pub run: [[Context; 2]; 6],
    pub level: [[Context; 2]; 6],
    pub last: [Context; 6],
    /// This one is by the place.
    pub last_place: [Context; 12],
}

impl Contexts {
    pub fn new() -> Contexts {
        let coefficients = CoefficientContexts {
            run: [[START; 2]; 6],
            level: [[START; 2]; 6],
            last: [START; 6],
            last_place: [START; 12],
        };
        Contexts {
            skip: [START; 4],
            skip_index: [START; 11],
            direct: [START; 2],
            is_near: START,
            near_base: START,
            near_step: START,
            near_direction: [START; 2],
            quarter_split: [START; 4],
            split: [START; 9],
            split_kind: [START; 3],
            split_direction: [START; 5],
            has_coefficients: [START; 3],
            has_nothing: [START; 2],
            intra: [START; 6],
            only_intra: START,
            transform_split: START,
            quantizer: [START; 4],
            direction: [START; 3],
            reference: [START; 3],
            edge_filter: START,
            precision: [START; 4],
            affine_precision: [START; 2],
            from_history: START,
            vector: [[START; 3]; 2],
            mode: [START; 7],
            chroma_mode: [START; 3],
            affine: START,
            affine_index: [START; 4],
            symmetric: START,
            parts: [START; 6],
            offsets: OffsetContexts::new(),
            adaptive_filter: START,
            coefficients: [coefficients.clone(), coefficients],
        }
    }
}
