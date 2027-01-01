//! Reads the coefficients of AVS3.

use super::arithmetic::{Arithmetic, CoefficientContexts};
use super::transform::Block;
use crate::avs2::arithmetic::Coder;
use crate::error::{Error, Result};
use std::sync::OnceLock;

/// By how much a level is shifted after the multiplication, for each quantizer.
#[rustfmt::skip]
const SHIFTS: [u8; 80] = [
    14, 14, 14, 14, 14, 14, 14, 14, 13, 13, 13, 13, 13, 13, 13, 13,
    13, 12, 12, 12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11, 11, 11,
    11, 10, 10, 10, 10, 10, 10, 10, 10,  9,  9,  9,  9,  9,  9,  9,
     9,  8,  8,  8,  8,  8,  8,  8,  7,  7,  7,  7,  7,  7,  7,  7,
     6,  6,  6,  6,  6,  6,  6,  6,  5,  5,  5,  5,  5,  5,  5,  5,
];

#[rustfmt::skip]
const FACTORS: [u16; 80] = [
    32768, 36061, 38968, 42495, 46341, 50535, 55437, 60424,
    32932, 35734, 38968, 42495, 46177, 50535, 55109, 59933,
    65535, 35734, 38968, 42577, 46341, 50617, 55027, 60097,
    32809, 35734, 38968, 42454, 46382, 50576, 55109, 60056,
    65535, 35734, 38968, 42495, 46320, 50515, 55109, 60076,
    65535, 35744, 38968, 42495, 46341, 50535, 55099, 60087,
    65535, 35734, 38973, 42500, 46341, 50535, 55109, 60097,
    32771, 35734, 38965, 42497, 46341, 50535, 55109, 60099,
    32768, 36061, 38968, 42495, 46341, 50535, 55437, 60424,
    32932, 35734, 38968, 42495, 46177, 50535, 55109, 59933,
];

/// Weights for the quantizer, for 4x4 coefficients and for 8x8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matrices {
    pub small: [u8; 16],
    pub large: [u8; 64],
}

/// How levels become coefficients.
pub struct Quantizer<'a> {
    pub number: u8,
    pub matrices: Option<&'a Matrices>,
    pub bits: u32,
}

type Order = Box<[(u8, u8)]>;

/// The place of each coefficient in the order of the stream, as its column and its row: along
/// the diagonals, forth and back.
fn order(log_width: u32, log_height: u32) -> &'static [(u8, u8)] {
    static ORDERS: [[OnceLock<Order>; 5]; 5] = [const { [const { OnceLock::new() }; 5] }; 5];
    ORDERS[log_width as usize - 2][log_height as usize - 2].get_or_init(|| {
        let (width, height) = (1usize << log_width, 1usize << log_height);
        let mut order = Vec::with_capacity(width * height);
        for diagonal in 0..width + height - 1 {
            let first = diagonal.saturating_sub(height - 1);
            let count = diagonal.min(width - 1) + 1 - first;
            for step in 0..count {
                let x = match diagonal % 2 {
                    0 => first + step,
                    _ => first + count - 1 - step,
                };
                order.push((x as u8, (diagonal - x) as u8));
            }
        }
        order.into()
    })
}

/// Reads the coefficients of a block. Returns how many columns and rows have some. Only the
/// first 32 of each can, and others in the stream mean nothing.
pub fn read(
    coder: &mut Arithmetic,
    contexts: &mut CoefficientContexts,
    (log_width, log_height): (u32, u32),
    quantizer: &Quantizer,
    block: &mut Block,
) -> Result<(usize, usize)> {
    let order = order(log_width, log_height);
    block[..order.len()].fill(0);
    let shift = u32::from(SHIFTS[usize::from(quantizer.number)]) + 1 + quantizer.bits
        - (15 - ((log_width + log_height) >> 1));
    let factor = i64::from(FACTORS[usize::from(quantizer.number)]);
    let half = 1 << (shift - 1);
    let is_uneven = (log_width + log_height) % 2 == 1;
    let is_smallest = (log_width, log_height) == (2, 2);
    let weight_shift = log_width.max(log_height).saturating_sub(3);
    let (mut columns, mut rows) = (0, 0);
    let mut before = 5;
    let mut place = 0;
    loop {
        let mut run = coder.count(&mut contexts.run[before], 16);
        if run == 16 {
            run += coder.number()?;
        }
        let mut level = coder.count(&mut contexts.level[before], 8);
        if level == 8 {
            level += coder.number()?;
        }
        let level = i64::from(level) + 1;
        let is_negative = coder.even_bit();
        place += run as usize;
        let Some(&(x, y)) = order.get(place).filter(|_| level < 1 << 15) else {
            return Err(Error::Invalid("coefficients"));
        };
        let (x, y) = (usize::from(x), usize::from(y));
        if x.max(y) < 32 {
            let value = if is_negative { -level } else { level };
            let product = match quantizer.matrices {
                None => value * factor,
                Some(matrices) => {
                    let weight = match is_smallest {
                        true => matrices.small[4 * y + x],
                        false => matrices.large[8 * (y >> weight_shift) + (x >> weight_shift)],
                    };
                    (((value * i64::from(weight)) >> 2) * factor) >> 4
                }
            };
            let mut value = ((product + half) >> shift).clamp(-32768, 32767) as i32;
            if is_uneven {
                value = (value * 181 + 128) >> 8;
            }
            block[(y << log_width) + x] = value;
            columns = columns.max(x + 1);
            rows = rows.max(y + 1);
        }
        place += 1;
        if place == order.len() {
            break;
        }
        let last_place = &mut contexts.last_place[place.ilog2() as usize];
        if coder.bit_of_two(&mut contexts.last[before], last_place) {
            break;
        }
        before = (level as usize - 1).min(5);
    }
    Ok((columns, rows))
}
