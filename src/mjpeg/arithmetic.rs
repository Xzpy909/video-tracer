//! Arithmetic coding of coefficients. It makes images smaller than codes do, but few programs write
//! it, because there were patents.

use super::scan::Scan;
use crate::error::{Error, Result};
use crate::idct;
use crate::scan::ZIGZAG;

/// What the tables say about how the last values change the chances of the next one.
#[derive(Debug, Clone)]
pub(super) struct Conditions {
    /// From where on a change of the first coefficient is small, and up to where.
    dc: [(u8, u8); 4],
    /// Up to where coefficients are the first ones.
    ac: [u8; 4],
}

impl Default for Conditions {
    fn default() -> Conditions {
        Conditions {
            dc: [(0, 1); 4],
            ac: [5; 4],
        }
    }
}

impl Conditions {
    /// Reads the segment that changes them.
    pub fn read(&mut self, data: &[u8]) -> Result<()> {
        for &[name, value] in data.as_chunks().0 {
            let (kind, index) = (name >> 4, usize::from(name & 15));
            match kind {
                0 if index < 4 && value & 15 <= value >> 4 => {
                    self.dc[index] = (value & 15, value >> 4);
                }
                1 if index < 4 && (1..64).contains(&value) => self.ac[index] = value,
                _ => return Err(Error::Invalid("the conditions of arithmetic coding")),
            }
        }
        Ok(())
    }
}

/// How likely the less probable value is, the states after the other value and after this one, and
/// whether they change places then.
type State = (u16, u8, u8, bool);

/// The states by their numbers in the standard.
#[rustfmt::skip]
const STATES: [State; 113] = [
    (0x5a1d, 1, 1, true),
    (0x2586, 2, 14, false),
    (0x1114, 3, 16, false),
    (0x080b, 4, 18, false),
    (0x03d8, 5, 20, false),
    (0x01da, 6, 23, false),
    (0x00e5, 7, 25, false),
    (0x006f, 8, 28, false),
    (0x0036, 9, 30, false),
    (0x001a, 10, 33, false),
    (0x000d, 11, 35, false),
    (0x0006, 12, 9, false),
    (0x0003, 13, 10, false),
    (0x0001, 13, 12, false),
    (0x5a7f, 15, 15, true),
    (0x3f25, 16, 36, false),
    (0x2cf2, 17, 38, false),
    (0x207c, 18, 39, false),
    (0x17b9, 19, 40, false),
    (0x1182, 20, 42, false),
    (0x0cef, 21, 43, false),
    (0x09a1, 22, 45, false),
    (0x072f, 23, 46, false),
    (0x055c, 24, 48, false),
    (0x0406, 25, 49, false),
    (0x0303, 26, 51, false),
    (0x0240, 27, 52, false),
    (0x01b1, 28, 54, false),
    (0x0144, 29, 56, false),
    (0x00f5, 30, 57, false),
    (0x00b7, 31, 59, false),
    (0x008a, 32, 60, false),
    (0x0068, 33, 62, false),
    (0x004e, 34, 63, false),
    (0x003b, 35, 32, false),
    (0x002c, 9, 33, false),
    (0x5ae1, 37, 37, true),
    (0x484c, 38, 64, false),
    (0x3a0d, 39, 65, false),
    (0x2ef1, 40, 67, false),
    (0x261f, 41, 68, false),
    (0x1f33, 42, 69, false),
    (0x19a8, 43, 70, false),
    (0x1518, 44, 72, false),
    (0x1177, 45, 73, false),
    (0x0e74, 46, 74, false),
    (0x0bfb, 47, 75, false),
    (0x09f8, 48, 77, false),
    (0x0861, 49, 78, false),
    (0x0706, 50, 79, false),
    (0x05cd, 51, 48, false),
    (0x04de, 52, 50, false),
    (0x040f, 53, 50, false),
    (0x0363, 54, 51, false),
    (0x02d4, 55, 52, false),
    (0x025c, 56, 53, false),
    (0x01f8, 57, 54, false),
    (0x01a4, 58, 55, false),
    (0x0160, 59, 56, false),
    (0x0125, 60, 57, false),
    (0x00f6, 61, 58, false),
    (0x00cb, 62, 59, false),
    (0x00ab, 63, 61, false),
    (0x008f, 32, 61, false),
    (0x5b12, 65, 65, true),
    (0x4d04, 66, 80, false),
    (0x412c, 67, 81, false),
    (0x37d8, 68, 82, false),
    (0x2fe8, 69, 83, false),
    (0x293c, 70, 84, false),
    (0x2379, 71, 86, false),
    (0x1edf, 72, 87, false),
    (0x1aa9, 73, 87, false),
    (0x174e, 74, 72, false),
    (0x1424, 75, 72, false),
    (0x119c, 76, 74, false),
    (0x0f6b, 77, 74, false),
    (0x0d51, 78, 75, false),
    (0x0bb6, 79, 77, false),
    (0x0a40, 48, 77, false),
    (0x5832, 81, 80, true),
    (0x4d1c, 82, 88, false),
    (0x438e, 83, 89, false),
    (0x3bdd, 84, 90, false),
    (0x34ee, 85, 91, false),
    (0x2eae, 86, 92, false),
    (0x299a, 87, 93, false),
    (0x2516, 71, 86, false),
    (0x5570, 89, 88, true),
    (0x4ca9, 90, 95, false),
    (0x44d9, 91, 96, false),
    (0x3e22, 92, 97, false),
    (0x3824, 93, 99, false),
    (0x32b4, 94, 99, false),
    (0x2e17, 86, 93, false),
    (0x56a8, 96, 95, true),
    (0x4f46, 97, 101, false),
    (0x47e5, 98, 102, false),
    (0x41cf, 99, 103, false),
    (0x3c3d, 100, 104, false),
    (0x375e, 93, 99, false),
    (0x5231, 102, 105, false),
    (0x4c0f, 103, 106, false),
    (0x4639, 104, 107, false),
    (0x415e, 99, 103, false),
    (0x5627, 106, 105, true),
    (0x50e7, 107, 108, false),
    (0x4b85, 103, 109, false),
    (0x5597, 109, 110, false),
    (0x504f, 107, 111, false),
    (0x5a10, 111, 110, true),
    (0x5522, 109, 112, false),
    (0x59eb, 111, 112, true),
];

/// What is known about a bit: the number of its state, and its more probable value.
#[derive(Debug, Clone, Copy, Default)]
struct Chance {
    state: u8,
    value: bool,
}

/// Reads bits with arithmetic coding. Behind the end there are zeros, which files leave out.
struct Bits<'a> {
    data: std::slice::Iter<'a, u8>,
    /// Where the value is in the current interval, in the upper half, and the next bits of it.
    code: u32,
    range: u32,
    /// How many bits are left of the last byte.
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        let mut bits = Bits {
            data: data.iter(),
            code: 0,
            range: 0x1_0000,
            left: 0,
        };
        bits.code = bits.byte() << 24;
        bits.code |= bits.byte() << 16;
        bits
    }

    fn byte(&mut self) -> u32 {
        self.data.next().copied().unwrap_or(0).into()
    }

    #[inline]
    fn read(&mut self, chance: &mut Chance) -> bool {
        let (size, next, next_unlikely, is_change) = STATES[usize::from(chance.state)];
        let value = self.split(size.into(), chance.value);
        let Some(value) = value else {
            return chance.value;
        };
        if value == chance.value {
            chance.state = next;
        } else {
            chance.state = next_unlikely;
            chance.value ^= is_change;
        }
        value
    }

    /// Reads a bit that has the same chance for both values.
    fn flag(&mut self) -> bool {
        self.split(0x5a1d, false).unwrap_or(false)
    }

    /// Finds out in which part of the interval the value is. Gives nothing if it is the more
    /// probable one, and the interval is still large enough.
    #[inline(always)]
    fn split(&mut self, size: u32, likely: bool) -> Option<bool> {
        self.range -= size;
        let value = if self.code >> 16 < self.range {
            if self.range >= 0x8000 {
                return None;
            }
            // The larger part is always for the more probable value.
            likely ^ (self.range < size)
        } else {
            let value = likely ^ (self.range >= size);
            self.code -= self.range << 16;
            self.range = size;
            value
        };
        while self.range < 0x8000 {
            if self.left == 0 {
                self.code |= self.byte() << 8;
                self.left = 8;
            }
            self.range <<= 1;
            self.code <<= 1;
            self.left -= 1;
        }
        Some(value)
    }
}

/// What is known while reading a part of a scan.
pub(super) struct Reader<'a> {
    bits: Bits<'a>,
    /// By the number of a table.
    dc: [[Chance; 64]; 4],
    ac: [[Chance; 256]; 4],
    /// The first coefficient of the last block of each component in the scan, and which chances the
    /// change before it makes better.
    last: [(i32, usize); 4],
}

const TOO_LARGE: Error = Error::Invalid("a coefficient is too large");

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader {
            bits: Bits::new(data),
            dc: [[Chance::default(); 64]; 4],
            ac: [[Chance::default(); 256]; 4],
            last: [(0, 0); 4],
        }
    }

    /// Reads what a scan has of a block. Weights are not used.
    pub fn read(
        &mut self,
        scan: &Scan,
        place: usize,
        conditions: &Conditions,
        block: &mut idct::Block,
    ) -> Result<()> {
        let chosen = scan.components[place];
        let conditions = (
            conditions.dc[chosen.dc_table],
            conditions.ac[chosen.ac_table].into(),
        );
        if !scan.is_progressive {
            block[0] = self.read_dc(chosen.dc_table, place, conditions.0)? as i16;
            return self.read_ac(chosen.ac_table, conditions.1, 1..=63, 0, block);
        }
        let range = scan.first..=scan.last;
        match (scan.first, scan.is_refinement) {
            (0, false) => {
                let value = self.read_dc(chosen.dc_table, place, conditions.0)?;
                block[0] = value.wrapping_shl(scan.shift) as i16;
            }
            (0, true) => block[0] |= i16::from(self.bits.flag()) << scan.shift,
            (_, false) => {
                self.read_ac(chosen.ac_table, conditions.1, range, scan.shift, block)?;
            }
            (_, true) => self.refine_ac(chosen.ac_table, scan, block)?,
        }
        Ok(())
    }

    fn read_dc(&mut self, table: usize, place: usize, (low, high): (u8, u8)) -> Result<i32> {
        let chances = &mut self.dc[table];
        let (last, context) = &mut self.last[place];
        let start = *context;
        if !self.bits.read(&mut chances[start]) {
            *context = 0;
            return Ok(*last);
        }
        let is_negative = self.bits.read(&mut chances[start + 1]);
        let mut at = start + 2 + usize::from(is_negative);
        let mut size = 0;
        if self.bits.read(&mut chances[at]) {
            size = 1;
            at = 20;
            while self.bits.read(&mut chances[at]) {
                size *= 2;
                if size == 0x8000 {
                    return Err(TOO_LARGE);
                }
                at += 1;
            }
        }
        let sign = 4 * usize::from(is_negative);
        *context = match size {
            _ if size < (1 << low) >> 1 => 0,
            _ if size > (1 << high) >> 1 => 12 + sign,
            _ => 4 + sign,
        };
        let value = self.bits.read_rest(size, &mut chances[at + 14]);
        *last = last.wrapping_add(if is_negative { -value } else { value });
        Ok(*last)
    }

    fn read_ac(
        &mut self,
        table: usize,
        first_ones: usize,
        range: std::ops::RangeInclusive<usize>,
        shift: u32,
        block: &mut idct::Block,
    ) -> Result<()> {
        let chances = &mut self.ac[table];
        let bits = &mut self.bits;
        let mut number = *range.start();
        while number <= *range.end() {
            if bits.read(&mut chances[3 * (number - 1)]) {
                break;
            }
            while !bits.read(&mut chances[3 * (number - 1) + 1]) {
                number += 1;
                if number > *range.end() {
                    return Err(Error::Invalid("too many coefficients"));
                }
            }
            let is_negative = bits.flag();
            let mut at = 3 * (number - 1) + 2;
            let mut size = i32::from(bits.read(&mut chances[at]));
            if size == 1 && bits.read(&mut chances[at]) {
                size = 2;
                at = if number <= first_ones { 189 } else { 217 };
                while bits.read(&mut chances[at]) {
                    size *= 2;
                    if size == 0x8000 {
                        return Err(TOO_LARGE);
                    }
                    at += 1;
                }
            }
            let value = bits.read_rest(size, &mut chances[at + 14]);
            let value = if is_negative { -value } else { value };
            block[usize::from(ZIGZAG[number])] = value.wrapping_shl(shift) as i16;
            number += 1;
        }
        Ok(())
    }

    /// Reads one more bit of coefficients that are not 0, and new ones that have only this bit.
    fn refine_ac(&mut self, table: usize, scan: &Scan, block: &mut idct::Block) -> Result<()> {
        let chances = &mut self.ac[table];
        let bits = &mut self.bits;
        let bit = 1i16 << scan.shift;
        let is_known = |number: &usize| block[usize::from(ZIGZAG[*number])] != 0;
        let last_known = (1..=scan.last).rev().find(is_known).unwrap_or(0);
        let mut number = scan.first;
        while number <= scan.last {
            if number > last_known && bits.read(&mut chances[3 * (number - 1)]) {
                break;
            }
            loop {
                let at = 3 * (number - 1);
                let value = &mut block[usize::from(ZIGZAG[number])];
                if *value != 0 {
                    if bits.read(&mut chances[at + 2]) {
                        let change = if *value < 0 { -bit } else { bit };
                        *value = value.wrapping_add(change);
                    }
                    break;
                }
                if bits.read(&mut chances[at + 1]) {
                    *value = if bits.flag() { -bit } else { bit };
                    break;
                }
                number += 1;
                if number > scan.last {
                    return Err(Error::Invalid("too many coefficients"));
                }
            }
            number += 1;
        }
        Ok(())
    }
}

impl Bits<'_> {
    /// Reads the bits of a number after the highest one, and adds 1.
    fn read_rest(&mut self, size: i32, chance: &mut Chance) -> i32 {
        let mut value = size;
        let mut bit = size >> 1;
        while bit > 0 {
            if self.read(chance) {
                value |= bit;
            }
            bit >>= 1;
        }
        value + 1
    }
}
