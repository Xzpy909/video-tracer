//! Flags for all macroblocks of a picture, which its header has together.

use std::sync::OnceLock;

use super::tables::{self, codes};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::vlc::Vlc;

/// One flag for each macroblock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Bitplane {
    /// Each macroblock starts with its own flag.
    InMacroblocks,
    /// The flags by rows.
    Known(Vec<bool>),
    /// It is the same for all.
    All(bool),
}

struct Codes {
    modes: Vlc,
    pairs: Vlc,
    six: Vlc,
}

fn all_codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| Codes {
        modes: Vlc::new(codes(&tables::PLANE_MODES)),
        pairs: Vlc::new(codes(&tables::PLANE_PAIRS)),
        six: Vlc::new(codes(&tables::PLANE_SIX)),
    })
}

/// Reads flags for some columns, each after a flag that is 0 if all are.
fn read_columns(
    bits: &mut BitReader,
    flags: &mut [bool],
    width: usize,
    columns: std::ops::Range<usize>,
) {
    for x in columns {
        if bits.flag() {
            let column = flags[x..].iter_mut().step_by(width);
            column.for_each(|flag| *flag = bits.flag());
        }
    }
}

/// Reads the flags of a row in the same way.
fn read_row(bits: &mut BitReader, row: &mut [bool]) {
    if bits.flag() {
        row.iter_mut().for_each(|flag| *flag = bits.flag());
    }
}

impl Bitplane {
    pub fn parse(bits: &mut BitReader, width: usize, height: usize) -> Result<Bitplane> {
        let vlcs = all_codes();
        let mut flags = vec![false; width * height];
        let invert = bits.flag();
        let mode = vlcs.modes.read(bits)? as u8;
        match mode {
            tables::RAW => return Ok(Bitplane::InMacroblocks),
            tables::PAIRS | tables::PAIRS_DIFFERENCE => {
                let (first, pairs) = flags.split_at_mut(width * height % 2);
                first.iter_mut().for_each(|flag| *flag = bits.flag());
                for pair in pairs.as_chunks_mut::<2>().0 {
                    let code = vlcs.pairs.read(bits)?;
                    pair[0] = code & 1 != 0;
                    pair[1] = code & 2 != 0;
                }
            }
            tables::SIX | tables::SIX_DIFFERENCE => {
                // Tiles of 2x3 or 3x2 flags, with the rest at the left and the top.
                let is_high = height.is_multiple_of(3) && !width.is_multiple_of(3);
                let (tile_width, tile_height) = if is_high { (2, 3) } else { (3, 2) };
                let (left, top) = (width % tile_width, height % tile_height);
                for y in (top..height).step_by(tile_height) {
                    for x in (left..width).step_by(tile_width) {
                        let code = vlcs.six.read(bits)?;
                        for i in 0..6 {
                            let place = (y + i / tile_width) * width + x + i % tile_width;
                            flags[place] = code >> i & 1 != 0;
                        }
                    }
                }
                read_columns(bits, &mut flags, width, 0..left);
                if top > 0 {
                    read_row(bits, &mut flags[left..width]);
                }
            }
            tables::ROWS => {
                for row in flags.chunks_exact_mut(width) {
                    read_row(bits, row);
                }
            }
            _ => read_columns(bits, &mut flags, width, 0..width),
        }
        if matches!(mode, tables::PAIRS_DIFFERENCE | tables::SIX_DIFFERENCE) {
            for i in 0..flags.len() {
                let left = (i % width > 0).then(|| flags[i - 1]);
                let above = i.checked_sub(width).map(|i| flags[i]);
                flags[i] ^= match (left, above) {
                    (Some(left), Some(above)) if left != above => invert,
                    (Some(left), _) => left,
                    (None, Some(above)) => above,
                    (None, None) => invert,
                };
            }
        } else if invert {
            flags.iter_mut().for_each(|flag| *flag = !*flag);
        }
        match bits.check() {
            Ok(()) => Ok(Bitplane::Known(flags)),
            Err(_) => Err(Error::UnexpectedEnd),
        }
    }

    /// The flag of a macroblock, which can be the next bit.
    #[inline(always)]
    pub fn read(&self, bits: &mut BitReader, macroblock: usize) -> bool {
        match self {
            Bitplane::InMacroblocks => bits.flag(),
            Bitplane::Known(flags) => flags[macroblock],
            Bitplane::All(flag) => *flag,
        }
    }
}
