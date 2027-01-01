//! The coefficients of a block in HTJ2K (ITU-T T.814), which is much faster to read. The first
//! pass has most bits of all coefficients, and up to two others add one more bit.

use super::fast_tables::{FIRST_ROW, OTHER_ROWS};
use crate::error::{Error, Result};

/// Reads bits from the lowest one of each byte on.
struct Forward<'a> {
    data: &'a [u8],
    bits: u64,
    count: u32,
    last: u8,
    /// What is behind the end.
    filler: u8,
}

impl Forward<'_> {
    fn read(&mut self, count: u32) -> u32 {
        while self.count < count {
            let byte = match self.data.split_first() {
                Some((&byte, rest)) => {
                    self.data = rest;
                    byte
                }
                None => self.filler,
            };
            // The byte after one with 255 has only 7 bits.
            let has_seven = self.last == 0xff;
            let byte_bits = if has_seven { byte & 0x7f } else { byte };
            self.bits |= u64::from(byte_bits) << self.count;
            self.count += if has_seven { 7 } else { 8 };
            self.last = byte;
        }
        let value = self.bits & ((1 << count) - 1);
        self.bits >>= count;
        self.count -= count;
        value as u32
    }
}

/// The same from the end of the data to its start.
struct Backward<'a> {
    data: &'a [u8],
    bits: u64,
    count: u32,
    last: u8,
}

impl<'a> Backward<'a> {
    fn new(data: &'a [u8]) -> Backward<'a> {
        Backward {
            data,
            bits: 0,
            count: 0,
            last: 0xff,
        }
    }

    /// Makes at least 32 bits ready.
    fn fill(&mut self) {
        while self.count < 32 {
            let byte = match self.data.split_last() {
                Some((&byte, rest)) => {
                    self.data = rest;
                    byte
                }
                None => 0,
            };
            let has_seven = self.last > 0x8f && byte & 0x7f == 0x7f;
            let byte_bits = if has_seven { byte & 0x7f } else { byte };
            self.bits |= u64::from(byte_bits) << self.count;
            self.count += if has_seven { 7 } else { 8 };
            self.last = byte;
        }
    }

    fn read(&mut self, count: u32) -> u32 {
        if self.count < count {
            self.fill();
        }
        let value = self.bits & ((1 << count) - 1);
        self.bits >>= count;
        self.count -= count;
        value as u32
    }

    /// The first part of how large a square is at most.
    fn read_prefix(&mut self) -> u32 {
        for size in 1..=3 {
            if self.read(1) != 0 {
                return size;
            }
        }
        5
    }

    /// The second and the third part.
    fn read_suffix(&mut self, prefix: u32) -> u32 {
        match prefix {
            3 => self.read(1),
            5 => self.read(5),
            _ => 0,
        }
    }

    fn read_extension(&mut self, suffix: u32) -> u32 {
        if suffix >= 28 { 4 * self.read(4) } else { 0 }
    }

    /// The sizes of two squares, or of the one that has it. Their parts are mixed.
    fn read_sizes(&mut self, has_size: [bool; 2]) -> [u32; 2] {
        let prefixes = has_size.map(|has| if has { self.read_prefix() } else { 0 });
        let suffixes = prefixes.map(|prefix| self.read_suffix(prefix));
        let extensions = suffixes.map(|suffix| self.read_extension(suffix));
        [0, 1].map(|at| prefixes[at] + suffixes[at] + extensions[at])
    }
}

/// Reads runs of squares without anything.
struct Runs<'a> {
    data: &'a [u8],
    byte: u8,
    left: u32,
    state: usize,
    zeros: u32,
    has_one: bool,
}

/// How many bits the length of a run has.
pub(super) const RUN_BITS: [u32; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5];

impl Runs<'_> {
    fn bit(&mut self) -> u32 {
        if self.left == 0 {
            self.left = if self.byte == 0xff { 7 } else { 8 };
            self.byte = match self.data.split_first() {
                Some((&byte, rest)) => {
                    self.data = rest;
                    byte
                }
                None => 0xff,
            };
        }
        self.left -= 1;
        u32::from(self.byte) >> self.left & 1
    }

    fn read(&mut self) -> bool {
        if self.zeros == 0 && !self.has_one {
            let count = RUN_BITS[self.state];
            if self.bit() != 0 {
                self.zeros = 1 << count;
                self.state = (self.state + 1).min(12);
            } else {
                self.zeros = (0..count).fold(0, |zeros, _| zeros << 1 | self.bit());
                self.state = self.state.saturating_sub(1);
                self.has_one = true;
            }
        }
        if self.zeros > 0 {
            self.zeros -= 1;
            false
        } else {
            self.has_one = false;
            true
        }
    }
}

/// A square of 2x2 coefficients, in the order top left, bottom left, top right, bottom right.
#[derive(Clone, Copy, Default)]
struct Square {
    /// A bit for each coefficient that is there.
    there: u8,
    /// How many bits they have.
    sizes: [u8; 4],
}

/// A block, with one more row and column on each side.
struct Block {
    samples: Vec<u32>,
    /// What is there after the first pass, and what after the second.
    there: Vec<u8>,
    width: usize,
    height: usize,
}

/// A coefficient was there after the first pass.
const FIRST: u8 = 1;
const SECOND: u8 = 2;

/// Half of a bit, for what is not known.
fn half(bit: u32) -> u32 {
    (1 << bit) >> 1
}

impl Block {
    fn place(&self, x: usize, y: usize) -> usize {
        (y + 1) * (self.width + 2) + x + 1
    }

    /// `low` is the number of the lowest bit in this pass.
    fn read_first(&mut self, data: &[u8], low: u32, most: u32) -> Result<()> {
        const ERROR: Error = Error::Invalid("a block of HTJ2K");
        let [.., before, last] = *data else {
            return Err(ERROR);
        };
        let size = usize::from(last) << 4 | usize::from(before & 15);
        if size < 2 || size > data.len() || size > 4079 {
            return Err(ERROR);
        }
        let (values, others) = data.split_at(data.len() - size);
        // The size itself does not count for the others.
        let mut others = others.to_vec();
        let end = others.len();
        others[end - 1] = 0xff;
        others[end - 2] |= 15;
        let mut values = Forward {
            data: values,
            bits: 0,
            count: 0,
            last: 0,
            filler: 0xff,
        };
        let mut runs = Runs {
            data: &others,
            byte: 0,
            left: 0,
            state: 0,
            zeros: 0,
            has_one: false,
        };
        let mut codes = Backward::new(&others[..end - 1]);
        codes.read(4);

        let columns = self.width.div_ceil(2);
        // There is an empty square on both sides.
        let mut above = vec![Square::default(); columns + 2];
        for row in 0..self.height.div_ceil(2) {
            let mut squares = vec![Square::default(); columns + 2];
            let table = if row == 0 { &FIRST_ROW } else { &OTHER_ROWS };
            for column in (1..=columns).step_by(2) {
                let count = 2.min(columns + 1 - column);
                let mut found = [0; 2];
                for (at, code) in (column..).zip(&mut found[..count]) {
                    let left = squares[at - 1].there;
                    let context = if row == 0 {
                        (left & 1 | left >> 1 & 1) + (left >> 2 & 3) * 2
                    } else {
                        let [a, b, c] = [-1, 0, 1].map(|x| above[at.wrapping_add_signed(x)].there);
                        (b >> 1 & 1 | a >> 3)
                            + (left >> 3 | left >> 2 & 1) * 2
                            + (b >> 3 | c >> 1 & 1) * 4
                    };
                    if context > 0 || runs.read() {
                        codes.fill();
                        let index = usize::from(context) << 7 | (codes.bits & 0x7f) as usize;
                        *code = table[index];
                        codes.read(u32::from(*code) >> 1 & 7);
                        squares[at].there = (*code >> 4 & 15) as u8;
                    }
                }
                let has_size = found.map(|code| code & 1 != 0);
                let sizes = if row > 0 || has_size != [true; 2] {
                    codes.read_sizes(has_size)
                } else if runs.read() {
                    codes.read_sizes(has_size).map(|size| size + 2)
                } else {
                    let first = codes.read_prefix();
                    if first > 2 {
                        let second = codes.read(1) + 1;
                        let suffix = codes.read_suffix(first);
                        [first + suffix + codes.read_extension(suffix), second]
                    } else {
                        let second = codes.read_prefix();
                        let suffix = codes.read_suffix(second);
                        [first, second + suffix + codes.read_extension(suffix)]
                    }
                };
                for ((at, code), size) in (column..).zip(found).zip(sizes).take(count) {
                    let there = squares[at].there;
                    let mut most_bits = size + 1;
                    if row > 0 && there.count_ones() > 1 {
                        let [a, b, c] = [-1, 0, 1].map(|x| above[at.wrapping_add_signed(x)].sizes);
                        let largest = a[3].max(b[1]).max(b[3]).max(c[1]);
                        most_bits = size + u32::from(largest).saturating_sub(1).max(1);
                    }
                    if most_bits > most {
                        return Err(ERROR);
                    }
                    for part in 0..4 {
                        if there >> part & 1 == 0 {
                            continue;
                        }
                        let count = most_bits - u32::from(code >> (8 + part) & 1);
                        let value = values.read(count);
                        let value = value | u32::from(code >> (12 + part) & 1) << count;
                        squares[at].sizes[part] = (32 - (value | 1).leading_zeros()) as u8;
                        let (x, y) = (2 * (at - 1) + part / 2, 2 * row + part % 2);
                        if x < self.width && y < self.height {
                            let place = self.place(x, y);
                            self.there[place] = FIRST;
                            self.samples[place] =
                                ((value >> 1) + 1) << low | half(low) | value << 31;
                        }
                    }
                }
            }
            above = squares;
        }
        Ok(())
    }

    /// Coefficients with neighbors that are there.
    fn read_second(&mut self, data: &[u8], low: u32, is_causal: bool) {
        let mut bits = Forward {
            data,
            bits: 0,
            count: 0,
            last: 0,
            filler: 0,
        };
        let stride = self.width + 2;
        for top in (0..self.height).step_by(4) {
            let bottom = self.height.min(top + 4);
            for first in (0..self.width).step_by(4) {
                let mut found = Vec::new();
                for x in first..self.width.min(first + 4) {
                    for y in top..bottom {
                        let place = self.place(x, y);
                        if self.there[place] != 0 {
                            continue;
                        }
                        let rows = if is_causal && y + 1 == bottom { 2 } else { 3 };
                        let has_neighbor = (0..rows).any(|row| {
                            let start = place - 1 + row * stride - stride;
                            self.there[start..][..3].iter().any(|&there| there != 0)
                        });
                        if has_neighbor && bits.read(1) != 0 {
                            self.there[place] = SECOND;
                            self.samples[place] = 1 << low | half(low);
                            found.push(place);
                        }
                    }
                }
                for place in found {
                    self.samples[place] |= bits.read(1) << 31;
                }
            }
        }
    }

    /// One more bit for what the first pass has.
    fn read_third(&mut self, data: &[u8], low: u32) {
        let mut bits = Backward::new(data);
        for top in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in top..self.height.min(top + 4) {
                    let place = self.place(x, y);
                    if self.there[place] == FIRST {
                        let sample = self.samples[place] & !((2 << low) - 1);
                        self.samples[place] = sample | bits.read(1) << low | half(low);
                    }
                }
            }
        }
    }
}

/// Reads up to three passes, where `first` is the size of the data of the first one. `skipped` is
/// how many bits below the sign are zero everywhere. Gives the same as the other kind of blocks.
pub(super) fn decode(
    data: &[u8],
    first: usize,
    passes: u32,
    is_causal: bool,
    (width, height): (usize, usize),
    skipped: u32,
) -> Result<Vec<u32>> {
    // Each three passes without data are for one bit that is zero too.
    let skipped = skipped + passes.saturating_sub(1) / 3;
    if skipped >= 30 {
        return Err(Error::Unsupported("so many bits in HTJ2K"));
    }
    let low = 30 - skipped;
    let mut block = Block {
        samples: vec![0; (width + 2) * (height + 2)],
        there: vec![0; (width + 2) * (height + 2)],
        width,
        height,
    };
    let (data, rest) = data.split_at_checked(first).ok_or(Error::UnexpectedEnd)?;
    block.read_first(data, low, skipped + 1)?;
    let passes = (passes - 1) % 3;
    if passes > 0 {
        block.read_second(rest, low - 1, is_causal);
    }
    if passes > 1 {
        block.read_third(rest, low - 1);
    }
    let rows = block.samples.chunks_exact(width + 2).skip(1).take(height);
    Ok(rows.flat_map(|row| &row[1..=width]).copied().collect())
}
