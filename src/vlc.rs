//! Codes of different lengths.

use crate::bits::BitReader;
use crate::error::{Error, Result};

/// The codes of one table, ready to be looked up.
#[derive(Debug)]
pub(crate) struct Vlc {
    /// First one entry for each value of the first bits, then more for codes
    /// that are longer.
    entries: Vec<Entry>,
    first_bits: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    /// What the code stands for. For longer codes, where the entries for their
    /// other bits start.
    value: u16,
    /// Length of the code. Without a code it is 0.
    length: u8,
    /// For longer codes, how many other bits to look at.
    more: u8,
}

/// No table needs more to be fast.
const FIRST_BITS: u32 = 9;

impl Vlc {
    /// Takes the bits, the length and the meaning of each code.
    pub fn new(codes: impl IntoIterator<Item = (u32, u8, u16)>) -> Vlc {
        let codes: Vec<_> = codes.into_iter().filter(|code| code.1 > 0).collect();
        let longest = codes
            .iter()
            .map(|code| u32::from(code.1))
            .max()
            .unwrap_or(1);
        let first_bits = longest.min(FIRST_BITS);
        let mut entries = vec![Entry::default(); 1 << first_bits];
        // How many bits come after the first ones, for each value of those.
        for &(code, length, _) in &codes {
            if let Some(more) = u32::from(length).checked_sub(first_bits + 1) {
                let entry = &mut entries[(code >> (more + 1)) as usize];
                entry.more = entry.more.max(more as u8 + 1);
            }
        }
        for first in 0..1 << first_bits {
            if entries[first].more > 0 {
                entries[first].value = entries.len() as u16;
                let count = 1 << entries[first].more;
                entries.extend(std::iter::repeat_n(Entry::default(), count));
            }
        }
        for (code, length, value) in codes {
            let entry = Entry {
                value,
                length,
                more: 0,
            };
            let length = u32::from(length);
            let (start, code, size) = if length <= first_bits {
                (0, code, first_bits)
            } else {
                let more = length - first_bits;
                let first = entries[(code >> more) as usize];
                let rest = code & ((1 << more) - 1);
                (usize::from(first.value), rest, u32::from(first.more))
            };
            let own = if length <= first_bits {
                length
            } else {
                length - first_bits
            };
            let free = size - own;
            let range = &mut entries[start + (code << free) as usize..][..1 << free];
            debug_assert!(
                range
                    .iter()
                    .all(|entry| entry.length == 0 && entry.more == 0)
            );
            range.fill(entry);
        }
        Vlc {
            entries,
            first_bits,
        }
    }

    /// Takes one code.
    #[inline(always)]
    pub fn read(&self, bits: &mut BitReader) -> Result<u16> {
        let mut entry = self.entries[bits.peek(self.first_bits) as usize];
        if entry.more > 0 {
            let more = u32::from(entry.more);
            let rest = bits.peek(self.first_bits + more) & ((1 << more) - 1);
            entry = self.entries[usize::from(entry.value) + rest as usize];
        }
        if entry.length == 0 {
            return Err(Error::Invalid("there is no such code"));
        }
        bits.skip(u32::from(entry.length));
        Ok(entry.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_long_codes() {
        // One, two, three... zeros and then a one.
        let vlc = Vlc::new((1..=15).map(|length| (1, length, u16::from(length) * 3)));
        for length in 1..=15 {
            let data = (1u32 << (32 - length)).to_be_bytes();
            let mut bits = BitReader::new(&data);
            assert_eq!(vlc.read(&mut bits), Ok(length as u16 * 3));
            assert_eq!(bits.position(), length);
        }
        assert!(vlc.read(&mut BitReader::new(&[0, 0])).is_err());
    }
}
