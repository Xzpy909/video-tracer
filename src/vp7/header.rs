//! The start of each picture.

use crate::error::{Error, Result};
use crate::vp6::range::RangeReader;

use super::tables::{
    AC_FACTORS, DC_FACTORS, MEANS_AC_FACTORS, MEANS_DC_FACTORS, TOKEN_UPDATES, TOKENS,
    VECTOR_UPDATES, VECTORS,
};

/// The usual order of the coefficients, with their places row by row.
pub const ZIGZAG: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Something that only some macroblocks have.
#[derive(Debug, Clone, Copy)]
pub struct Feature {
    /// The probability that a macroblock does not have it.
    pub is_there: u8,
    /// Which of four values it has there.
    pub index: [u8; 3],
}

/// Those for the kinds of blocks, the bands of places, and what was before.
pub type Tokens = [[[[u8; 11]; 3]; 8]; 4];

/// What stays until the next key frame, unless a picture changes it.
#[derive(Debug, Clone)]
pub struct Probabilities {
    pub tokens: Tokens,
    /// First for the part down.
    pub vectors: [[u8; 17]; 2],
    pub modes: [u8; 4],
    pub chroma_modes: [u8; 3],
    pub is_inter: u8,
    pub is_golden: u8,
    /// The order of the coefficients, with the numbers of their places row by row.
    pub scan: [u8; 16],
}

impl Probabilities {
    /// Those for a key frame.
    pub fn new() -> Probabilities {
        Probabilities {
            tokens: TOKENS,
            vectors: VECTORS,
            modes: [112, 86, 140, 37],
            chroma_modes: [162, 101, 204],
            is_inter: 0,
            is_golden: 0,
            scan: ZIGZAG,
        }
    }
}

/// What the coefficients are multiplied with: the first one of a block, and the others.
pub type Factors = [i16; 2];

/// How the edges of blocks are smoothed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Filter {
    /// Whether it changes only one sample on each side, and only luma.
    pub is_simple: bool,
    pub level: u8,
    pub sharpness: u8,
}

/// The start of a picture.
pub struct Header<'a> {
    pub is_key: bool,
    pub profile: u8,
    /// Only key frames have it.
    pub size: Option<(usize, usize)>,
    pub features: [Option<Feature>; 4],
    pub luma: Factors,
    /// For the blocks with the means of others.
    pub means: Factors,
    pub chroma: Factors,
    /// Whether other pictures can be predicted from this one for a long time.
    pub is_golden: bool,
    /// What the probabilities are after this picture, if they are not the same as in it.
    pub later: Option<Probabilities>,
    /// How the last picture gets lighter or darker before this one: what is added, and by how
    /// many parts of 256 it grows.
    pub fade: [i32; 2],
    pub filter: Filter,
    /// The modes of all macroblocks come next.
    pub range: RangeReader<'a>,
    pub coefficients: RangeReader<'a>,
}

impl<'a> Header<'a> {
    /// Changes `probabilities`, which can only be missing before a key frame.
    pub fn read(data: &'a [u8], probabilities: &mut Option<Probabilities>) -> Result<Header<'a>> {
        let (&[a, b, c], _) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let start = u32::from_le_bytes([a, b, c, 0]);
        let is_key = start & 1 == 0;
        let profile = (start >> 1 & 7) as u8;
        if profile > 1 {
            return Err(Error::Invalid("the profile"));
        }
        let rest = data
            .get(4 - usize::from(profile)..)
            .ok_or(Error::UnexpectedEnd)?;
        let (first, coefficients) = rest
            .split_at_checked((start >> 4) as usize)
            .ok_or(Error::UnexpectedEnd)?;
        if first.is_empty() {
            return Err(Error::UnexpectedEnd);
        }
        let mut reader = RangeReader::new(first);
        let range = &mut reader;

        let mut new = match (is_key, &probabilities) {
            (true, _) => Probabilities::new(),
            (false, Some(last)) => last.clone(),
            (false, None) => return Err(Error::Missing("the key frame")),
        };
        let size = is_key.then(|| {
            let [width, height] = [0; 2].map(|_| range.number(12) as usize);
            range.number(4); // how to stretch it
            (width, height)
        });
        let sizes = [7, 6, 0, if profile == 0 { 8 } else { 5 }];
        let features = sizes.map(|size| {
            range.flag().then(|| {
                let feature = Feature {
                    is_there: range.number(8) as u8,
                    index: [0; 3].map(|_| match range.flag() {
                        true => range.number(8) as u8,
                        false => 255,
                    }),
                };
                // The values, which are not used here.
                for _ in 0..if size > 0 { 4 } else { 0 } {
                    if range.flag() {
                        range.number(size);
                    }
                }
                feature
            })
        });

        let quant = range.number(7) as usize;
        let mut other = || match range.flag() {
            true => range.number(7) as usize,
            false => quant,
        };
        let [luma_dc, means_dc, means_ac, chroma_dc, chroma_ac] = [0; 5].map(|_| other());
        let is_golden = is_key || range.flag();
        let mut later = None;
        let mut can_fade = true;
        if profile > 0 {
            if !range.flag() {
                later = Some(new.clone());
            }
            can_fade = is_key || range.flag();
        }
        let mut fade = [0; 2];
        if can_fade && range.flag() {
            fade = [0; 2].map(|_| i32::from(range.number(8) as i8));
        }
        let mut is_simple = profile == 0 && range.flag();
        if range.flag() {
            for place in &mut new.scan[1..] {
                *place = ZIGZAG[range.number(4) as usize];
            }
        }
        is_simple |= profile > 0 && range.flag();
        let filter = Filter {
            is_simple,
            level: range.number(6) as u8,
            sharpness: range.number(3) as u8,
        };
        let tokens = new.tokens.as_flattened_mut().as_flattened_mut();
        let updates = TOKEN_UPDATES.as_flattened().as_flattened();
        for (token, updates) in tokens.iter_mut().zip(updates) {
            for (token, &stays) in token.iter_mut().zip(updates) {
                if range.read(stays) {
                    *token = range.number(8) as u8;
                }
            }
        }
        if !is_key {
            new.is_inter = range.number(8) as u8;
            new.is_golden = range.number(8) as u8;
            if range.flag() {
                new.modes = [0; 4].map(|_| range.number(8) as u8);
            }
            if range.flag() {
                new.chroma_modes = [0; 3].map(|_| range.number(8) as u8);
            }
            let vectors = new.vectors.as_flattened_mut().iter_mut();
            for (model, &stays) in vectors.zip(VECTOR_UPDATES.as_flattened()) {
                if range.read(stays) {
                    *model = range.probability();
                }
            }
        }
        *probabilities = Some(new);
        Ok(Header {
            is_key,
            profile,
            size,
            features,
            luma: [DC_FACTORS[luma_dc], AC_FACTORS[quant]],
            means: [MEANS_DC_FACTORS[means_dc], MEANS_AC_FACTORS[means_ac]],
            chroma: [DC_FACTORS[chroma_dc].min(132), AC_FACTORS[chroma_ac]],
            is_golden,
            later,
            fade,
            filter,
            range: reader,
            coefficients: RangeReader::new(coefficients),
        })
    }
}
