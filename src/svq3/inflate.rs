//! Unpacks data in the zlib format, which the watermarks are in.

use crate::error::{Error, Result};

const INVALID: Error = Error::Invalid("the packed watermark");

/// Reads bits, the least significant one of each byte first.
struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> Result<usize> {
        let mut value = 0;
        for i in 0..count {
            let byte = self.data.get(self.position / 8).ok_or(INVALID)?;
            value |= usize::from(byte >> (self.position % 8) & 1) << i;
            self.position += 1;
        }
        Ok(value)
    }
}

/// Codes that are given by their lengths.
struct Codes {
    /// How many codes of each length there are.
    counts: [usize; 16],
    /// What they stand for, the shortest first.
    values: Vec<usize>,
}

impl Codes {
    fn new(lengths: &[usize]) -> Codes {
        let mut counts = [0; 16];
        lengths.iter().for_each(|&length| counts[length] += 1);
        counts[0] = 0;
        let mut values: Vec<_> = (0..lengths.len()).filter(|&i| lengths[i] > 0).collect();
        values.sort_by_key(|&value| lengths[value]);
        Codes { counts, values }
    }

    fn read(&self, bits: &mut Bits) -> Result<usize> {
        // The first code of this length, and the place of its value.
        let (mut code, mut first, mut place) = (0, 0, 0);
        for count in &self.counts[1..] {
            code = code << 1 | bits.take(1)?;
            first <<= 1;
            if code < first + count {
                return self
                    .values
                    .get(place + code - first)
                    .copied()
                    .ok_or(INVALID);
            }
            first += count;
            place += count;
        }
        Err(INVALID)
    }
}

/// Gives the base and the number of more bits for a length or a distance. They get a bit more
/// each time after `step` codes.
fn with_more_bits(code: usize, step: usize, bits: &mut Bits) -> Result<usize> {
    if code < 2 * step {
        return Ok(code);
    }
    let more = code / step - 1;
    Ok(((step + code % step) << more) + bits.take(more as u32)?)
}

/// Unpacks up to `most` bytes. The checksum is not looked at.
pub fn inflate(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut bits = Bits { data, position: 16 };
    let mut output = Vec::new();
    loop {
        let is_last = bits.take(1)? == 1;
        let (values, distances) = match bits.take(2)? {
            0 => {
                bits.position = bits.position.next_multiple_of(8);
                let count = bits.take(16)?;
                let start = bits.position / 8 + 2;
                let bytes = data.get(start..start + count).ok_or(INVALID)?;
                output.extend(bytes);
                bits.position = 8 * (start + count);
                if output.len() > most {
                    return Err(INVALID);
                }
                if is_last {
                    return Ok(output);
                }
                continue;
            }
            1 => {
                let lengths = [(8, 144), (9, 112), (7, 24), (8, 8)];
                let lengths = lengths.map(|(length, count)| vec![length; count]);
                (Codes::new(&lengths.concat()), Codes::new(&[5; 30]))
            }
            2 => read_codes(&mut bits)?,
            _ => return Err(INVALID),
        };
        loop {
            match values.read(&mut bits)? {
                value @ 0..256 => output.push(value as u8),
                256 => break,
                285 => repeat(&mut output, 258, &distances, &mut bits)?,
                code @ 257..285 => {
                    let length = 3 + with_more_bits(code - 257, 4, &mut bits)?;
                    repeat(&mut output, length, &distances, &mut bits)?;
                }
                _ => return Err(INVALID),
            }
            if output.len() > most {
                return Err(INVALID);
            }
        }
        if is_last {
            return Ok(output);
        }
    }
}

fn repeat(output: &mut Vec<u8>, length: usize, distances: &Codes, bits: &mut Bits) -> Result<()> {
    let code = distances.read(bits)?;
    let distance = 1 + with_more_bits(code, 2, bits)?;
    let start = output.len().checked_sub(distance).ok_or(INVALID)?;
    (start..start + length).for_each(|at| output.push(output[at]));
    Ok(())
}

/// The codes for values and for distances.
fn read_codes(bits: &mut Bits) -> Result<(Codes, Codes)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let value_count = 257 + bits.take(5)?;
    let count = value_count + 1 + bits.take(5)?;
    let mut lengths = [0; 19];
    for &place in &ORDER[..4 + bits.take(4)?] {
        lengths[place] = bits.take(3)?;
    }
    let codes = Codes::new(&lengths);
    let mut lengths = Vec::new();
    while lengths.len() < count {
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
    Ok((Codes::new(values), Codes::new(distances)))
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
