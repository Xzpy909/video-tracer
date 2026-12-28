//! Numbers that are stored with an arithmetic coder. VP8 has the same one.

/// A binary tree. Each node has what follows after a 0 and after a 1: another node, or `!n`
/// for the result `n`.
pub type Tree = [[i8; 2]];

/// A place in the data. After its end there are zeros.
#[derive(Debug, Clone)]
pub struct RangeReader<'a> {
    rest: &'a [u8],
    /// The next bits, from the highest one.
    value: u64,
    /// How many bits of `value` are there.
    filled: u32,
    range: u32,
    /// The number of bits that were taken, and how many there are in all.
    position: usize,
    size: usize,
}

impl<'a> RangeReader<'a> {
    pub fn new(data: &'a [u8]) -> RangeReader<'a> {
        RangeReader {
            rest: data,
            value: 0,
            filled: 0,
            range: 255,
            position: 0,
            size: 8 * data.len(),
        }
    }

    fn fill(&mut self) {
        while self.filled <= 56 {
            if let Some((&byte, rest)) = self.rest.split_first() {
                self.value |= u64::from(byte) << (56 - self.filled);
                self.rest = rest;
            }
            self.filled += 8;
        }
    }

    /// Reads a bit. `probability` is that of a 0, in parts of 256.
    #[inline(always)]
    pub fn read(&mut self, probability: u8) -> bool {
        if self.filled < 8 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        let start = u64::from(split) << 56;
        let bit = self.value >= start;
        if bit {
            self.value -= start;
            self.range -= split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.value <<= shift;
        self.filled -= shift;
        self.position += shift as usize;
        bit
    }

    /// Reads a bit that is as likely 0 as 1.
    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        self.read(128)
    }

    /// Reads a number with so many bits.
    pub fn number(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |number, _| number << 1 | u32::from(self.flag()))
    }

    /// Reads a new probability.
    pub fn probability(&mut self) -> u8 {
        (2 * self.number(7) as u8).max(1)
    }

    /// Goes through a tree, where each node has its own probability.
    #[inline(always)]
    pub fn tree(&mut self, tree: &Tree, probabilities: &[u8]) -> usize {
        let mut node = 0;
        loop {
            let next = tree[node][usize::from(self.read(probabilities[node]))];
            if next < 0 {
                return !next as usize;
            }
            node = next as usize;
        }
    }

    /// Whether nothing is left but the bits that the coder looks ahead.
    pub fn is_at_end(&self) -> bool {
        self.position + 8 >= self.size
    }
}
