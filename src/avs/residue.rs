//! Coefficients and the transform.

use super::tables::{CHROMA, FACTORS, INTER, INTRA, SHIFTS, Table};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::scan::ZIGZAG;

/// From this code on, the zeros and the coefficient are written on their own.
const ESCAPE: u32 = 59;

/// Reads an exponential Golomb code.
#[inline]
pub fn read_number(bits: &mut BitReader) -> Result<u32> {
    let zeros = bits.peek(32).leading_zeros();
    if zeros > 24 {
        return Err(Error::Invalid("a code is too long"));
    }
    bits.skip(zeros);
    Ok(bits.take(zeros + 1) - 1)
}

/// Reads one for a number that can be negative.
#[inline]
pub fn read_signed(bits: &mut BitReader) -> Result<i32> {
    let number = read_number(bits)? as i32;
    Ok(match number & 1 {
        0 => -(number >> 1),
        _ => (number >> 1) + 1,
    })
}

/// The same with some bits more.
#[inline]
fn read_longer(bits: &mut BitReader, order: u32) -> Result<u32> {
    let number = read_number(bits)?;
    Ok((number << order) | bits.take(order))
}

/// What a block belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Intra,
    Inter,
    Chroma,
}

/// Reads the coefficients of a block. All of `block` has to be 0.
pub fn read_block(
    bits: &mut BitReader,
    content: Content,
    quantizer: u8,
    block: &mut [i16; 64],
) -> Result<()> {
    let (tables, order): (&[Table], u32) = match content {
        Content::Intra => (&INTRA, 1),
        Content::Inter => (&INTER, 0),
        Content::Chroma => (&CHROMA, 0),
    };
    let mut table = &tables[0];
    let mut others = &tables[1..];
    // The last coefficient comes first.
    let mut found = [(0, 0); 64];
    let mut count = 0;
    loop {
        let code = read_longer(bits, table.order)?;
        if code == table.end {
            break;
        }
        let (value, distance, is_negative) = if code < ESCAPE {
            let code = code - u32::from(code > table.end);
            let (value, distance) = table.pairs[(code / 2) as usize];
            (i32::from(value), u32::from(distance), code & 1 != 0)
        } else {
            let distance = (code - ESCAPE) / 2 + 1;
            // It only says how much larger it is than all that have codes.
            let known = table
                .pairs
                .iter()
                .filter(|pair| u32::from(pair.1) == distance);
            let most = known.map(|pair| i32::from(pair.0)).max().unwrap_or(0);
            let more = read_longer(bits, order)?;
            if more > 32767 {
                return Err(Error::Invalid("a coefficient is too large"));
            }
            (more as i32 + most + 1, distance, code & 1 != 0)
        };
        while value > table.limit {
            let Some((next, rest)) = others.split_first() else {
                break;
            };
            (table, others) = (next, rest);
        }
        let Some(place) = found.get_mut(count) else {
            return Err(Error::Invalid("a block has too many coefficients"));
        };
        *place = (if is_negative { -value } else { value }, distance);
        count += 1;
    }
    bits.check()?;
    let factor = i32::from(FACTORS[usize::from(quantizer)]);
    let shift = SHIFTS[usize::from(quantizer)];
    let mut at = 0;
    for &(value, distance) in found[..count].iter().rev() {
        at += distance as usize;
        let Some(&place) = ZIGZAG.get(at - 1) else {
            return Err(Error::Invalid("a coefficient is outside of its block"));
        };
        let value = i64::from(value) * i64::from(factor) + (1 << shift >> 1);
        block[usize::from(place)] = (value >> shift) as i16;
    }
    Ok(())
}

/// One direction of the transform, for eight rows or columns at once. Everything is 8 times as
/// large as it should be.
#[inline(always)]
fn transform(s: [[i32; 8]; 8]) -> [[i32; 8]; 8] {
    let mut result = [[0; 8]; 8];
    for i in 0..8 {
        let s: [i32; 8] = std::array::from_fn(|k| s[k][i]);
        let a = 3 * s[1] - 2 * s[7];
        let b = 3 * s[3] + 2 * s[5];
        let c = 2 * s[3] - 3 * s[5];
        let d = 2 * s[1] + 3 * s[7];
        let odd = [
            2 * (a + b + d) + b,
            2 * (a - b + c) + a,
            2 * (d - c - b) + d,
            2 * (a - c - d) - c,
        ];
        let (sum, difference) = (8 * (s[0] + s[4]), 8 * (s[0] - s[4]));
        let (e, f) = (4 * s[6] + 10 * s[2], 4 * s[2] - 10 * s[6]);
        let even = [sum + e, difference + f, difference - f, sum - e];
        for k in 0..4 {
            result[k][i] = even[k] + odd[k];
            result[7 - k][i] = even[k] - odd[k];
        }
    }
    result
}

fn turn(block: [[i32; 8]; 8]) -> [[i32; 8]; 8] {
    std::array::from_fn(|y| std::array::from_fn(|x| block[x][y]))
}

/// Turns coefficients into differences, and adds them to the samples.
pub fn add_block(samples: &mut [u8], stride: usize, block: &[i16; 64]) {
    let columns = std::array::from_fn(|x| std::array::from_fn(|y| i32::from(block[8 * y + x])));
    let rounded = |value: i32| i32::from(((value + 4) >> 3) as i16);
    let rows = turn(transform(columns).map(|column| column.map(rounded)));
    let sums = transform(rows);
    for (row, sums) in samples.chunks_mut(stride).zip(sums) {
        for (sample, sum) in row[..8].iter_mut().zip(sums) {
            *sample = (i32::from(*sample) + ((sum + 64) >> 7)).clamp(0, 255) as u8;
        }
    }
}
