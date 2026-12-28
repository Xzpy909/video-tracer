//! Reads the coefficients of blocks.

use std::sync::OnceLock;

use super::headers::{PictureHeader, QuantizerChanges, two_to_zero, zero_to_two};
use super::tables::{self, codes};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::vlc::Vlc;

/// One table for coefficients.
pub(crate) struct Table {
    codes: Vlc,
    /// The largest value that has a code, for each number of zeros before it. First
    /// for coefficients that others follow, then for the last ones.
    pub largest: [[u8; 64]; 2],
    /// The most zeros, for each value.
    pub longest: [[u8; 64]; 2],
}

impl Table {
    fn new(list: &[(u8, u16)]) -> Table {
        let mut table = Table {
            codes: Vlc::new(codes(list)),
            largest: [[0; 64]; 2],
            longest: [[0; 64]; 2],
        };
        for (_, value) in list {
            if let Some((is_last, zeros, size)) = split(*value) {
                let largest = &mut table.largest[usize::from(is_last)][zeros];
                *largest = (*largest).max(size as u8);
                let longest = &mut table.longest[usize::from(is_last)][size];
                *longest = (*longest).max(zeros as u8);
            }
        }
        table
    }

    /// Reads one coefficient without its sign. There is none for an escape code.
    pub fn read(&self, bits: &mut BitReader) -> Result<Option<(bool, usize, usize)>> {
        Ok(split(self.codes.read(bits)?))
    }
}

/// Splits what a code stands for: whether it is the last one, the zeros before it, and
/// its size.
fn split(value: u16) -> Option<(bool, usize, usize)> {
    if value == tables::ESCAPE || value == tables::NONE.into() {
        return None;
    }
    let is_last = value & tables::LAST != 0;
    Some((
        is_last,
        usize::from(value >> 6 & 63),
        usize::from(value & 63),
    ))
}

pub(crate) fn table(index: usize) -> &'static Table {
    static TABLES: OnceLock<[Table; 8]> = OnceLock::new();
    &TABLES.get_or_init(|| tables::COEFFICIENTS.map(Table::new))[index]
}

/// Codes for the first coefficient of luma and chroma blocks.
pub(crate) fn dc_codes(table: usize) -> &'static [Vlc; 2] {
    static CODES: OnceLock<[[Vlc; 2]; 2]> = OnceLock::new();
    &CODES.get_or_init(|| {
        [0, 1]
            .map(|i| [&tables::DC_LUMA, &tables::DC_CHROMA].map(|lists| Vlc::new(codes(&lists[i]))))
    })[table]
}

/// Reads the coefficients of a slice.
pub(super) struct Coefficients {
    tables: [&'static Table; 2],
    dc: &'static [Vlc; 2],
    /// Whether the size of values without a code is written in the way for small
    /// quantizers.
    has_large_values: bool,
    /// How many bits there are for zeros and for values, once that is known.
    pub lengths: Option<(u32, u32)>,
}

impl Coefficients {
    pub fn new(header: &PictureHeader) -> Coefficients {
        Coefficients {
            tables: header.coefficient_tables.map(table),
            dc: dc_codes(header.dc_table),
            has_large_values: header.quantizer < 8
                || header.quantizer_changes != QuantizerChanges::None,
            lengths: None,
        }
    }

    /// Reads the difference for the first coefficient of an intra block.
    pub fn read_dc(&self, bits: &mut BitReader, is_chroma: bool, quantizer: i32) -> Result<i32> {
        let value = self.dc[usize::from(is_chroma)].read(bits)?;
        if value == 0 {
            return Ok(0);
        }
        // Small quantizers have more values.
        let more = match quantizer {
            1 => 2,
            2 => 1,
            _ => 0,
        };
        let value = if value == tables::DC_ESCAPE.into() {
            bits.take(8 + more) as i32
        } else {
            ((i32::from(value) - 1) << more) + bits.take(more) as i32 + 1
        };
        Ok(if bits.flag() { -value } else { value })
    }

    /// Reads one coefficient: whether it is the last one of the block, how many zeros
    /// are before it, and its value. `set` is 0 for luma of intra blocks.
    #[inline(always)]
    fn read(&mut self, bits: &mut BitReader, set: usize) -> Result<(bool, usize, i32)> {
        let (is_last, zeros, size) = match self.tables[set].read(bits)? {
            Some(coefficient) => coefficient,
            None => return self.read_escaped(bits, set),
        };
        Ok((is_last, zeros, with_sign(bits, size as i32)))
    }

    fn read_escaped(&mut self, bits: &mut BitReader, set: usize) -> Result<(bool, usize, i32)> {
        let table = self.tables[set];
        let way = two_to_zero(bits);
        if way < 2 {
            let coefficient = table.read(bits)?;
            let no_code = Error::Invalid("a coefficient has two escape codes");
            let (is_last, mut zeros, mut size) = coefficient.ok_or(no_code)?;
            match way {
                0 => size += usize::from(table.largest[usize::from(is_last)][zeros]),
                _ => zeros += usize::from(table.longest[usize::from(is_last)][size]) + 1,
            }
            return Ok((is_last, zeros, with_sign(bits, size as i32)));
        }
        let is_last = bits.flag();
        let (for_zeros, for_value) = match self.lengths {
            Some(lengths) => lengths,
            None => {
                let for_value = if self.has_large_values {
                    match bits.take(3) {
                        0 => 8 + bits.take(2),
                        length => length,
                    }
                } else {
                    2 + (0..6).take_while(|_| !bits.flag()).count() as u32
                };
                *self.lengths.insert((3 + bits.take(2), for_value))
            }
        };
        let zeros = bits.take(for_zeros) as usize;
        let is_negative = bits.flag();
        let size = bits.take(for_value) as i32;
        #[cfg(test)]
        if size == 0 {
            // FFmpeg makes a small value of it if there is a gap around zero.
            super::random::note_coefficient(i32::MAX);
        }
        Ok((is_last, zeros, if is_negative { -size } else { size }))
    }

    /// Reads the coefficients of a block, or of a part of one, from the place `first` of
    /// a scan on.
    #[inline(always)]
    pub fn read_block(
        &mut self,
        bits: &mut BitReader,
        set: usize,
        first: usize,
        scan: &[u8],
        mut store: impl FnMut(usize, i32),
    ) -> Result<()> {
        let mut at = first;
        loop {
            let (is_last, zeros, value) = self.read(bits, set)?;
            at += zeros;
            let too_many = Error::Invalid("a block has too many coefficients");
            let place = *scan.get(at).ok_or(too_many)?;
            store(place.into(), value);
            at += 1;
            if is_last {
                return Ok(());
            }
        }
    }
}

#[inline(always)]
fn with_sign(bits: &mut BitReader, size: i32) -> i32 {
    if bits.flag() { -size } else { size }
}

/// How the blocks of a macroblock are divided for their transforms.
#[derive(Debug, Clone, Copy)]
pub(super) struct Splits {
    /// For all blocks, or if there is none each has its own.
    way: Option<u8>,
    /// Whether it is for the whole picture.
    is_for_picture: bool,
    /// Whether it is for more than the first block.
    is_for_all: bool,
    is_first: bool,
}

/// How one block is divided, and which quarters have coefficients: bit 3 for the first
/// one.
pub(super) type Split = (u8, u32);

/// Codes for this, for one range of quantizers.
struct SplitCodes {
    macroblocks: Vlc,
    blocks: Vlc,
    quarters: Vlc,
}

fn split_codes(table: usize) -> &'static SplitCodes {
    static CODES: OnceLock<[SplitCodes; 3]> = OnceLock::new();
    &CODES.get_or_init(|| {
        std::array::from_fn(|i| SplitCodes {
            macroblocks: Vlc::new(codes(&tables::TRANSFORMS_MACROBLOCK[i])),
            blocks: Vlc::new(codes(&tables::TRANSFORMS_BLOCK[i])),
            quarters: Vlc::new(codes(&tables::QUARTER_PATTERNS[i])),
        })
    })[table]
}

impl Splits {
    /// Reads what is known for a whole macroblock. It only follows if there are
    /// coefficients that need it.
    pub fn read(bits: &mut BitReader, header: &PictureHeader, is_needed: bool) -> Result<Splits> {
        let is_for_picture = header.split.is_some();
        let (way, is_for_all) = match header.split {
            Some(way) => (way, true),
            None if is_needed => {
                let way = split_codes(header.transform_table).macroblocks.read(bits)?;
                (way as u8 & 7, way & 8 != 0)
            }
            None => (tables::split::WHOLE, true),
        };
        Ok(Splits {
            way: Some(way),
            is_for_picture,
            is_for_all,
            is_first: true,
        })
    }

    /// Reads how the next block with coefficients is divided.
    pub fn next(
        &mut self,
        bits: &mut BitReader,
        header: &PictureHeader,
        is_final: bool,
    ) -> Result<Split> {
        use tables::split::*;
        let codes = split_codes(header.transform_table);
        let is_first = std::mem::replace(&mut self.is_first, false);
        let has_way = self.way.is_some();
        let way = match self.way {
            Some(way) => way,
            None => codes.blocks.read(bits)? as u8,
        };
        if !self.is_for_all {
            self.way = None;
        }
        let has_pattern = self.is_for_picture
            || has_way && self.is_for_all && !is_first
            || !is_final && !is_first;
        // Which halves have coefficients: bit 1 for the first one.
        let halves = match way {
            WHOLE => return Ok((WHOLE, 15)),
            QUARTERS => return Ok((QUARTERS, codes.quarters.read(bits)?.into())),
            _ if has_pattern => match zero_to_two(bits) {
                0 => 3,
                half => half,
            },
            LOWER | RIGHT => 1,
            UPPER | LEFT => 2,
            _ => 3,
        };
        Ok(match way {
            LOWER | UPPER | ROWS => (ROWS, (halves & 2) * 6 + (halves & 1) * 3),
            _ => (COLUMNS, halves * 5),
        })
    }
}
