//! Unpacks data in the zlib format (RFC 1950 and 1951).

use crate::error::{Error, Result};

const INVALID: Error = Error::Invalid("the packed data");

/// Codes up to this length are found in a table.
const QUICK_BITS: u32 = 9;

/// Reads bits, the least significant one of each byte first.
pub struct Bits<'a> {
    /// What is not in `buffer` yet.
    data: &'a [u8],
    buffer: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            buffer: 0,
            count: 0,
        }
    }

    /// Makes sure that there are at least 56 bits if the data has so many.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(bytes) = self.data.first_chunk() {
            self.buffer |= u64::from_le_bytes(*bytes) << self.count;
            let taken = (63 - self.count) / 8;
            self.data = &self.data[taken as usize..];
            self.count += 8 * taken;
            return;
        }
        while let (true, Some((&byte, rest))) = (self.count < 56, self.data.split_first()) {
            self.buffer |= u64::from(byte) << self.count;
            self.count += 8;
            self.data = rest;
        }
    }

    #[inline(always)]
    fn skip(&mut self, count: u32) -> Result<()> {
        self.count = self.count.checked_sub(count).ok_or(INVALID)?;
        self.buffer >>= count;
        Ok(())
    }

    /// Takes up to 16 bits. There must have been a [`fill`](Self::fill).
    #[inline(always)]
    fn take(&mut self, count: u32) -> Result<usize> {
        let value = self.buffer & ((1 << count) - 1);
        self.skip(count)?;
        Ok(value as usize)
    }

    /// Takes one bit, and can do so at any time.
    #[inline(always)]
    pub fn bit(&mut self) -> Result<bool> {
        Ok(self.number(1)? == 1)
    }

    /// The same with up to 16 bits.
    #[inline(always)]
    pub fn number(&mut self, count: u32) -> Result<usize> {
        if self.count < count {
            self.fill();
        }
        self.take(count).map_err(|_| Error::UnexpectedEnd)
    }

    /// Takes the ones before the next zero, and the zero too. There are no more ones than `most`,
    /// which is up to 16, and then no zero comes after them.
    #[inline(always)]
    pub fn ones(&mut self, most: u32) -> Result<u32> {
        if self.count <= most {
            self.fill();
        }
        let ones = self.buffer.trailing_ones().min(most);
        let taken = if ones < most { ones + 1 } else { ones };
        self.skip(taken).map_err(|_| Error::UnexpectedEnd)?;
        Ok(ones)
    }

    /// Returns the next bits, up to 16, without taking them. Behind the end there are zeros.
    #[inline(always)]
    pub fn peek(&mut self, count: u32) -> usize {
        if self.count < count {
            self.fill();
        }
        self.buffer as usize & ((1 << count) - 1)
    }

    /// How many bits are left.
    pub fn left(&self) -> usize {
        self.count as usize + 8 * self.data.len()
    }

    /// Takes whole bytes after the current one.
    fn bytes(&mut self, count: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(count.min(self.data.len() + 8));
        while bytes.len() < count && self.count > 0 {
            bytes.push(self.take(8)? as u8);
        }
        // Bits above `count` can be set already.
        if self.count == 0 {
            self.buffer = 0;
        }
        let (first, rest) = self
            .data
            .split_at_checked(count - bytes.len())
            .ok_or(INVALID)?;
        bytes.extend(first);
        self.data = rest;
        Ok(bytes)
    }
}

/// Codes that are given by their lengths.
struct Codes {
    /// The value and the length for the next bits, or 0 if the code is longer.
    quick: [u16; 1 << QUICK_BITS],
    /// How many codes of each length there are.
    counts: [usize; 16],
    /// What they stand for, the shortest first.
    values: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[usize]) -> Result<Codes> {
        let mut counts = [0; 16];
        lengths.iter().for_each(|&length| counts[length] += 1);
        counts[0] = 0;
        let mut values: Vec<_> = (0..lengths.len() as u16)
            .filter(|&value| lengths[usize::from(value)] > 0)
            .collect();
        values.sort_by_key(|&value| lengths[usize::from(value)]);
        let mut quick = [0; 1 << QUICK_BITS];
        let (mut code, mut place) = (0usize, 0);
        for (length, &count) in (1u32..).zip(&counts[1..]) {
            code <<= 1;
            if code + count > 1 << length {
                return Err(INVALID);
            }
            if length <= QUICK_BITS {
                for (code, value) in (code as u32..).zip(&values[place..place + count]) {
                    let first = (code.reverse_bits() >> (32 - length)) as usize;
                    let entries = quick[first..].iter_mut().step_by(1 << length);
                    entries.for_each(|entry| *entry = value << 4 | length as u16);
                }
            }
            code += count;
            place += count;
        }
        Ok(Codes {
            quick,
            counts,
            values,
        })
    }

    /// Reads a value. There must have been a [`fill`](Bits::fill).
    #[inline(always)]
    fn read(&self, bits: &mut Bits) -> Result<usize> {
        let entry = self.quick[bits.buffer as usize % (1 << QUICK_BITS)];
        if entry == 0 {
            return self.read_long(bits);
        }
        bits.skip((entry & 15).into())?;
        Ok((entry >> 4).into())
    }

    fn read_long(&self, bits: &mut Bits) -> Result<usize> {
        // The first code of this length, and the place of its value.
        let (mut code, mut first, mut place) = (0, 0, 0);
        for (length, count) in (1u32..).zip(&self.counts[1..]) {
            code = code << 1 | (bits.buffer >> (length - 1) & 1) as usize;
            first <<= 1;
            if code < first + count {
                bits.skip(length)?;
                return Ok(self.values[place + code - first].into());
            }
            first += count;
            place += count;
        }
        Err(INVALID)
    }
}

/// Gives the base and the number of more bits for a length or a distance. They get a bit more
/// each time after `step` codes.
#[inline(always)]
fn with_more_bits(code: usize, step: usize, bits: &mut Bits) -> Result<usize> {
    if code < 2 * step {
        return Ok(code);
    }
    let more = code / step - 1;
    Ok(((step + code % step) << more) + bits.take(more as u32)?)
}

/// Checks the two bytes at the start, and returns what comes after them.
pub fn skip_header(data: &[u8]) -> Result<&[u8]> {
    match data {
        // There is no dictionary.
        [first, second, rest @ ..]
            if first % 16 == 8
                && second & 32 == 0
                && u16::from_be_bytes([*first, *second]).is_multiple_of(31) =>
        {
            Ok(rest)
        }
        _ => Err(INVALID),
    }
}

/// Unpacks up to `most` bytes. The checksum is not looked at.
pub fn inflate(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    match unpack(skip_header(data)?, &mut output, most)? {
        true => Ok(output),
        false => Err(INVALID),
    }
}

/// Unpacks blocks without a header. They go to the end of `output`, and can repeat what is
/// there already. `most` is the largest size that it can have then. Returns whether the last
/// block was there, as the data can also end after another one.
pub fn unpack(data: &[u8], output: &mut Vec<u8>, most: usize) -> Result<bool> {
    let mut bits = Bits::new(data);
    loop {
        bits.fill();
        if bits.count == 0 {
            return Ok(false);
        }
        let is_last = bits.take(1)? == 1;
        let (values, distances) = match bits.take(2)? {
            0 => {
                bits.skip(bits.count % 8)?;
                let count = bits.take(16)?;
                if bits.take(16)? != count ^ 0xffff {
                    return Err(INVALID);
                }
                output.extend(bits.bytes(count)?);
                if output.len() > most {
                    return Err(INVALID);
                }
                if is_last {
                    return Ok(true);
                }
                continue;
            }
            1 => {
                let lengths = [(8, 144), (9, 112), (7, 24), (8, 8)];
                let lengths = lengths.map(|(length, count)| vec![length; count]);
                (Codes::new(&lengths.concat())?, Codes::new(&[5; 30])?)
            }
            2 => read_codes(&mut bits)?,
            _ => return Err(INVALID),
        };
        loop {
            // This is enough for a length and a distance, which have up to 48 bits.
            bits.fill();
            match values.read(&mut bits)? {
                value @ 0..256 => output.push(value as u8),
                256 => break,
                285 => repeat(output, 258, &distances, &mut bits)?,
                code @ 257..285 => {
                    let length = 3 + with_more_bits(code - 257, 4, &mut bits)?;
                    repeat(output, length, &distances, &mut bits)?;
                }
                _ => return Err(INVALID),
            }
            if output.len() > most {
                return Err(INVALID);
            }
        }
        if is_last {
            return Ok(true);
        }
    }
}

#[inline(always)]
fn repeat(output: &mut Vec<u8>, length: usize, distances: &Codes, bits: &mut Bits) -> Result<()> {
    let code = distances.read(bits)?;
    let distance = 1 + with_more_bits(code, 2, bits)?;
    copy(output, distance, length)
}

/// Repeats bytes at the end of `output`, which can be some of the new ones.
#[inline(always)]
pub fn copy(output: &mut Vec<u8>, distance: usize, length: usize) -> Result<()> {
    let start = output.len().checked_sub(distance).ok_or(INVALID)?;
    if distance >= length {
        output.extend_from_within(start..start + length);
    } else {
        (start..start + length).for_each(|at| output.push(output[at]));
    }
    Ok(())
}

/// The codes for values and for distances.
fn read_codes(bits: &mut Bits) -> Result<(Codes, Codes)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    bits.fill();
    let value_count = 257 + bits.take(5)?;
    let count = value_count + 1 + bits.take(5)?;
    let mut lengths = [0; 19];
    for &place in &ORDER[..4 + bits.take(4)?] {
        bits.fill();
        lengths[place] = bits.take(3)?;
    }
    let codes = Codes::new(&lengths)?;
    let mut lengths = Vec::new();
    while lengths.len() < count {
        bits.fill();
        let (length, times) = match codes.read(bits)? {
            16 => (*lengths.last().ok_or(INVALID)?, 3 + bits.take(2)?),
            17 => (0, 3 + bits.take(3)?),
            18 => (0, 11 + bits.take(7)?),
            length => (length, 1),
        };
        lengths.resize(lengths.len() + times, length);
    }
    lengths.truncate(count);
    let (values, distances) = lengths.split_at(value_count);
    Ok((Codes::new(values)?, Codes::new(distances)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python's zlib packed these.
    #[test]
    fn packed_data() {
        let fixed = [
            120, 1, 75, 76, 74, 78, 196, 64, 58, 10, 137, 121, 41, 10, 37, 25, 169, 121, 10, 64,
            30, 0, 233, 43, 12, 159,
        ];
        let expected = b"abcabcabcabcabcabcabc, and then abc";
        assert_eq!(inflate(&fixed, 100).unwrap(), expected);
        assert!(inflate(&fixed, 30).is_err() && inflate(&fixed[..20], 100).is_err());
        let stored = [120, 1, 1, 4, 0, 251, 255, 109, 111, 111, 110, 4, 81, 1, 186];
        assert_eq!(inflate(&stored, 4).unwrap(), b"moon");
        let own_codes = [
            120, 218, 237, 200, 201, 9, 0, 48, 8, 0, 65, 47, 196, 64, 4, 177, 255, 98, 211, 70, 30,
            59, 207, 17, 141, 51, 214, 190, 183, 50, 235, 174, 183, 205, 9, 21, 154, 166, 105, 154,
            166, 105, 154, 166, 255, 233, 7, 124, 146, 93, 191,
        ];
        let expected = (0..3000).map(|i| (i * i % 23) as u8);
        assert!(inflate(&own_codes, 3000).unwrap().into_iter().eq(expected));
    }
}
