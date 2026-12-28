//! What applies to more than one slice.

use crate::error::{Error, Result};
use crate::picture::ChromaFormat;

use super::range::{EVEN, RangeCoder, States, Transitions};

/// The most slices that a frame can have.
const MOST_SLICES: usize = 1024;
/// The most memory for what slices learn about their samples. Real video needs far less.
const MOST_STATES: usize = 1 << 29;

/// How numbers are stored.
#[derive(Clone)]
pub(super) enum Coding {
    /// With Golomb and Rice codes, which is faster.
    Golomb,
    Range(Box<Transitions>),
}

/// How the difference of two samples next to each other changes what is expected.
#[derive(Clone)]
pub(super) struct Contexts {
    /// For 5 pairs of samples around the next one: what to add for a difference.
    pub steps: [[i16; 256]; 5],
    pub count: usize,
    /// Whether the last two pairs matter.
    pub has_far_pairs: bool,
    /// The states at a key frame, if they are not even.
    pub first_states: Option<Vec<States>>,
}

impl Contexts {
    fn read(coder: &mut RangeCoder) -> Result<Contexts> {
        let mut steps = [[0; 256]; 5];
        let mut count = 1usize;
        for steps in &mut steps {
            let mut states = [EVEN; 32];
            let mut level = 0;
            let mut at = 0;
            while at < 128 {
                let size = coder.unsigned(&mut states) as usize + 1;
                let Some(steps) = steps[..128].get_mut(at..at + size) else {
                    return Err(Error::Invalid("the ranges of a table"));
                };
                steps.fill((level * count) as i16);
                at += size;
                level += 1;
            }
            for i in 1..128 {
                steps[256 - i] = -steps[i];
            }
            steps[128] = -steps[127];
            count *= 2 * level - 1;
            if count > 1 << 15 {
                return Err(Error::Invalid("a table has too many contexts"));
            }
        }
        Ok(Contexts {
            has_far_pairs: steps[3][127] != 0 || steps[4][127] != 0,
            steps,
            // Those with a negative number are the same as their counterpart.
            count: count.div_ceil(2),
            first_states: None,
        })
    }
}

#[derive(Clone)]
pub(super) struct Header {
    pub version: u32,
    /// Changes of version 3 while it was being made.
    pub revision: u32,
    pub coding: Coding,
    pub is_rgb: bool,
    pub bit_depth: u8,
    pub chroma: ChromaFormat,
    pub has_alpha: bool,
    /// The number of slices in each direction.
    pub columns: usize,
    pub rows: usize,
    /// Which slices can choose from.
    pub contexts: Vec<Contexts>,
    /// Whether slices have checksums.
    pub has_checksums: bool,
}

impl Header {
    /// Reads what containers store apart from the frames. Only newer versions have it.
    pub fn from_config(config: &[u8]) -> Result<Header> {
        let transitions = Transitions::default();
        let mut coder = RangeCoder::new(config, &transitions);
        let mut states = [EVEN; 32];
        let version = coder.unsigned(&mut states);
        let has_checksum = config.len() >= 4 && checksum(config) == 0;
        match version {
            0 | 1 => return Err(Error::Invalid("the version")),
            // FFmpeg writes a checksum here too, but does not check it.
            2 => {}
            3 if has_checksum => {}
            3 => return Err(Error::Invalid("the checksum of the header")),
            _ => return Err(Error::Unsupported("this version of FFV1")),
        }
        if has_checksum {
            // The last numbers can reach beyond the end, where zeros are left out. So the
            // checksum must not get there.
            coder.shorten(config.len() - 4);
        }
        let revision = match version {
            2 => 0,
            _ => coder.unsigned(&mut states),
        };
        let mut header = Header::read_format(&mut coder, &mut states, version, revision)?;
        header.columns = coder.unsigned(&mut states) as usize + 1;
        header.rows = coder.unsigned(&mut states) as usize + 1;
        if header.slices() > MOST_SLICES {
            return Err(Error::Invalid("the number of slices"));
        }
        let count = coder.unsigned(&mut states);
        if !(1..=8).contains(&count) {
            return Err(Error::Invalid("the number of tables"));
        }
        for _ in 0..count {
            header.contexts.push(Contexts::read(&mut coder)?);
        }
        let mut number_states = [[EVEN; 32]; 32];
        for contexts in &mut header.contexts {
            if !coder.bit(&mut states[0]) {
                continue;
            }
            let mut last = [EVEN; 32];
            let mut first_states = Vec::with_capacity(contexts.count);
            for _ in 0..contexts.count {
                for (state, number_states) in last.iter_mut().zip(&mut number_states) {
                    *state = state.wrapping_add(coder.signed(number_states) as u8);
                }
                first_states.push(last);
            }
            contexts.first_states = Some(first_states);
        }
        if version > 2 {
            header.has_checksums = match coder.unsigned(&mut states) {
                0 => false,
                1 => true,
                _ => return Err(Error::Unsupported("this kind of checksum")),
            };
            // It goes on with whether all frames are key frames.
        }
        if coder.is_past_end() {
            return Err(Error::UnexpectedEnd);
        }
        header.check_states()?;
        Ok(header)
    }

    /// Reads what older versions have at the start of a key frame.
    pub fn from_frame(coder: &mut RangeCoder) -> Result<Header> {
        let mut states = [EVEN; 32];
        let version = coder.unsigned(&mut states);
        if version > 1 {
            return Err(Error::Missing("the header"));
        }
        let mut header = Header::read_format(coder, &mut states, version, 0)?;
        header.contexts.push(Contexts::read(coder)?);
        if coder.is_past_end() {
            return Err(Error::UnexpectedEnd);
        }
        Ok(header)
    }

    fn read_format(
        coder: &mut RangeCoder,
        states: &mut States,
        version: u32,
        revision: u32,
    ) -> Result<Header> {
        let coding = match coder.unsigned(states) {
            0 => Coding::Golomb,
            1 => Coding::Range(Box::default()),
            2 => Coding::Range(Box::new(Transitions::read(coder, states))),
            _ => return Err(Error::Invalid("how numbers are stored")),
        };
        let is_rgb = match coder.unsigned(states) {
            0 => false,
            1 => true,
            _ => return Err(Error::Unsupported("this kind of colors")),
        };
        let bit_depth = match version {
            0 => 8,
            _ => coder.unsigned(states),
        };
        let bit_depth = match bit_depth {
            0 => 8,
            8..=16 => bit_depth as u8,
            1..=7 => return Err(Error::Unsupported("less than 8 bits per sample")),
            _ => return Err(Error::Unsupported("more than 16 bits per sample")),
        };
        let has_chroma = coder.bit(&mut states[0]);
        let shifts = (coder.unsigned(states), coder.unsigned(states));
        let has_alpha = coder.bit(&mut states[0]);
        let chroma = match (is_rgb, has_chroma) {
            (true, _) if shifts != (0, 0) => {
                return Err(Error::Invalid("green, blue and red differ in size"));
            }
            (true, _) => ChromaFormat::Yuv444,
            (false, false) => ChromaFormat::Gray,
            (false, true) => ChromaFormat::from_shifts(shifts.0 as usize, shifts.1 as usize)
                .ok_or(Error::Unsupported("this size of Cb and Cr"))?,
        };
        Ok(Header {
            version,
            revision,
            coding,
            is_rgb,
            bit_depth,
            chroma,
            has_alpha,
            columns: 1,
            rows: 1,
            contexts: Vec::new(),
            has_checksums: false,
        })
    }

    pub fn slices(&self) -> usize {
        self.columns.saturating_mul(self.rows)
    }

    /// The number of planes with an own table. Cb and Cr share one. It is there in gray
    /// video too.
    pub fn table_count(&self) -> usize {
        2 + usize::from(self.has_alpha)
    }

    pub fn plane_count(&self) -> usize {
        let colors = if self.chroma == ChromaFormat::Gray {
            1
        } else {
            3
        };
        colors + usize::from(self.has_alpha)
    }

    fn check_states(&self) -> Result<()> {
        let most = self.contexts.iter().map(|contexts| contexts.count).max();
        let size = most.unwrap_or(0) * self.table_count() * self.slices() * size_of::<States>();
        match size > MOST_STATES {
            true => Err(Error::Unsupported("so many slices with such tables")),
            false => Ok(()),
        }
    }
}

/// The checksum of data that ends with its own checksum is 0. It has the polynomial of
/// zip files, but the most significant bits come first.
pub(super) fn checksum(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut value = (i as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                value = (value << 1) ^ (if value >> 31 != 0 { 0x04c1_1db7 } else { 0 });
                bit += 1;
            }
            table[i] = value;
            i += 1;
        }
        table
    };
    data.iter().fold(0, |sum, &byte| {
        (sum << 8) ^ TABLE[(sum >> 24) as usize ^ usize::from(byte)]
    })
}
