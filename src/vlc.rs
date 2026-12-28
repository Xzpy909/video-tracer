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

/// How many bits are looked up at once. No table needs more to be fast.
const MOST_BITS: u32 = 9;

impl Vlc {
    /// Takes the bits, the length and the meaning of each code.
    pub fn new(codes: impl IntoIterator<Item = (u32, u8, u16)>) -> Vlc {
        let codes: Vec<_> = codes.into_iter().filter(|code| code.1 > 0).collect();
        let mut entries = Vec::new();
        let first_bits = add_entries(&mut entries, &codes, 0);
        Vlc {
            entries,
            first_bits,
        }
    }

    /// Takes one code.
    #[inline(always)]
    pub fn read(&self, bits: &mut BitReader) -> Result<u16> {
        let mut entry = self.entries[bits.peek(self.first_bits) as usize];
        let mut known = self.first_bits;
        while entry.more > 0 {
            let more = u32::from(entry.more);
            known += more;
            let rest = bits.peek(known) & ((1 << more) - 1);
            entry = self.entries[usize::from(entry.value) + rest as usize];
        }
        if entry.length == 0 {
            return Err(Error::Invalid("there is no such code"));
        }
        bits.skip(u32::from(entry.length));
        Ok(entry.value)
    }
}

/// Adds entries for codes that start with the same `known` bits, and returns how many
/// bits these are for.
fn add_entries(entries: &mut Vec<Entry>, codes: &[(u32, u8, u16)], known: u32) -> u32 {
    let longest = codes.iter().map(|code| u32::from(code.1)).max();
    let size = (longest.unwrap_or(1) - known).min(MOST_BITS);
    let start = entries.len();
    entries.resize(start + (1 << size), Entry::default());
    let mut longer = vec![Vec::new(); 1 << size];
    for &(code, length, value) in codes {
        let own = code & (((1u64 << (u32::from(length) - known)) - 1) as u32);
        let free = (known + size).checked_sub(u32::from(length));
        let Some(free) = free else {
            let more = u32::from(length) - known - size;
            longer[(own >> more) as usize].push((code, length, value));
            continue;
        };
        let range = &mut entries[start + (own << free) as usize..][..1 << free];
        debug_assert!(range.iter().all(|entry| entry.length == 0));
        range.fill(Entry {
            value,
            length,
            more: 0,
        });
    }
    for (first, codes) in longer
        .iter()
        .enumerate()
        .filter(|(_, codes)| !codes.is_empty())
    {
        debug_assert!(entries[start + first].length == 0);
        let value = entries.len();
        assert!(value <= u16::MAX.into(), "too many codes");
        let more = add_entries(entries, codes, known + size) as u8;
        entries[start + first] = Entry {
            value: value as u16,
            length: 0,
            more,
        };
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_long_codes() {
        // One, two, three... zeros and then a one.
        let vlc = Vlc::new((1..=26).map(|length| (1, length, u16::from(length) * 3)));
        for length in 1..=26 {
            let data = (1u32 << (32 - length)).to_be_bytes();
            let mut bits = BitReader::new(&data);
            assert_eq!(vlc.read(&mut bits), Ok(length as u16 * 3));
            assert_eq!(bits.position(), length);
        }
        assert!(vlc.read(&mut BitReader::new(&[0; 4])).is_err());
    }
}
