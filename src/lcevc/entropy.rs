//! Numbers and how often they are followed by zeros, as plain bytes or with Huffman codes.

use crate::bits::BitReader;
use crate::error::{Error, Result};

const LONGEST: u32 = 31;
/// Codes up to this length are found in a table.
const QUICK: u32 = 8;

const CODE_ERROR: Error = Error::Invalid("a code");

/// The coded data of one coefficient in a tile. It is empty if all of them are zero.
#[derive(Debug, Clone, Copy, Default)]
pub struct Chunk<'a> {
    pub data: &'a [u8],
    /// Whether there are bytes instead of codes.
    pub is_plain: bool,
}

/// Codes for bytes.
#[derive(Debug)]
struct Table {
    /// For the next bits: the byte, and the length of its code, or 0 if it is longer.
    quick: Vec<(u8, u8)>,
    /// For each length of the other codes: the first code, and where its byte is.
    /// Codes go up where bytes go down.
    lengths: Vec<Length>,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct Length {
    bits: u32,
    first: u32,
    start: usize,
    count: u32,
}

impl Table {
    /// Reads the lengths of the codes.
    fn parse(bits: &mut BitReader, version: u8) -> Result<Table> {
        let (least, most) = (bits.take(5), bits.take(5));
        if least > most {
            return Err(CODE_ERROR);
        }
        if least == LONGEST {
            return Table::new(Vec::new());
        }
        if most == 0 {
            // One byte for everything, without any bits.
            return Ok(Table {
                quick: Vec::new(),
                lengths: Vec::new(),
                bytes: vec![bits.take(8) as u8],
            });
        }
        let length = length_bits(most - least, version);
        let mut codes = Vec::new();
        let mut add = |byte: u8, bits: &mut BitReader| {
            let length = least + bits.take(length);
            if length > most {
                return Err(CODE_ERROR);
            }
            if length > 0 {
                codes.push((length, byte));
            }
            Ok(())
        };
        if bits.flag() {
            for byte in 0..=255 {
                if bits.flag() {
                    add(byte, bits)?;
                }
            }
        } else {
            for _ in 0..bits.take(5) {
                let byte = bits.take(8) as u8;
                add(byte, bits)?;
            }
        }
        bits.check()?;
        Table::new(codes)
    }

    /// Gives codes to bytes, whose lengths are known.
    fn new(mut codes: Vec<(u32, u8)>) -> Result<Table> {
        codes.sort_by_key(|&(length, byte)| (std::cmp::Reverse(length), byte));
        let bytes = codes.iter().map(|code| code.1).collect();
        let mut quick = vec![(0, 0); 1 << QUICK];
        let mut lengths: Vec<Length> = Vec::new();
        let mut next = 0;
        let mut last = codes.first().map_or(0, |code| code.0);
        for (place, &(length, byte)) in codes.iter().enumerate() {
            next >>= last - length;
            if last != length || place == 0 {
                lengths.push(Length {
                    bits: length,
                    first: next,
                    start: place,
                    count: 0,
                });
            }
            last = length;
            if next >> length != 0 {
                return Err(CODE_ERROR);
            }
            if let Some(length) = lengths.last_mut() {
                length.count += 1;
            }
            if length <= QUICK {
                let rest = QUICK - length;
                let start = (next << rest) as usize;
                quick[start..start + (1 << rest)].fill((byte, length as u8));
            }
            next += 1;
        }
        lengths.retain(|length| length.bits > QUICK);
        lengths.reverse();
        Ok(Table {
            quick,
            lengths,
            bytes,
        })
    }

    #[inline]
    fn read(&self, bits: &mut BitReader) -> Result<u8> {
        if let Some(&(byte, length)) = self.quick.get(bits.peek(QUICK) as usize)
            && length > 0
        {
            bits.skip(length.into());
            return Ok(byte);
        }
        self.read_long(bits)
    }

    #[cold]
    fn read_long(&self, bits: &mut BitReader) -> Result<u8> {
        if self.quick.is_empty() {
            return Ok(self.bytes[0]);
        }
        bits.check()?;
        for length in &self.lengths {
            let place = bits.peek(length.bits).wrapping_sub(length.first);
            if place < length.count {
                bits.skip(length.bits);
                return Ok(self.bytes[length.start + place as usize]);
            }
        }
        Err(CODE_ERROR)
    }
}

/// How many bits the lengths of codes have. Older versions have other rules.
pub fn length_bits(range: u32, version: u8) -> u32 {
    let bits = |number: u32| 32 - number.leading_zeros();
    match version {
        0 => bits(range) + 1,
        1 => bits(range).max(1),
        _ => bits(range),
    }
}

/// Coefficients of one kind, each with the number of zeros after it.
#[derive(Debug)]
pub struct Coefficients<'a> {
    bits: BitReader<'a>,
    /// For the lower bits, the upper bits and the zeros. There are none for plain bytes.
    tables: Option<Box<[Table; 3]>>,
}

impl<'a> Coefficients<'a> {
    /// `None` if all are zero.
    pub fn new(chunk: &Chunk<'a>, version: u8) -> Result<Option<Coefficients<'a>>> {
        if chunk.data.is_empty() {
            return Ok(None);
        }
        let mut bits = BitReader::new(chunk.data);
        let mut parse = || Table::parse(&mut bits, version);
        let tables = match chunk.is_plain {
            true => None,
            false => Some(Box::new([parse()?, parse()?, parse()?])),
        };
        Ok(Some(Coefficients { bits, tables }))
    }

    #[inline]
    fn read(&mut self, table: usize) -> Result<u8> {
        match &self.tables {
            Some(tables) => tables[table].read(&mut self.bits),
            None => {
                let byte = self.bits.take(8) as u8;
                self.bits.check()?;
                Ok(byte)
            }
        }
    }

    pub fn next(&mut self) -> Result<(i16, u32)> {
        let low = i32::from(self.read(0)?);
        let (value, mut has_zeros);
        if low & 1 != 0 {
            let high = i32::from(self.read(1)?);
            value = ((high & 0x7f) << 8 | low & 0xfe) - 0x4000;
            has_zeros = high >= 0x80;
        } else {
            value = (low & 0x7e) - 0x40;
            has_zeros = low >= 0x80;
        }
        let mut zeros = 0;
        let mut count = 0;
        while has_zeros {
            let byte = self.read(2)?;
            zeros = add_digit(zeros, byte, &mut count)?;
            has_zeros = byte >= 0x80;
        }
        Ok(((value >> 1) as i16, zeros))
    }
}

/// Adds 7 bits to a number. `count` is how many of these there were.
fn add_digit(number: u32, byte: u8, count: &mut u32) -> Result<u32> {
    *count += 1;
    match number < 1 << 24 && *count < 9 {
        true => Ok(number << 7 | u32::from(byte & 0x7f)),
        false => Err(Error::Invalid("a number of zeros")),
    }
}

/// Runs of signals that are 0 and 1 in turn.
#[derive(Debug)]
pub struct Signals<'a> {
    bits: BitReader<'a>,
    /// For runs of 0 and of 1. There are none for plain bytes.
    tables: Option<Box<[Table; 2]>>,
    next: bool,
}

impl<'a> Signals<'a> {
    pub fn new(chunk: &Chunk<'a>, version: u8) -> Result<Option<Signals<'a>>> {
        if chunk.data.is_empty() {
            return Ok(None);
        }
        let mut bits = BitReader::new(chunk.data);
        let mut parse = || Table::parse(&mut bits, version);
        let tables = match chunk.is_plain {
            true => None,
            false => Some(Box::new([parse()?, parse()?])),
        };
        let next = bits.take(8) & 1 != 0;
        Ok(Some(Signals { bits, tables, next }))
    }

    /// A signal, and how often it comes, which is at least once.
    pub fn next(&mut self) -> Result<(bool, u32)> {
        // Runs can be empty, but a stream has no reason for many of these.
        for _ in 0..1000 {
            let signal = self.next;
            let (mut length, mut count) = (0, 0);
            loop {
                let byte = match &self.tables {
                    Some(tables) => tables[usize::from(signal)].read(&mut self.bits)?,
                    None => {
                        let byte = self.bits.take(8) as u8;
                        self.bits.check()?;
                        byte
                    }
                };
                length = add_digit(length, byte, &mut count)?;
                if byte < 0x80 {
                    break;
                }
            }
            self.next = !signal;
            if length > 0 {
                return Ok((signal, length));
            }
        }
        Err(Error::Invalid("empty runs"))
    }
}

/// Reads the sizes of chunks. Returns also how many bytes they take.
pub fn sizes(
    data: &[u8],
    count: usize,
    has_differences: bool,
    version: u8,
) -> Result<(Vec<usize>, usize)> {
    let mut bits = BitReader::new(data);
    let tables = [
        Table::parse(&mut bits, version)?,
        Table::parse(&mut bits, version)?,
    ];
    let mut last = 0;
    let mut sizes = Vec::with_capacity(count);
    for _ in 0..count {
        let low = u32::from(tables[0].read(&mut bits)?);
        let (mut value, mut length) = ((low >> 1) as i32, 7);
        if low & 1 != 0 {
            value |= i32::from(tables[1].read(&mut bits)?) << 7;
            length = 15;
        }
        if has_differences {
            value = last + (value << (32 - length) >> (32 - length));
            last = value;
        }
        let size = usize::try_from(value).map_err(|_| Error::Invalid("the size of a tile"))?;
        sizes.push(size);
    }
    bits.check()?;
    Ok((sizes, bits.position().div_ceil(8)))
}
