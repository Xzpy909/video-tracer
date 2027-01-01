//! The coefficients.
//!
//! The stream has first the first coefficient of all blocks, then the second one, and so on.
//! Each token stands for a coefficient, for zeros with one after them, or for the end of
//! several blocks.

use crate::bits::BitReader;
use crate::error::Result;
use crate::scan::ZIGZAG;

use super::blocks::PlaneBlocks;
use super::headers::Codes;

#[derive(Debug, Clone, Copy)]
enum Token {
    /// So many zeros, and then this value.
    Value(u8, i16),
    /// So many blocks have no more coefficients.
    End(u16),
}

/// The tokens of a plane for each place in a block.
#[derive(Debug)]
pub struct PlaneTokens {
    places: [Vec<Token>; 64],
}

/// Reads the coefficients of all planes.
pub fn read(
    bits: &mut BitReader,
    codes: &[Codes],
    planes: &mut [PlaneBlocks; 3],
) -> (Vec<PlaneTokens>, Result<()>) {
    let mut tokens: Vec<_> = (0..3)
        .map(|_| PlaneTokens {
            places: [const { Vec::new() }; 64],
        })
        .collect();
    let result = read_places(bits, codes, planes, &mut tokens);
    (tokens, result.and(bits.check()))
}

/// Which codes a place has.
fn group(place: usize) -> usize {
    match place {
        0 => 0,
        1..=5 => 1,
        6..=14 => 2,
        15..=27 => 3,
        _ => 4,
    }
}

fn read_places(
    bits: &mut BitReader,
    codes: &[Codes],
    planes: &mut [PlaneBlocks; 3],
    tokens: &mut [PlaneTokens],
) -> Result<()> {
    // How many blocks go on up to each place.
    let mut counts = planes.each_ref().map(|plane| [plane.coded.len(); 64]);
    let mut sets = [0; 2];
    // Blocks that end, but have not come yet.
    let mut ends = 0;
    for place in 0..64 {
        if place < 2 {
            sets = [0; 2].map(|_| bits.take(4) as usize);
        }
        let group = group(place);
        for (plane, tokens) in tokens.iter_mut().enumerate() {
            let codes = &codes[16 * group + sets[plane.min(1)]];
            let counts = &mut counts[plane];
            let tokens = &mut tokens.places[place];
            let count = counts[place];
            let mut block = 0;
            let mut ended = 0;
            while block < count {
                if ends == 0 {
                    let token = codes.read(bits)?;
                    if token >= 7 {
                        let (zeros, value) = read_value(bits, token);
                        // Damaged data can have too many.
                        let zeros = zeros.min(63 - place);
                        for count in &mut counts[place + 1..=place + zeros] {
                            *count -= 1;
                        }
                        if place == 0 && zeros == 0 {
                            let block = planes[plane].coded[block];
                            planes[plane].blocks[block as usize].dc = value;
                        }
                        tokens.push(Token::Value(zeros as u8, value));
                        block += 1;
                        continue;
                    }
                    ends = read_end(bits, token);
                }
                let here = ends.min(count - block).min(u16::MAX.into());
                tokens.push(Token::End(here as u16));
                ends -= here;
                block += here;
                ended += here;
            }
            for count in &mut counts[place + 1..] {
                *count -= ended;
            }
        }
    }
    Ok(())
}

/// The same for VP4, where all coefficients of a block come together.
pub fn read_blocks(
    bits: &mut BitReader,
    codes: &[Codes],
    planes: &mut [PlaneBlocks; 3],
) -> (Vec<PlaneTokens>, Result<()>) {
    let mut tokens: Vec<_> = (0..3)
        .map(|_| PlaneTokens {
            places: [const { Vec::new() }; 64],
        })
        .collect();
    let sets = [0; 4].map(|_| bits.take(4) as usize);
    let mut result = Ok(());
    for (index, (plane, tokens)) in planes.iter_mut().zip(&mut tokens).enumerate() {
        let kind = index.min(1);
        // How many more blocks end if they come to a place.
        let mut ends = [0; 64];
        for &block in &plane.coded {
            let dc = &mut plane.blocks[block as usize].dc;
            if result.is_ok() {
                result = read_block(
                    bits,
                    codes,
                    [sets[kind], sets[2 + kind]],
                    &mut ends,
                    tokens,
                    dc,
                );
            }
        }
    }
    (tokens, result.and(bits.check()))
}

fn read_block(
    bits: &mut BitReader,
    codes: &[Codes],
    sets: [usize; 2],
    ends: &mut [usize; 64],
    tokens: &mut PlaneTokens,
    dc: &mut i16,
) -> Result<()> {
    let mut place = 0;
    while place < 64 {
        if ends[place] > 0 {
            ends[place] -= 1;
            tokens.places[place].push(Token::End(1));
            return Ok(());
        }
        let group = group(place);
        let token = codes[16 * group + sets[group.min(1)]].read(bits)?;
        if token < 7 {
            ends[place] = read_end(bits, token);
            continue;
        }
        let (zeros, value) = read_value(bits, token);
        let zeros = zeros.min(63 - place);
        if place == 0 && zeros == 0 {
            *dc = value;
        }
        tokens.places[place].push(Token::Value(zeros as u8, value));
        place += zeros + 1;
    }
    bits.check()
}

/// How many blocks end.
fn read_end(bits: &mut BitReader, token: u16) -> usize {
    let (first, count) =
        [(1, 0), (2, 0), (3, 0), (4, 2), (8, 3), (16, 4), (0, 12)][usize::from(token)];
    match first + bits.take(count) as usize {
        // All that are left.
        0 => usize::MAX,
        count => count,
    }
}

/// The number of zeros and the value after them.
fn read_value(bits: &mut BitReader, token: u16) -> (usize, i16) {
    let signed = |bits: &mut BitReader, first: u32, count: u32| {
        let is_negative = bits.flag();
        let value = (first + bits.take(count)) as i16;
        if is_negative { -value } else { value }
    };
    match token {
        // Only zeros. The last one of them is taken for the value.
        7 => (bits.take(3) as usize, 0),
        8 => (bits.take(6) as usize, 0),
        9 => (0, 1),
        10 => (0, -1),
        11 => (0, 2),
        12 => (0, -2),
        13..=16 => (0, signed(bits, u32::from(token) - 10, 0)),
        17 => (0, signed(bits, 7, 1)),
        18 => (0, signed(bits, 9, 2)),
        19 => (0, signed(bits, 13, 3)),
        20 => (0, signed(bits, 21, 4)),
        21 => (0, signed(bits, 37, 5)),
        22 => (0, signed(bits, 69, 9)),
        23..=27 => (usize::from(token) - 22, signed(bits, 1, 0)),
        _ => {
            // The value comes first, and then the number of zeros.
            let value = signed(bits, 1 + u32::from(token >= 30), u32::from(token >= 30));
            let zeros = match token {
                28 => 6 + bits.take(2),
                29 => 10 + bits.take(3),
                30 => 1,
                _ => 2 + bits.take(1),
            };
            (zeros as usize, value)
        }
    }
}

/// Puts the coefficients of the blocks together again.
pub struct Blocks<'a> {
    tokens: &'a PlaneTokens,
    /// For each place the next token, and how many blocks still end because of the last one.
    next: [(usize, u16); 64],
}

impl<'a> Blocks<'a> {
    pub fn new(tokens: &'a PlaneTokens) -> Blocks<'a> {
        Blocks {
            tokens,
            next: [(0, 0); 64],
        }
    }

    /// Takes the next block. Everything in `values` has to be 0 before. Returns whether there
    /// is anything after the first coefficient, which is only in the block itself. Zeros up to
    /// the end of the block don't count, but those before an end do.
    pub fn take(&mut self, factors: &[i16; 64], values: &mut [i16; 64]) -> bool {
        let mut place = 0;
        let mut count = 0;
        while let Some((next, ends)) = self.next.get_mut(place) {
            count = place;
            if *ends > 0 {
                *ends -= 1;
                break;
            }
            // Without any more tokens, the data is damaged.
            let Some(&token) = self.tokens.places[place].get(*next) else {
                break;
            };
            *next += 1;
            match token {
                Token::End(count) => {
                    *ends = count - 1;
                    break;
                }
                Token::Value(zeros, value) => {
                    place += usize::from(zeros);
                    let target = usize::from(ZIGZAG[place]);
                    values[target] = value.wrapping_mul(factors[target]);
                    place += 1;
                    if value != 0 {
                        count = place;
                    }
                }
            }
        }
        count > 1
    }
}
