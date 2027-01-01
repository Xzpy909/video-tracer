//! The coefficients of a macroblock. There are two ways to store them.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

use super::huffman::{self, TOKENS};
use super::models::{Models, Values};
use super::range::{RangeReader, Tree};
use super::tables::{EXTRA_BITS, GROUPS};

/// The transformed samples of a block.
#[derive(Debug, Clone)]
pub struct Block {
    /// In the order of the rows. All but the first one are multiplied already.
    pub values: [i16; 64],
    /// How many coefficients there are in the stream, up to 63.
    pub count: usize,
}

impl Block {
    pub const EMPTY: Block = Block {
        values: [0; 64],
        count: 0,
    };
}

/// Whether the blocks above a macroblock or to the left of it have a first coefficient. These
/// are the two next blocks of luma, and then those of chroma.
pub type HasDc = [bool; 4];

/// For each block of a macroblock, which of these is to the left and which is above.
pub const LEFT: [usize; 6] = [0, 0, 1, 1, 2, 3];
pub const ABOVE: [usize; 6] = [0, 1, 0, 1, 2, 3];

/// The least absolute value for each token from 1 to 10. Then there can be more bits.
pub const LEAST: [i16; 11] = [0, 1, 2, 3, 4, 5, 7, 11, 19, 35, 67];

/// The end of a block.
pub const END: usize = 11;

/// All tokens. 0 is for zeros.
const TOKEN_TREE: &Tree = &[
    [1, 2],
    [!(END as i8), !0],
    [!1, 3],
    [4, 6],
    [!2, 5],
    [!3, !4],
    [7, 8],
    [!5, !6],
    [9, 10],
    [!7, !8],
    [!9, !10],
];

/// The part of it for large values, from node 6 on. The result is less by 5.
pub const LARGE_TREE: &Tree = &[[1, 2], [!0, !1], [3, 4], [!2, !3], [!4, !5]];

/// The number of zeros, or 0 for more than 8.
pub const RUN_TREE: &Tree = &[
    [1, 4],
    [2, 3],
    [!1, !2],
    [!3, !4],
    [5, !0],
    [6, 7],
    [!5, !6],
    [!7, !8],
];

/// Where the coefficients are.
pub enum Source<'a> {
    /// Between everything else.
    Shared,
    /// In a part of their own.
    Range(RangeReader<'a>),
    /// In a part of their own, with Huffman codes.
    Huffman(Box<HuffmanReader<'a>>),
}

/// Reads coefficients from an arithmetic coder.
pub struct Contexts {
    dc: [[[u8; 5]; 3]; 2],
    ends: Ends,
}

/// For how many macroblocks there was hardly any data left.
#[derive(Default)]
pub struct Ends(usize);

/// Encoders leave out zeros at the end of the data, which can be enough for a few macroblocks.
const MOST_ENDS: usize = 10;

impl Ends {
    /// Looks at the data before each macroblock.
    pub fn check(&mut self, range: &RangeReader) -> Result<()> {
        self.0 += usize::from(range.is_at_end());
        match self.0 > MOST_ENDS {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        }
    }
}

impl Contexts {
    pub fn new(models: &Models) -> Contexts {
        Contexts {
            dc: models.dc_contexts(),
            ends: Ends::default(),
        }
    }

    pub fn read(
        &mut self,
        range: &mut RangeReader,
        models: &Models,
        factor: i16,
        [left, above]: [&mut HasDc; 2],
        blocks: &mut [Block; 6],
    ) -> Result<()> {
        self.ends.check(range)?;
        for (index, block) in blocks.iter_mut().enumerate() {
            let is_chroma = usize::from(index >= 4);
            let (left, above) = (&mut left[LEFT[index]], &mut above[ABOVE[index]]);
            let nearby = usize::from(*left) + usize::from(*above);
            let first = &self.dc[is_chroma][nearby];
            read_block(range, models, is_chroma, first, factor, block);
            *left = block.values[0] != 0;
            *above = *left;
        }
        Ok(())
    }
}

/// Reads a block. `first` has other probabilities for the first nodes of the tree, which
/// are only for the first coefficient.
fn read_block(
    range: &mut RangeReader,
    models: &Models,
    is_chroma: usize,
    first: &[u8; 5],
    factor: i16,
    block: &mut Block,
) {
    let mut values: &Values = &models.dc[is_chroma];
    let mut nodes: &[u8] = first;
    let mut index = 0;
    let mut is_after_zero = false;
    loop {
        // After zeros there is always something else.
        let before = if is_after_zero && index > 1 || range.read(nodes[0]) {
            let value = read_value(range, nodes, values);
            let is_one = value == 1;
            let value = if range.flag() { -value } else { value };
            let place = ZIGZAG[usize::from(models.places[index])];
            block.values[usize::from(place)] = match index {
                0 => value,
                _ => value.wrapping_mul(factor),
            };
            index += 1;
            if is_one { 1 } else { 2 }
        } else {
            if index == 0 {
                index = 1;
            } else {
                if !range.read(nodes[1]) {
                    break;
                }
                let runs = &models.runs[usize::from(index >= 6)];
                index += match range.tree(RUN_TREE, runs) {
                    0 => (0..6).fold(9, |run, bit| {
                        run + (usize::from(range.read(runs[8 + bit])) << bit)
                    }),
                    run => run,
                };
            }
            0
        };
        if index >= 64 {
            break;
        }
        is_after_zero = before == 0;
        values = &models.ac[is_chroma][before][usize::from(GROUPS[index])];
        nodes = values;
    }
    block.count = index.min(63);
}

/// Reads an absolute value that is not 0.
#[inline(always)]
fn read_value(range: &mut RangeReader, nodes: &[u8], values: &Values) -> i16 {
    if !range.read(nodes[2]) {
        return 1;
    }
    if !range.read(nodes[3]) {
        return match range.read(nodes[4]) {
            true => 3 + i16::from(range.read(values[5])),
            false => 2,
        };
    }
    let size = range.tree(LARGE_TREE, &values[6..]);
    read_large(range, size)
}

/// Reads the rest of an absolute value with one of the last six tokens.
#[inline(always)]
pub fn read_large(range: &mut RangeReader, size: usize) -> i16 {
    let bits = [1, 2, 3, 4, 5, 11][size];
    let more = (0..bits).rev().map(|bit| {
        let probability = EXTRA_BITS[size][bit];
        i16::from(range.read(probability)) << bit
    });
    LEAST[size + 5] + more.sum::<i16>()
}

/// The codes for tokens.
pub fn token_codes(values: &Values) -> Vec<(u32, u8, u16)> {
    huffman::codes(TOKEN_TREE, values, TOKENS, |token| token)
}

/// The codes for numbers of zeros. Here 0 stands for one zero, and 8 for more than eight.
pub fn run_codes(runs: &[u8; 14]) -> Vec<(u32, u8, u16)> {
    huffman::codes(RUN_TREE, runs, 9, |run| (run + 8) % 9)
}

/// Reads coefficients with Huffman codes.
pub struct HuffmanReader<'a> {
    bits: BitReader<'a>,
    /// For luma and for chroma.
    dc: [Vlc; 2],
    ac: [[[Vlc; 4]; 3]; 2],
    runs: [Vlc; 2],
    /// How many of the next blocks have no first coefficient, and how many have no other one.
    empty: [[u32; 2]; 2],
}

impl<'a> HuffmanReader<'a> {
    pub fn new(data: &'a [u8], models: &Models) -> HuffmanReader<'a> {
        HuffmanReader {
            bits: BitReader::new(data),
            dc: models
                .dc
                .each_ref()
                .map(|values| Vlc::new(token_codes(values))),
            ac: models.ac.each_ref().map(|models| {
                let groups = |models: &[Values; 6]| {
                    [0, 1, 2, 3].map(|group| Vlc::new(token_codes(&models[group])))
                };
                models.each_ref().map(groups)
            }),
            runs: models.runs.map(|runs| Vlc::new(run_codes(&runs))),
            empty: [[0; 2]; 2],
        }
    }

    pub fn read(&mut self, models: &Models, factor: i16, blocks: &mut [Block; 6]) -> Result<()> {
        for (index, block) in blocks.iter_mut().enumerate() {
            self.read_block(models, usize::from(index >= 4), factor, block)?;
        }
        Ok(())
    }

    fn read_block(
        &mut self,
        models: &Models,
        is_chroma: usize,
        factor: i16,
        block: &mut Block,
    ) -> Result<()> {
        let bits = &mut self.bits;
        let mut codes = &self.dc[is_chroma];
        let mut index = 0;
        loop {
            let mut before = 0;
            let empty = self.empty.get_mut(index).map(|empty| &mut empty[is_chroma]);
            match empty {
                Some(empty) if *empty > 0 => {
                    *empty -= 1;
                    if index == 1 {
                        break;
                    }
                    index = 1;
                }
                empty => {
                    if bits.left() == 0 {
                        return Err(Error::UnexpectedEnd);
                    }
                    let token = usize::from(codes.read(bits)?);
                    match (token, empty) {
                        (0, Some(empty)) if index == 0 => {
                            *empty = read_empty(bits);
                            index = 1;
                        }
                        (0, _) => {
                            let run = self.runs[usize::from(index >= 6)].read(bits)?;
                            index += 1 + usize::from(run);
                            if run == 8 {
                                index += bits.take(6) as usize;
                            }
                        }
                        (END, empty) => {
                            if let (1, Some(empty)) = (index, empty) {
                                *empty = read_empty(bits);
                            }
                            break;
                        }
                        _ => {
                            let more = bits.take(match token {
                                0..=4 => 0,
                                5..=9 => token as u32 - 4,
                                _ => 11,
                            });
                            let value = LEAST[token] + more as i16;
                            before = if value == 1 { 1 } else { 2 };
                            let value = if bits.flag() { -value } else { value };
                            let place = ZIGZAG[usize::from(models.places[index])];
                            block.values[usize::from(place)] = match index {
                                0 => value,
                                _ => value.wrapping_mul(factor),
                            };
                            index += 1;
                        }
                    }
                }
            }
            if index >= 64 {
                break;
            }
            codes = &self.ac[is_chroma][before][usize::from(GROUPS[index].min(3))];
        }
        block.count = index.min(63);
        Ok(())
    }
}

/// Reads how many more blocks are empty.
fn read_empty(bits: &mut BitReader) -> u32 {
    match bits.take(2) {
        2 => 2 + bits.take(2),
        3 => match bits.flag() {
            false => 6 + bits.take(2),
            true => 10 + bits.take(6),
        },
        count => count,
    }
}
