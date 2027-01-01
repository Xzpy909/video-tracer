//! The start of each picture.

use crate::error::{Error, Result};

use super::range::RangeReader;

/// How to find samples between others in luma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// In VP5, from one sample on both sides. If the vector goes between samples in both
    /// directions, they are across from each other.
    Mean,
    /// From two samples in each direction.
    Two,
    /// From four.
    Four,
    /// From four, unless the vector is longer than this or the block is flatter.
    Either { longest: u32, flattest: i32 },
}

/// What stays the same until the next key frame, unless a picture changes it.
#[derive(Debug, Clone)]
pub struct Settings {
    version: u8,
    /// Whether the picture can choose a filter.
    has_filters: bool,
    pub is_interlaced: bool,
    /// The size in macroblocks.
    pub columns: usize,
    pub rows: usize,
    pub filter: Filter,
    /// Which of the filters with four samples it is.
    pub filter_table: usize,
    /// Whether to smooth the edges between blocks in what others are predicted from.
    pub smooths_edges: bool,
}

/// Version 6.2 in the bits of a key frame.
const VERSION_6_2: u8 = 8;

impl Settings {
    /// For VP5, where nothing else can change.
    pub fn vp5(is_interlaced: bool, columns: usize, rows: usize) -> Settings {
        Settings {
            version: VERSION_6_2,
            has_filters: false,
            is_interlaced,
            columns,
            rows,
            filter: Filter::Mean,
            filter_table: 0,
            smooths_edges: true,
        }
    }

    /// Older versions take a slightly shorter way for some blocks.
    pub fn is_old(&self) -> bool {
        self.version < 7
    }
}

/// The start of a picture.
pub struct Header<'a> {
    pub is_key: bool,
    pub quality: usize,
    /// Whether other pictures can be predicted from this one for a long time.
    pub is_golden: bool,
    /// The probabilities and what is after them.
    pub range: RangeReader<'a>,
    /// The coefficients, if they are apart from the rest.
    pub coefficients: Option<&'a [u8]>,
    pub has_huffman_codes: bool,
}

impl<'a> Header<'a> {
    /// Changes `settings`, which can only be missing before a key frame.
    pub fn read(data: &'a [u8], settings: &mut Option<Settings>) -> Result<Header<'a>> {
        let (&first, mut rest) = data.split_first().ok_or(Error::UnexpectedEnd)?;
        let is_key = first & 0x80 == 0;
        let mut new = match (is_key, &settings) {
            (true, _) => {
                let (&second, others) = rest.split_first().ok_or(Error::UnexpectedEnd)?;
                rest = others;
                let version = second >> 3;
                if version > VERSION_6_2 {
                    return Err(Error::Invalid("the version"));
                }
                Settings {
                    version,
                    has_filters: second & 6 > 0,
                    is_interlaced: second & 1 > 0,
                    columns: 0,
                    rows: 0,
                    filter: Filter::Two,
                    filter_table: 16,
                    smooths_edges: false,
                }
            }
            (false, Some(settings)) => settings.clone(),
            (false, None) => return Err(Error::Missing("the key frame")),
        };

        let mut coefficients = None;
        if first & 1 > 0 || !new.has_filters {
            let (start, others) = rest.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
            rest = others;
            // 2 is for no such part.
            let start = usize::from(u16::from_be_bytes(*start));
            if start != 2 {
                let own = data
                    .get(start..)
                    .filter(|own| (1..rest.len()).contains(&own.len()));
                coefficients = Some(own.ok_or(Error::Invalid("the start of the coefficients"))?);
            }
        }
        if is_key {
            // Then follows the size to show it at, which is hardly ever another one.
            let (&[rows, columns, _, _], others) =
                rest.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
            rest = others;
            if rows == 0 || columns == 0 {
                return Err(Error::Invalid("the picture has no size"));
            }
            (new.rows, new.columns) = (rows.into(), columns.into());
        }
        if rest.is_empty() {
            return Err(Error::UnexpectedEnd);
        }

        let mut range = RangeReader::new(rest);
        let mut is_golden = is_key;
        let mut has_new_filter = is_key && new.has_filters;
        if is_key {
            range.number(2); // how to stretch it
        } else {
            is_golden = range.flag();
            if new.has_filters {
                new.smooths_edges = range.flag();
                if new.smooths_edges {
                    range.flag();
                }
                has_new_filter = new.version == VERSION_6_2 && range.flag();
            }
        }
        if has_new_filter {
            new.filter = if range.flag() {
                let shift = if new.version < VERSION_6_2 { 5 } else { 0 };
                Filter::Either {
                    flattest: (range.number(5) << shift) as i32,
                    longest: 2 << range.number(3),
                }
            } else if range.flag() {
                Filter::Four
            } else {
                Filter::Two
            };
            if new.version == VERSION_6_2 {
                new.filter_table = range.number(4) as usize;
            }
        }
        let has_huffman_codes = range.flag();
        if has_huffman_codes && coefficients.is_none() {
            return Err(Error::Invalid("Huffman codes between other data"));
        }
        *settings = Some(new);
        Ok(Header {
            is_key,
            quality: usize::from(first >> 1 & 63),
            is_golden,
            range,
            coefficients,
            has_huffman_codes,
        })
    }
}
