//! What comes before the macroblocks of a picture.

use super::Version;
use crate::bits::BitReader;
use crate::error::{Error, Result};

/// What WMV2 has only once, apart from the pictures.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub can_have_long_filter: bool,
    pub has_deblocking: bool,
    pub can_split_blocks: bool,
    pub can_predict_samples: bool,
    pub can_choose_vectors: bool,
    pub can_have_own_tables: bool,
    slices: usize,
}

impl Config {
    pub fn read(data: &[u8]) -> Result<Config> {
        let mut bits = BitReader::new(data);
        // The number of frames and of bits per second.
        bits.skip(5 + 11);
        let config = Config {
            can_have_long_filter: bits.flag(),
            has_deblocking: bits.flag(),
            can_split_blocks: bits.flag(),
            can_predict_samples: bits.flag(),
            can_choose_vectors: bits.flag(),
            can_have_own_tables: bits.flag(),
            slices: bits.take(3) as usize,
        };
        bits.check()?;
        match config.slices {
            0 => Err(Error::Invalid("the picture has no slices")),
            _ => Ok(config),
        }
    }
}

/// What is known from earlier pictures.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// How many rows of macroblocks a slice has. 0 stands for all.
    rows_per_slice: usize,
    /// Whether halves between samples are rounded down in every other picture.
    takes_turns: bool,
    rounds_down: bool,
    bits_per_second: u32,
}

/// How blocks of WMV2 are divided for their transforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    None,
    /// Into an upper and a lower half.
    Rows,
    /// Into a left and a right half.
    Columns,
}

impl Split {
    pub fn read(bits: &mut BitReader) -> Split {
        [Split::None, Split::Rows, Split::Columns][zero_to_two(bits)]
    }
}

/// Reads `0`, `10` or `11`.
pub fn zero_to_two(bits: &mut BitReader) -> usize {
    match bits.flag() {
        true => 1 + bits.take(1) as usize,
        false => 0,
    }
}

#[derive(Debug, Clone)]
pub struct PictureHeader {
    pub is_key: bool,
    pub quant: i32,
    pub rows_per_slice: usize,
    /// Which codes the coefficients have: luma of intra macroblocks, and all others. There
    /// are none if each macroblock has its own choice.
    pub tables: Option<[usize; 2]>,
    pub dc_table: usize,
    pub motion_table: usize,
    pub patterns_table: usize,
    /// Whether every macroblock has a bit that tells whether it is only a copy.
    pub has_copies: bool,
    /// For WMV2, the macroblocks that are only copies.
    pub copies: Vec<bool>,
    /// Whether intra macroblocks are predicted from samples next to them.
    pub uses_samples: bool,
    pub rounds_down: bool,
    pub has_long_filter: bool,
    /// How all blocks are divided. If there is none, macroblocks have their own choice.
    pub split: Option<Split>,
    /// Whether the picture is an I picture of the other kind that WMV2 has.
    pub is_other_kind: bool,
}

/// From this number of bits per second on, macroblocks can have their own tables.
const MANY_BITS: u32 = 50 * 1024;
/// Up to this one, small pictures predict from samples.
const FEW_BITS: u32 = 128 * 1024;

impl PictureHeader {
    /// Reads the header. There is none if the picture is the same as the last one.
    pub fn read(
        bits: &mut BitReader,
        version: Version,
        config: Option<&Config>,
        state: &mut State,
        [width, height]: [usize; 2],
    ) -> Result<Option<PictureHeader>> {
        let [columns, rows] = [width, height].map(|size| size.div_ceil(16));
        // Even if nothing changes, there is one bit for each macroblock, or almost.
        if version != Version::Wmv2 && bits.left() * 8 < columns * rows {
            return Err(Error::UnexpectedEnd);
        }
        if version == Version::V1 {
            if bits.take(32) != 0x100 {
                return Err(Error::Invalid("there is no picture"));
            }
            // The number of the frame.
            bits.skip(5);
        }
        let kind = bits.take(if version == Version::Wmv2 { 1 } else { 2 });
        let is_key = match kind {
            0 => true,
            1 => false,
            _ => return Err(Error::Invalid("there is no such kind of picture")),
        };
        if is_key && version == Version::Wmv2 {
            bits.skip(7);
        }
        let mut header = PictureHeader {
            is_key,
            quant: bits.take(5) as i32,
            rows_per_slice: 0,
            tables: Some([2; 2]),
            dc_table: 0,
            motion_table: 0,
            patterns_table: 3,
            has_copies: false,
            copies: Vec::new(),
            uses_samples: false,
            rounds_down: false,
            has_long_filter: false,
            split: Some(Split::None),
            is_other_kind: false,
        };
        if header.quant == 0 {
            return Err(Error::Invalid("the quantiser is 0"));
        }
        if let Some(config) = config {
            if !header.read_wmv2(bits, config, [columns, rows])? {
                return Ok(None);
            }
            state.rows_per_slice = rows / config.slices;
            // This changes with every picture.
            state.takes_turns = true;
        } else if is_key {
            state.rows_per_slice = match (version, bits.take(5) as usize) {
                (Version::V1, height) if (1..=rows).contains(&height) => height,
                (Version::V1, _) => 0,
                (_, code) => code
                    .checked_sub(0x16)
                    .map_or(0, |count| rows.checked_div(count).unwrap_or(0)),
            };
            if state.rows_per_slice == 0 {
                return Err(Error::Invalid("the height of slices is wrong"));
            }
            if version == Version::Wmv1 {
                state.read_end(bits);
            }
            header.read_tables(bits, version, state);
        } else {
            header.has_copies = version == Version::V1 || bits.flag();
            header.read_tables(bits, version, state);
            header.uses_samples = version == Version::Wmv1
                && width * height < 320 * 240
                && state.bits_per_second <= FEW_BITS;
        }
        header.rows_per_slice = match state.rows_per_slice {
            0 if config.is_some() => return Err(Error::Invalid("there are too many slices")),
            0 => rows,
            rows => rows,
        };
        state.rounds_down = is_key || state.takes_turns && !state.rounds_down;
        header.rounds_down = state.rounds_down;
        bits.check()?;
        Ok(Some(header))
    }

    fn read_tables(&mut self, bits: &mut BitReader, version: Version, state: &State) {
        if version <= Version::V2 {
            return;
        }
        let has_choice = version == Version::Wmv1 && state.bits_per_second > MANY_BITS;
        self.read_choice(bits, has_choice);
    }

    /// Reads which tables there are. They can be different for each macroblock.
    fn read_choice(&mut self, bits: &mut BitReader, has_choice: bool) {
        let is_free = has_choice && bits.flag();
        self.tables = match (is_free, self.is_key) {
            (true, _) => None,
            (false, true) => {
                let others = zero_to_two(bits);
                Some([zero_to_two(bits), others])
            }
            (false, false) => Some([zero_to_two(bits); 2]),
        };
        self.dc_table = bits.take(1) as usize;
        if !self.is_key {
            self.motion_table = bits.take(1) as usize;
        }
    }

    /// Reads the rest of a header of WMV2. Returns false if the picture is a copy.
    fn read_wmv2(
        &mut self,
        bits: &mut BitReader,
        config: &Config,
        [columns, rows]: [usize; 2],
    ) -> Result<bool> {
        if self.is_key {
            self.is_other_kind = config.can_predict_samples && bits.flag();
            if !self.is_other_kind {
                self.read_choice(bits, config.can_have_own_tables);
                if bits.left() * 8 < columns * rows {
                    return Err(Error::UnexpectedEnd);
                }
            }
            return Ok(true);
        }
        self.copies = read_copies(bits, columns, rows)?;
        if self.copies.is_empty() {
            return Ok(false);
        }
        // The tables take turns for large quantisers.
        let order = [[0, 2, 1], [1, 0, 2], [2, 1, 0]];
        let quants = usize::from(self.quant > 10) + usize::from(self.quant > 20);
        self.patterns_table = order[quants][zero_to_two(bits)];
        self.has_long_filter = config.can_have_long_filter && bits.flag();
        if config.can_split_blocks {
            self.split = match bits.flag() {
                true => Some(Split::read(bits)),
                false => None,
            };
        }
        self.read_choice(bits, config.can_have_own_tables);
        Ok(true)
    }
}

/// Reads which macroblocks of a picture of WMV2 are only copies. The list is empty if all
/// rows or all columns are.
fn read_copies(bits: &mut BitReader, columns: usize, rows: usize) -> Result<Vec<bool>> {
    let count = columns * rows;
    let mut copies = vec![false; count];
    match bits.take(2) {
        0 => {}
        1 if bits.left() < count => return Err(Error::UnexpectedEnd),
        1 => copies.fill_with(|| bits.flag()),
        kind => {
            let (lines, length, step) = match kind {
                2 => (rows, columns, 1),
                _ => (columns, rows, columns),
            };
            let mut are_all = true;
            for line in 0..lines {
                bits.check()?;
                let start = if step == 1 { line * columns } else { line };
                let is_whole = bits.flag();
                are_all &= is_whole;
                for i in 0..length {
                    copies[start + i * step] = is_whole || bits.flag();
                }
            }
            bits.check()?;
            if are_all {
                return Ok(Vec::new());
            }
        }
    }
    Ok(copies)
}

impl State {
    /// Reads what WMV1 has in the header of I pictures, and version 3 at their end.
    fn read_end(&mut self, bits: &mut BitReader) {
        bits.skip(5);
        self.bits_per_second = 1024 * bits.take(11);
        self.takes_turns = bits.flag();
    }

    /// Looks for more after the last macroblock of an I picture. Without anything there,
    /// rounding stays the same in all pictures.
    pub fn finish(&mut self, bits: &mut BitReader, version: Version) {
        if version != Version::V3 {
            return;
        }
        match bits.left() {
            17..25 => self.read_end(bits),
            0..17 => self.takes_turns = false,
            _ => {}
        }
    }
}
