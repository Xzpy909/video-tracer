//! RealVideo 3 and 4, also known as RealVideo 8, 9 and 10.
//!
//! They were made out of early drafts of H.264: 4x4 blocks, prediction from the samples around
//! them, and a filter for the edges of blocks. Version 3 has vectors in thirds of a sample, and
//! version 4 in quarters. Coefficients have codes for four of them at once.

mod filter;
mod intra;
mod lengths;
mod motion;
#[cfg(test)]
mod random;
mod tables;

use std::sync::{Arc, LazyLock};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::h263::real::{Config, slices};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::svq3::{number, signed_number, transform};
use crate::vlc::Vlc;

use intra::{Around, Place};
use motion::Prediction;
use tables::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Version {
    Three,
    Four,
}

/// The codes for the blocks of some macroblocks.
struct Codes {
    /// How the 8x8 blocks of luma and the blocks of Cb and Cr are coded, and then which 4x4
    /// blocks of an 8x8 block are, by how many such 8x8 blocks there are.
    patterns: Vec<Vlc>,
    parts: Vec<[Vlc; 4]>,
    /// The coefficients in the first 2x2 corner of a block and which other corners there are.
    first: Vec<Vlc>,
    /// The corners next to it, and the one across from it.
    second: Vec<Vlc>,
    third: Vec<Vlc>,
    /// Large coefficients.
    levels: Vlc,
}

/// The codes with these lengths. Those of the same length count up.
pub(crate) fn codes(lengths: &[u8], value: impl Fn(usize) -> u16) -> Vlc {
    let lengths = lengths.iter().map(|&letter| match letter {
        b'0'..=b'9' => letter - b'0',
        _ => letter - b'a' + 10,
    });
    let mut codes: Vec<_> = lengths
        .zip(0..)
        .map(|(length, i)| (length, value(i)))
        .collect();
    codes.sort_by_key(|code| code.0);
    codes.retain(|code| code.0 > 0);
    in_order(codes)
}

/// The codes for values with these lengths, in the order of the codes.
pub(crate) fn in_order(values: impl IntoIterator<Item = (u8, u16)>) -> Vlc {
    let mut next = 0u64;
    Vlc::new(values.into_iter().map(|(length, value)| {
        let code = (next >> (32 - length)) as u32;
        next += 1 << (32 - length);
        (code, length, value)
    }))
}

struct AllCodes {
    intra: Vec<Codes>,
    inter: Vec<Codes>,
    /// The modes of 4x4 blocks in version 4: four in the first row of a slice, two at once, and
    /// one.
    top_modes: Vlc,
    pairs: Vec<Vlc>,
    single_modes: Vec<Vlc>,
    kinds_p: Vec<Vlc>,
    kinds_b: Vec<Vlc>,
}

static CODES: LazyLock<AllCodes> = LazyLock::new(|| {
    let tables = |lengths: &'static str, size: usize| {
        let tables = lengths.as_bytes().chunks(size);
        tables.map(|lengths| codes(lengths, |i| i as u16))
    };
    // The bits for 4x4 blocks are not in this order.
    let parts = |lengths: &'static str| {
        let tables = lengths.as_bytes().chunks(16);
        tables.map(|lengths| {
            codes(lengths, |i| {
                let bits = [0x20, 0x10, 2, 1].into_iter().enumerate();
                bits.map(|(bit, value)| (i as u16 >> bit & 1) * value).sum()
            })
        })
    };
    let listed =
        |codes: &[(u8, u8)]| in_order(codes.iter().map(|&(value, length)| (length, value.into())));
    let mut patterns = tables(lengths::CBP_PATTERNS_INTRA, 1296);
    let mut blocks = parts(lengths::CBPS_INTRA);
    let mut first = tables(lengths::FIRST_INTRA, 864);
    let mut second = tables(lengths::SECOND_INTRA, 108);
    let mut third = tables(lengths::THIRD_INTRA, 108);
    let intra = tables(lengths::LEVELS_INTRA, 32).map(|levels| {
        // For both kinds of macroblocks in turn.
        let (mut a, mut b): (Vec<_>, Vec<_>) = (Vec::new(), Vec::new());
        for _ in 0..4 {
            a.extend(blocks.next());
            b.extend(blocks.next());
        }
        Codes {
            patterns: patterns.by_ref().take(2).collect(),
            parts: [a, b]
                .into_iter()
                .filter_map(|parts| parts.try_into().ok())
                .collect(),
            first: first.by_ref().take(4).collect(),
            second: second.by_ref().take(2).collect(),
            third: third.by_ref().take(2).collect(),
            levels,
        }
    });
    let intra = intra.collect();
    let mut patterns = tables(lengths::CBP_PATTERNS_INTER, 1296);
    let mut blocks = parts(lengths::CBPS_INTER);
    let mut first = tables(lengths::FIRST_INTER, 864);
    let mut second = tables(lengths::SECOND_INTER, 108);
    let mut third = tables(lengths::THIRD_INTER, 108);
    let inter = tables(lengths::LEVELS_INTER, 32).map(|levels| Codes {
        patterns: patterns.by_ref().take(1).collect(),
        parts: blocks
            .by_ref()
            .take(4)
            .collect::<Vec<_>>()
            .try_into()
            .into_iter()
            .collect(),
        first: first.by_ref().take(2).collect(),
        second: second.by_ref().take(2).collect(),
        third: third.by_ref().take(2).collect(),
        levels,
    });
    AllCodes {
        intra,
        inter: inter.collect(),
        top_modes: listed(&TOP_MODES),
        pairs: PAIRS
            .iter()
            .zip(&PAIR_LENGTHS)
            .map(|(values, lengths)| {
                let values = values.iter().map(|&value| value.into());
                in_order(lengths.iter().copied().zip(values))
            })
            .collect(),
        single_modes: SINGLE_MODES.iter().map(|codes| listed(codes)).collect(),
        kinds_p: KINDS_P.iter().map(|codes| listed(codes)).collect(),
        kinds_b: KINDS_B.iter().map(|codes| listed(codes)).collect(),
    }
});

/// What the value is that changes the quantiser.
const NEW_QUANT: u16 = 255;

/// The kinds of macroblocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Kind {
    /// 4x4 blocks that have modes of their own.
    Small,
    /// One mode, and the means of 4x4 blocks have a transform too.
    Large,
    Whole,
    Quarters,
    Forward,
    Backward,
    #[default]
    Skipped,
    /// The vectors come from the next picture.
    Direct,
    Rows,
    Columns,
    Both,
    /// Whole, and coefficients are like in `Large`.
    WholeWithMeans,
}

const KINDS: [Kind; 12] = [
    Kind::Small,
    Kind::Large,
    Kind::Whole,
    Kind::Quarters,
    Kind::Forward,
    Kind::Backward,
    Kind::Skipped,
    Kind::Direct,
    Kind::Rows,
    Kind::Columns,
    Kind::Both,
    Kind::WholeWithMeans,
];

impl Kind {
    fn is_intra(self) -> bool {
        matches!(self, Kind::Small | Kind::Large)
    }

    fn has_means(self) -> bool {
        matches!(self, Kind::Large | Kind::WholeWithMeans)
    }

    /// Whether it has a vector in this direction that others in B pictures can be predicted
    /// from.
    fn has_vector(self, direction: usize) -> bool {
        match self {
            Kind::Both => true,
            Kind::Backward => direction == 1,
            Kind::Forward => direction == 0,
            _ => false,
        }
    }
}

/// What the filter has to know of a macroblock.
#[derive(Debug, Clone, Copy, Default)]
struct Info {
    kind: Kind,
    quant: u8,
    /// A bit for each 4x4 block with coefficients, and for those at edges between vectors too.
    edges: u16,
    /// Only for coefficients.
    luma: u16,
    chroma: u8,
}

type Vector = [i16; 2];

/// A picture that others are predicted from.
struct Reference {
    picture: Arc<Picture<u8>>,
    infos: Vec<Info>,
    /// One for each 8x8 block.
    vectors: Vec<Vector>,
    /// When it is shown.
    time: u32,
    is_damaged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PictureKind {
    I,
    P,
    B,
}

struct Slice<'a> {
    kind: PictureKind,
    quant: usize,
    /// Which codes to take for the quantiser.
    code_set: u32,
    /// The last 13 bits of the time.
    time: u32,
    size: (usize, usize),
    /// The number of the first macroblock.
    first: usize,
    bits: BitReader<'a>,
}

/// How many macroblocks a slice has to have with this size, at most.
fn macroblocks((width, height): (usize, usize)) -> usize {
    width.div_ceil(16) * height.div_ceil(16)
}

impl<'a> Slice<'a> {
    /// Reads the start of a slice. `size` is the one in the container for version 3, and the one
    /// of the last picture for version 4.
    fn read(
        data: &'a [u8],
        version: Version,
        config: &Config,
        size: Option<(usize, usize)>,
    ) -> Result<Slice<'a>> {
        let mut bits = BitReader::new(data);
        let is_third = version == Version::Three;
        let mut is_wrong = bits.take(if is_third { 3 } else { 1 }) != 0;
        let kind = match bits.take(2) {
            0 | 1 => PictureKind::I,
            2 => PictureKind::P,
            _ => PictureKind::B,
        };
        is_wrong |= is_third && bits.flag();
        let quant = bits.take(5) as usize;
        is_wrong |= !is_third && bits.take(2) != 0;
        if is_wrong {
            return Err(Error::Invalid("bits that are always 0"));
        }
        let code_set = if is_third { 0 } else { bits.take(2) };
        bits.skip(1);
        let time = bits.take(13);
        let size = match version {
            Version::Three => match bits.take(config.size_bits.max(1)) as usize {
                0 => size,
                number => Some(config.size(number)?),
            },
            Version::Four if kind == PictureKind::I || !bits.flag() => Some((
                read_length(&mut bits, &[160, 172, 240, 320, 352, 640, 704, 0], &[])?,
                read_length(
                    &mut bits,
                    &[120, 132, 144, 240, 288, 480],
                    &[[180, 360], [576, 0]],
                )?,
            )),
            Version::Four => size,
        };
        let size = size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let count = macroblocks(size);
        let first = bits.take(match count - 1 {
            0..=47 => 6,
            48..=98 => 7,
            99..=395 => 9,
            396..=1583 => 11,
            1584..=6335 => 13,
            _ => 14,
        });
        if is_third {
            bits.skip(1);
        }
        bits.check()?;
        let first = first as usize;
        if first >= count {
            return Err(Error::Invalid("the place of a slice"));
        }
        Ok(Slice {
            kind,
            quant,
            code_set,
            time,
            size,
            first,
            bits,
        })
    }

    /// Whether nothing comes after the last macroblock.
    fn is_over(&self) -> bool {
        let left = self.bits.left() as u32;
        left < 8 && (left == 0 || self.bits.peek(left) == 0)
    }

    fn codes(&self, is_intra: bool) -> &'static Codes {
        let quant = match self.code_set {
            2 if self.quant < 19 => self.quant + 10,
            1.. if self.quant < 26 => self.quant + 5,
            _ => self.quant,
        };
        let number = usize::from(CODES_FOR_QUANT[usize::from(!is_intra)][quant]);
        let codes = if is_intra { &CODES.intra } else { &CODES.inter };
        &codes[number]
    }
}

/// Reads the width or height. Some of the usual ones have a bit more, and 0 is for others.
fn read_length(bits: &mut BitReader, usual: &[usize], longer: &[[usize; 2]]) -> Result<usize> {
    let code = bits.take(3) as usize;
    let mut length = match usual.get(code) {
        Some(&length) => length,
        None => longer[code - usual.len()][bits.take(1) as usize],
    };
    if length == 0 {
        loop {
            let part = bits.take(8) as usize;
            length += 4 * part;
            bits.check()?;
            if part < 255 {
                break;
            }
        }
    }
    Ok(length)
}

/// Everything about the picture that is being decoded.
struct Reading<'a> {
    version: Version,
    kind: PictureKind,
    /// The size in macroblocks.
    width: usize,
    height: usize,
    picture: Picture<u8>,
    /// The pictures before and after.
    sources: [Option<&'a Reference>; 2],
    /// How far this one is from both, in units of 1/16384 of the way between them.
    distances: [u32; 2],
    infos: Vec<Info>,
    is_done: Vec<bool>,
    /// For each direction, with one for each 8x8 block.
    vectors: [Vec<Vector>; 2],
    /// The modes of the 4x4 blocks above, and those to the left. -1 is for none.
    modes_above: Vec<i8>,
    modes_left: [i8; 4],
    /// The first macroblock in this slice.
    first: usize,
    /// How many macroblocks are skipped, and one more.
    skipped: u32,
    /// Whether a block that has its mean from elsewhere had a first coefficient, which no
    /// encoder should write.
    #[cfg(test)]
    has_lone_mean: bool,
}

fn middle(a: i16, b: i16, c: i16) -> i16 {
    a.max(b).min(a.min(b).max(c))
}

/// The blocks with coefficients: 16 bits for luma, and then four each for Cb and Cr.
fn read_pattern(bits: &mut BitReader, codes: &Codes, table: usize) -> Result<u32> {
    let code = codes.patterns[table].read(bits)?;
    let (blocks, mut chroma) = (code & 15, code >> 4);
    let mut pattern = 0;
    for (part, shift) in [0, 2, 8, 10].into_iter().enumerate() {
        if blocks >> (3 - part) & 1 == 1 {
            let table = &codes.parts[table][blocks.count_ones() as usize - 1];
            pattern |= u32::from(table.read(bits)?) << shift;
        }
    }
    let mut kinds = [0; 4];
    for kind in kinds.iter_mut().rev() {
        (*kind, chroma) = (chroma % 3, chroma / 3);
    }
    for (block, kind) in kinds.into_iter().enumerate() {
        let which = match kind {
            0 => 0,
            1 if bits.flag() => 0x010000,
            1 => 0x100000,
            _ => 0x110000,
        };
        pattern |= which << block;
    }
    Ok(pattern)
}

/// The quantisers for the first coefficient, the two next to it and the others.
type Quants = [i32; 3];

fn quants(first: usize, others: usize) -> Quants {
    [first, others, others].map(|quant| QUANTS[quant].into())
}

/// Reads the coefficients of a 4x4 block. Returns whether there are any but the first one.
fn read_block(
    bits: &mut BitReader,
    codes: &Codes,
    (first, other): (usize, usize),
    quants: Quants,
    block: &mut [i16; 16],
) -> Result<bool> {
    let mut read = |bits: &mut BitReader, place: usize, size: u16, most: u16, quant: i32| {
        if size == 0 {
            return Ok(());
        }
        let mut value = i32::from(size);
        if size == most {
            let more = u32::from(codes.levels.read(bits)?);
            value += match more.checked_sub(23) {
                None | Some(0) => more as i32,
                Some(count) => 22 + (1 << count | bits.take(count)) as i32,
            };
        }
        if bits.flag() {
            value = -value;
        }
        block[place] = ((value * quant + 8) >> 4) as i16;
        Ok(())
    };
    // Each code has four numbers from 0 to 2, and only the first one goes up to 3.
    let digits = |code: u16| [code / 27, code / 9 % 3, code / 3 % 3, code % 3];
    let code = codes.first[first].read(bits)?;
    let (corners, sizes) = (code & 7, digits(code >> 3));
    let places = [(0, 3, 0), (1, 2, 1), (4, 2, 1), (5, 2, 2)];
    for (size, (place, most, quant)) in sizes.into_iter().zip(places) {
        read(bits, place, size, most, quants[quant])?;
    }
    let places = [[2, 3, 6, 7], [8, 12, 9, 13], [10, 11, 14, 15]];
    for (corner, places) in places.into_iter().enumerate() {
        if corners >> (2 - corner) & 1 == 0 {
            continue;
        }
        let codes = if corner < 2 {
            &codes.second
        } else {
            &codes.third
        };
        let sizes = digits(codes[other].read(bits)?);
        for ((size, place), most) in sizes.into_iter().zip(places).zip([3, 2, 2, 2]) {
            read(bits, place, size, most, quants[2])?;
        }
    }
    Ok(corners > 0 || sizes[1..] != [0; 3])
}

/// Both directions of the transform.
fn transform_both(block: &[i16; 16]) -> [[i32; 4]; 4] {
    let columns: [[i32; 4]; 4] =
        std::array::from_fn(|x| transform(std::array::from_fn(|y| block[4 * y + x].into())));
    std::array::from_fn(|y| transform(std::array::from_fn(|x| columns[x][y])))
}

/// The means of the 4x4 blocks in a macroblock have a transform too.
fn transform_means(block: &[i16; 16]) -> [i16; 16] {
    let sums = transform_both(block);
    std::array::from_fn(|i| ((3 * sums[i / 4][i % 4]) >> 11) as i16)
}

/// Adds the coefficients to 4x4 samples.
fn add_block(samples: &mut [u8], stride: usize, block: &[i16; 16]) {
    let changes = transform_both(block);
    for (row, changes) in samples.chunks_mut(stride).zip(changes) {
        for (sample, change) in row.iter_mut().zip(changes) {
            let change = (change + 512) >> 10;
            *sample = (i32::from(*sample) + change).clamp(0, 255) as u8;
        }
    }
}

impl Reading<'_> {
    /// Whether those to the left, above, above to the left and above to the right are in this
    /// slice.
    fn neighbors(&self, x: usize, y: usize) -> [bool; 4] {
        let index = y * self.width + x;
        let is_known = |back: usize| index >= self.first + back;
        [
            x > 0 && is_known(1),
            is_known(self.width),
            x > 0 && is_known(self.width + 1),
            x + 1 < self.width && is_known(self.width - 1),
        ]
    }

    /// Decodes a slice up to its end, or up to where the next one starts.
    fn read_slice(&mut self, slice: &mut Slice, end: usize) -> Result<()> {
        self.first = slice.first;
        self.skipped = 0;
        self.modes_above.fill(-1);
        self.modes_left = [-1; 4];
        for index in slice.first..end {
            if self.skipped <= 1 && slice.is_over() {
                break;
            }
            let (x, y) = (index % self.width, index / self.width);
            if x == 0 {
                self.modes_left = [-1; 4];
            }
            self.read_macroblock(slice, x, y)?;
            self.is_done[index] = true;
        }
        Ok(())
    }

    fn read_macroblock(&mut self, slice: &mut Slice, x: usize, y: usize) -> Result<()> {
        let index = y * self.width + x;
        let bits = &mut slice.bits;
        let is_i = self.kind == PictureKind::I;
        let kind = match is_i {
            true if bits.flag() => Kind::Large,
            true if self.version == Version::Four && !bits.flag() => {
                return Err(Error::Unsupported("a quantiser for each macroblock"));
            }
            true => Kind::Small,
            false => {
                let kind = self.read_kind(bits, x, y)?;
                // The next macroblocks can be predicted from its vectors.
                self.infos[index].kind = kind;
                self.predict_inter(bits, kind, x, y)?;
                kind
            }
        };
        let mut modes = [[0; 4]; 4];
        match kind {
            Kind::Small if self.version == Version::Three => modes = self.read_modes_3(bits, x)?,
            Kind::Small => modes = self.read_modes_4(bits, x, y)?,
            Kind::Large => modes = [[bits.take(2) as i8; 4]; 4],
            _ => {}
        }
        self.modes_above[4 * x..][..4].copy_from_slice(&modes[3]);
        self.modes_left = modes.map(|row| row[3]);
        let has_means = kind.has_means();
        let codes = slice.codes(kind.is_intra() || has_means);
        let bits = &mut slice.bits;
        let pattern = match kind {
            Kind::Skipped => 0,
            _ => read_pattern(bits, codes, has_means.into())?,
        };
        let luma = pattern as u16;
        let info = Info {
            kind,
            quant: slice.quant as u8,
            edges: match is_i {
                true => 0xffff,
                false => luma | self.vector_edges(x, y),
            },
            luma,
            chroma: (pattern >> 16) as u8,
        };
        self.infos[index] = info;
        if kind == Kind::Skipped {
            return Ok(());
        }
        let [left, above, _, _] = self.neighbors(x, y);
        let mut means = None;
        if has_means {
            let table = &match self.version {
                Version::Three => [QUANTS_MEANS_3; 2],
                Version::Four => QUANTS_MEANS_4,
            }[usize::from(!kind.is_intra())];
            let first = QUANTS[usize::from(table[slice.quant])].into();
            let quants = [first, first, QUANTS[slice.quant].into()];
            let mut block = [0; 16];
            read_block(bits, codes, (3, 0), quants, &mut block)?;
            means = Some(transform_means(&block));
        }
        let stride = self.picture.planes[0].width;
        let first = 16 * (y * stride + x);
        if kind == Kind::Large {
            let mut place = Place {
                samples: &mut self.picture.planes[0].samples,
                stride,
                first,
            };
            intra::predict_16(&mut place, modes[0][0], above, left);
        }
        let table = match kind {
            Kind::Small => 1,
            _ if has_means => 2,
            _ => 0,
        };
        let near = self.neighbors(x, y);
        let quants_luma = quants(slice.quant, slice.quant);
        for block in 0..16 {
            let (block_x, block_y) = (block % 4, block / 4);
            let samples = &mut self.picture.planes[0].samples;
            let first = first + 4 * (block_y * stride + block_x);
            if kind == Kind::Small {
                let around = around((block_x, block_y), 4, near);
                let mut place = Place {
                    samples: &mut *samples,
                    stride,
                    first,
                };
                intra::predict_4(&mut place, modes[block_y][block_x], around);
            }
            let mut coefficients = [0; 16];
            let mut has_others = false;
            let is_coded = luma >> block & 1 == 1;
            if is_coded {
                let tables = (table, 0);
                has_others = read_block(bits, codes, tables, quants_luma, &mut coefficients)?;
            }
            if let Some(means) = &means {
                #[cfg(test)]
                {
                    self.has_lone_mean |= !has_others && coefficients[0] != 0;
                }
                coefficients[0] = means[block];
            }
            if has_others || coefficients[0] != 0 {
                add_block(&mut samples[first..], stride, &coefficients);
            }
        }
        // Only luma takes the codes of intra macroblocks for `WholeWithMeans`.
        let codes = slice.codes(kind.is_intra());
        let bits = &mut slice.bits;
        let [first_quant, other_quant] = QUANTS_CHROMA.map(|table| table[slice.quant].into());
        let quants = quants(first_quant, other_quant);
        let stride = self.picture.planes[1].width;
        for plane in 0..2 {
            let samples = &mut self.picture.planes[1 + plane].samples;
            let first = 8 * (y * stride + x);
            if kind == Kind::Large {
                let mut place = Place {
                    samples: &mut *samples,
                    stride,
                    first,
                };
                intra::predict_8(&mut place, modes[0][0], above, left);
            }
            for block in 0..4 {
                let (block_x, block_y) = (block % 2, block / 2);
                let first = first + 4 * (block_y * stride + block_x);
                if kind == Kind::Small {
                    let around = around((block_x, block_y), 2, near);
                    let mut place = Place {
                        samples: &mut *samples,
                        stride,
                        first,
                    };
                    intra::predict_4(&mut place, modes[2 * block_y][2 * block_x], around);
                }
                if info.chroma >> (4 * plane + block) & 1 == 1 {
                    let mut coefficients = [0; 16];
                    let tables = (usize::from(!kind.is_intra()), 1);
                    read_block(bits, codes, tables, quants, &mut coefficients)?;
                    add_block(&mut samples[first..], stride, &coefficients);
                }
            }
        }
        bits.check()
    }

    /// Reads the kind of a macroblock in a P or B picture.
    fn read_kind(&mut self, bits: &mut BitReader, x: usize, y: usize) -> Result<Kind> {
        let is_b = self.kind == PictureKind::B;
        if self.version == Version::Three {
            return match (number(bits)?, is_b) {
                (0, _) => Ok(Kind::Skipped),
                (1, false) => Ok(Kind::Whole),
                (2, false) => Ok(Kind::Quarters),
                (1, true) => Ok(Kind::Direct),
                (2, true) => Ok(Kind::Forward),
                (3, true) => Ok(Kind::Backward),
                (4, _) => Ok(Kind::Small),
                (5, _) => Ok(Kind::Large),
                (6..12, _) => Err(Error::Unsupported("a quantiser for each macroblock")),
                _ => Err(Error::Invalid("the kind of a macroblock")),
            };
        }
        if self.skipped == 0 {
            self.skipped = number(bits)? + 1;
            // One more than all of them if nothing comes after the skipped ones.
            if self.skipped as usize > self.width * self.height + 1 {
                return Err(Error::Invalid("the number of skipped macroblocks"));
            }
        }
        self.skipped -= 1;
        if self.skipped > 0 {
            return Ok(Kind::Skipped);
        }
        let index = y * self.width + x;
        let kind_of = |back: usize| match self.infos[index - back].kind {
            Kind::Skipped if is_b => Kind::Direct,
            Kind::Skipped => Kind::Whole,
            kind => kind,
        } as usize;
        // The kind that most of those around have, or the first of them.
        let [left, above, corner, right] = self.neighbors(x, y);
        let mut usual = 0;
        if above {
            let mut counts = [0; KINDS.len()];
            counts[kind_of(self.width)] += 1;
            if left {
                counts[kind_of(1)] += 1;
            }
            if corner {
                counts[kind_of(self.width + 1)] += 1;
            }
            if right {
                counts[kind_of(self.width - 1)] += 1;
            }
            let mut most = 0;
            for (kind, count) in counts.into_iter().enumerate() {
                if count > most {
                    (usual, most) = (kind, count);
                }
                if most > 1 {
                    break;
                }
            }
        } else if left {
            usual = kind_of(1);
        }
        let codes = match is_b {
            true => &CODES.kinds_b[usize::from(TABLES_B[usual])],
            false => &CODES.kinds_p[usize::from(TABLES_P[usual])],
        };
        match codes.read(bits)? {
            NEW_QUANT => Err(Error::Unsupported("a quantiser for each macroblock")),
            kind => Ok(KINDS[usize::from(kind)]),
        }
    }

    fn read_modes_3(&self, bits: &mut BitReader, x: usize) -> Result<[[i8; 4]; 4]> {
        let mut modes = [[0; 4]; 4];
        for y in 0..4 {
            for pair in 0..2 {
                let places = MODE_PAIRS_3
                    .get(number(bits)? as usize)
                    .ok_or(Error::Invalid("the mode of a block"))?;
                for (column, &place) in (2 * pair..).zip(places) {
                    let above = match y {
                        0 => self.modes_above[4 * x + column],
                        _ => modes[y - 1][column],
                    };
                    let left = match column {
                        0 => self.modes_left[y],
                        _ => modes[y][column - 1],
                    };
                    let choices = MODES_3[((above + 1) * 10 + left + 1) as usize];
                    let mode = choices[usize::from(place)];
                    if mode == 9 {
                        return Err(Error::Invalid("the mode of a block"));
                    }
                    modes[y][column] = mode as i8;
                }
            }
        }
        Ok(modes)
    }

    fn read_modes_4(&self, bits: &mut BitReader, x: usize, y: usize) -> Result<[[i8; 4]; 4]> {
        let mut modes = [[0; 4]; 4];
        let has_above = self.neighbors(x, y)[1];
        for y in 0..4 {
            if y == 0 && !has_above {
                let bits = CODES.top_modes.read(bits)? as i8;
                modes[0] = [3, 2, 1, 0].map(|place| (bits >> place & 1) * 2);
                continue;
            }
            let above: [i8; 4] = match y {
                0 => self.modes_above[4 * x..][..4].try_into().unwrap(),
                _ => modes[y - 1],
            };
            let mut column = 0;
            while column < 4 {
                let left = match column {
                    0 => self.modes_left[y],
                    _ => modes[y][column - 1],
                };
                let here = above[column];
                let pattern = above.get(column + 1).and_then(|&right| {
                    let pattern = [left, here, right].map(|mode| u16::try_from(mode).ok());
                    let [left, here, right] = pattern;
                    let pattern = left? << 8 | here? << 4 | right?;
                    PAIR_PATTERNS.iter().position(|&other| other == pattern)
                });
                if let Some(pattern) = pattern {
                    let pair = CODES.pairs[pattern].read(bits)?;
                    modes[y][column] = (pair >> 4) as i8;
                    modes[y][column + 1] = (pair & 15) as i8;
                    column += 2;
                    continue;
                }
                modes[y][column] = match (here, left) {
                    (0.., 0..) => {
                        let table = &CODES.single_modes[(9 * left + here) as usize];
                        table.read(bits)? as i8
                    }
                    (..2, -1) => i8::from(!bits.flag()),
                    (_, 0 | 2) => 2 * i8::from(!bits.flag()),
                    _ => 0,
                };
                column += 1;
            }
        }
        Ok(modes)
    }

    /// Reads the vectors of a macroblock, and predicts it.
    fn predict_inter(
        &mut self,
        bits: &mut BitReader,
        kind: Kind,
        x: usize,
        y: usize,
    ) -> Result<()> {
        let count = match kind {
            Kind::Whole | Kind::Forward | Kind::Backward | Kind::WholeWithMeans => 1,
            Kind::Rows | Kind::Columns | Kind::Both => 2,
            Kind::Quarters => 4,
            _ => 0,
        };
        let mut changes = [[0; 2]; 4];
        for change in changes.iter_mut().take(count).flatten() {
            *change = signed_number(bits)? as i16;
        }
        let whole = (16, 16);
        // Each part with its place, its size and the direction.
        let mut parts = [((0, 0), whole, 0); 4];
        let mut count = 1;
        match kind {
            Kind::Small | Kind::Large => {
                self.set_vectors((x, y), (0, 0), whole, 0, [0; 2]);
                return Ok(());
            }
            Kind::Skipped if self.kind == PictureKind::P => {
                self.set_vectors((x, y), (0, 0), whole, 0, [0; 2]);
            }
            Kind::Skipped | Kind::Direct => {
                self.predict_direct(x, y);
                self.set_vectors((x, y), (0, 0), whole, 0, [0; 2]);
                return Ok(());
            }
            Kind::Forward | Kind::Backward => {
                let direction = usize::from(kind == Kind::Backward);
                parts[0].2 = direction;
                match self.version {
                    Version::Three => {
                        let near = self.near_vector((x, y), (0, 0), whole, false);
                        let vector = add(near, changes[0]);
                        self.set_vectors((x, y), (0, 0), whole, 0, vector);
                        self.set_vectors((x, y), (0, 0), whole, 1, vector);
                    }
                    Version::Four => {
                        let vector = add(self.near_vector_b(x, y, direction), changes[0]);
                        self.set_vectors((x, y), (0, 0), whole, direction, vector);
                        self.set_vectors((x, y), (0, 0), whole, 1 - direction, [0; 2]);
                    }
                }
            }
            Kind::Both => {
                let predictions = [0, 1].map(|direction| {
                    let near = self.near_vector_b(x, y, direction);
                    let vector = add(near, changes[direction]);
                    self.set_vectors((x, y), (0, 0), whole, direction, vector);
                    self.predict_part((x, y), ((0, 0), whole, direction))
                });
                let [mut prediction, other] = predictions;
                motion::mix(&mut prediction, &other, None);
                motion::store(&mut self.picture, (x, y), &prediction);
                return Ok(());
            }
            _ => {
                let size = match kind {
                    Kind::Rows => (16, 8),
                    Kind::Columns => (8, 16),
                    Kind::Quarters => (8, 8),
                    _ => whole,
                };
                count = 256 / (size.0 * size.1);
                for (number, part) in parts.iter_mut().enumerate().take(count) {
                    let place = match kind {
                        Kind::Rows => (0, 8 * number),
                        _ => (8 * (number % 2), 8 * (number / 2)),
                    };
                    *part = (place, size, 0);
                    let near = self.near_vector((x, y), place, size, true);
                    let vector = add(near, changes[number]);
                    self.set_vectors((x, y), place, size, 0, vector);
                }
            }
        }
        let mut prediction = [[0; 256]; 3];
        for &part in &parts[..count] {
            self.predict_into(&mut prediction, (x, y), part);
        }
        motion::store(&mut self.picture, (x, y), &prediction);
        Ok(())
    }

    fn predict_part(&self, place: (usize, usize), part: Part) -> Prediction {
        let mut prediction = [[0; 256]; 3];
        self.predict_into(&mut prediction, place, part);
        prediction
    }

    /// Predicts a part of a macroblock with the vector that is set for it.
    fn predict_into(&self, target: &mut Prediction, (x, y): (usize, usize), part: Part) {
        let (place, size, direction) = part;
        let at = self.vector_at((x, y), place);
        let Some(source) = self.sources[direction] else {
            return;
        };
        motion::predict(
            target,
            &source.picture,
            (16 * x, 16 * y),
            place,
            size,
            self.vectors[direction][at],
            self.version == Version::Three,
        );
    }

    /// Predicts a macroblock with the vectors of the next picture.
    fn predict_direct(&mut self, x: usize, y: usize) {
        let whole = ((0, 0), (16, 16));
        let mut is_whole = true;
        if let Some(next) = self.sources[1] {
            let kind = next.infos[y * self.width + x].kind;
            is_whole = !matches!(kind, Kind::Quarters | Kind::Rows | Kind::Columns);
            let is_still = kind.is_intra() || kind == Kind::Skipped;
            let [before, after] = self.distances.map(|distance| distance as i32);
            for place in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                let other = match is_still {
                    true => [0; 2],
                    false => next.vectors[self.vector_at((x, y), place)],
                };
                for (direction, factor) in [before, -after].into_iter().enumerate() {
                    let vector = other.map(|value| {
                        let product = i32::from(value).wrapping_mul(factor);
                        (product.wrapping_add(0x2000) >> 14) as i16
                    });
                    self.set_vectors((x, y), place, (8, 8), direction, vector);
                }
            }
        }
        let [mut prediction, other] = [0, 1].map(|direction| {
            if is_whole {
                return self.predict_part((x, y), (whole.0, whole.1, direction));
            }
            let mut prediction = [[0; 256]; 3];
            for place in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                self.predict_into(&mut prediction, (x, y), (place, (8, 8), direction));
            }
            prediction
        });
        // The picture that is nearer counts more.
        let [before, after] = self.distances;
        let has_weights = self.version == Version::Four && before != 8192;
        let weights = has_weights.then_some([after, before]);
        motion::mix(&mut prediction, &other, weights);
        motion::store(&mut self.picture, (x, y), &prediction);
    }

    /// The number of the vector for a place in a macroblock.
    fn vector_at(&self, (x, y): (usize, usize), place: (usize, usize)) -> usize {
        (2 * y + place.1 / 8) * 2 * self.width + 2 * x + place.0 / 8
    }

    fn set_vectors(
        &mut self,
        macroblock: (usize, usize),
        place: (usize, usize),
        (width, height): (usize, usize),
        direction: usize,
        vector: Vector,
    ) {
        let at = self.vector_at(macroblock, place);
        let rows = self.vectors[direction][at..].chunks_mut(2 * self.width);
        rows.take(height / 8)
            .for_each(|row| row[..width / 8].fill(vector));
    }

    /// Predicts a vector from those to the left, above and above to the right.
    fn near_vector(
        &self,
        (mb_x, mb_y): (usize, usize),
        place: (usize, usize),
        size: (usize, usize),
        is_p: bool,
    ) -> Vector {
        let [left, above, _, right] = self.neighbors(mb_x, mb_y);
        let has_left = place.0 > 0 || left;
        let has_above = place.1 > 0 || above;
        let has_right = match (place.0 + size.0, place.1) {
            (16, 0) => right,
            (16, _) => false,
            (_, 0) => above,
            _ => true,
        };
        let at = self.vector_at((mb_x, mb_y), place);
        let stride = 2 * self.width;
        let vectors = &self.vectors[0];
        let a = if has_left { vectors[at - 1] } else { [0; 2] };
        let b = if has_above { vectors[at - stride] } else { a };
        let c = if place == (8, 8) {
            // The one to the right is not decoded yet.
            vectors[at - stride - 1]
        } else if has_right {
            vectors[at - stride + size.0 / 8]
        } else if has_above && (has_left || is_p && self.version == Version::Three) {
            if has_left {
                vectors[at - stride - 1]
            } else {
                [0; 2]
            }
        } else {
            a
        };
        [0, 1].map(|i| middle(a[i], b[i], c[i]))
    }

    /// Predicts a vector in a B picture of version 4.
    fn near_vector_b(&self, x: usize, y: usize, direction: usize) -> Vector {
        let index = y * self.width + x;
        let [left, above, corner, right] = self.neighbors(x, y);
        let at = self.vector_at((x, y), (0, 0));
        let stride = 2 * self.width;
        let has = |is_there: bool, back: usize| {
            is_there && self.infos[index - back].kind.has_vector(direction)
        };
        let vectors = &self.vectors[direction];
        let mut near = Vec::with_capacity(3);
        if has(left, 1) {
            near.push(vectors[at - 1]);
        }
        if has(above, self.width) {
            near.push(vectors[at - stride]);
        }
        if above && has(right, self.width - 1) {
            near.push(vectors[at - stride + 2]);
        } else if x + 1 == self.width && has(corner, self.width + 1) {
            near.push(vectors[at - stride - 1]);
        }
        match near[..] {
            [a, b, c] => [0, 1].map(|i| middle(a[i], b[i], c[i])),
            [a, b] => [0, 1].map(|i| ((i32::from(a[i]) + i32::from(b[i])) / 2) as i16),
            [a] => a,
            _ => [0; 2],
        }
    }

    /// The 4x4 blocks at edges between vectors that differ much.
    fn vector_edges(&mut self, x: usize, y: usize) -> u16 {
        let index = y * self.width + x;
        let vectors = &self.vectors[0];
        let stride = 2 * self.width;
        let differs = |a: usize, b: usize| {
            let values = vectors[a].into_iter().zip(vectors[b]);
            values.into_iter().any(|(a, b)| a.abs_diff(b) > 3)
        };
        let (mut right, mut down) = (0u16, 0u16);
        for (number, place) in [(0, 0), (8, 0), (0, 8), (8, 8)].into_iter().enumerate() {
            let at = self.vector_at((x, y), place);
            let shift = 2 * (number % 2) + 8 * (number / 2);
            if (x > 0 || place.0 > 0) && differs(at, at - 1) {
                right |= 0x11 << shift;
            }
            if (self.neighbors(x, y)[1] || place.1 > 0) && differs(at, at - stride) {
                down |= 3 << shift;
            }
        }
        if self.version == Version::Three {
            // The blocks on both sides of an edge count here.
            right |= (right & 0x4444) >> 1;
            down |= (down & 0x0f00) >> 4;
            if x > 0 {
                self.infos[index - 1].edges |= (right & 0x1111) << 3;
            }
            if self.neighbors(x, y)[1] {
                self.infos[index - self.width].edges |= (down & 15) << 12;
            }
        }
        right | down
    }
}

/// A part of a macroblock: its place, its size and the direction that it is predicted from.
type Part = ((usize, usize), (usize, usize), usize);

fn add(a: Vector, b: Vector) -> Vector {
    [0, 1].map(|i| a[i].wrapping_add(b[i]))
}

/// What there is around a 4x4 block in a macroblock with `size` of them in a row. `near` is
/// from [`Reading::neighbors`].
fn around((x, y): (usize, usize), size: usize, near: [bool; 4]) -> Around {
    let [left, above, _, right] = near;
    Around {
        above: y > 0 || above,
        left: x > 0 || left,
        right: match (x + 1 == size, y) {
            (false, 0) => above,
            (true, 0) => right,
            (is_last, _) => !is_last,
        },
        below: x == 0 && y + 1 < size && left,
    }
}

pub(crate) struct Decoder {
    version: Version,
    config: Config,
    /// The size in the container.
    size: Option<(usize, usize)>,
    /// The size of the last picture.
    last_size: Option<(usize, usize)>,
    /// The last two pictures that others are predicted from.
    references: [Option<Reference>; 2],
}

impl Decoder {
    pub fn new(version: Version) -> Decoder {
        Decoder {
            version,
            config: Config::default(),
            size: None,
            last_size: None,
            references: [None, None],
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let (size, config) = Config::read(config)?;
        self.size = size.or(self.size);
        self.config = config;
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let version = self.version;
        let size = match version {
            Version::Three => self.size,
            Version::Four => self.last_size.or(self.size),
        };
        let parts = slices(data)?;
        let read = |number: usize, size| {
            let (data, _) = parts.get(number).ok_or(Error::UnexpectedEnd)?;
            Slice::read(data, version, &self.config, size)
        };
        let mut slice = read(0, size)?;
        if slice.first > 0 {
            return Err(Error::Invalid("the first slice is not at the start"));
        }
        let (kind, time) = (slice.kind, slice.time);
        let (width, height) = slice.size;
        let size = match version {
            Version::Three => size,
            Version::Four => Some(slice.size),
        };
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        let count = columns * rows;

        let fits = |reference: &Reference| {
            let plane = &reference.picture.planes[0];
            (plane.width, plane.height) == (16 * columns, 16 * rows)
        };
        for reference in &mut self.references {
            reference.take_if(|reference| !fits(reference));
        }
        let [before, last] = self.references.each_ref().map(Option::as_ref);
        let (sources, needed) = match kind {
            PictureKind::I => ([None, None], 0),
            PictureKind::P => ([last, None], 1),
            PictureKind::B => ([before, last], 2),
        };
        if sources.iter().flatten().count() < needed {
            return Err(Error::Missing("a frame to predict from"));
        }
        let mut distances = [8192; 2];
        if let [Some(before), Some(after)] = sources {
            let between = |a: u32, b: u32| a.wrapping_sub(b) & 0x1fff;
            let whole = between(after.time, before.time);
            let parts = [between(time, before.time), between(after.time, time)];
            if whole > 0 {
                distances = parts.map(|part| (part << 14) / whole);
            }
        }
        let picture = match last {
            // What is missing later stays like this.
            Some(last) => Picture::clone(&last.picture),
            None => Picture::new(16 * columns, 16 * rows, ChromaFormat::Yuv420, 3, 128)?,
        };
        let mut reading = Reading {
            version,
            kind,
            width: columns,
            height: rows,
            picture,
            sources,
            distances,
            infos: vec![Info::default(); count],
            is_done: vec![false; count],
            vectors: [(); 2].map(|_| vec![[0; 2]; 4 * count]),
            modes_above: vec![-1; 4 * columns],
            modes_left: [-1; 4],
            first: 0,
            skipped: 0,
            #[cfg(test)]
            has_lone_mean: false,
        };
        let mut result = Ok(());
        let mut part = 0;
        loop {
            // If the next part is no slice, it belongs to this one.
            let (data, own) = parts[part];
            part += 1;
            let mut following = read(part, size);
            let data = match following.is_err() && part < parts.len() {
                true => {
                    part += 1;
                    following = read(part, size);
                    data
                }
                false => &data[..own],
            };
            let position = slice.bits.position();
            slice.bits = BitReader::new(data);
            slice.bits.back_to(position);
            let is_same = slice.kind == kind && slice.size == (width, height);
            let end = (following.as_ref()).map_or(count, |next| next.first.min(count));
            let this = match is_same && end > slice.first {
                true => reading.read_slice(&mut slice, end),
                false => Err(Error::Invalid("slices do not belong together")),
            };
            result = result.and(this);
            match following {
                Ok(following) => slice = following,
                Err(_) => break,
            }
        }
        let missing = reading.is_done.iter().filter(|is_done| !**is_done).count();
        if missing == count {
            return result.and(Err(Error::UnexpectedEnd));
        }
        if missing > 0 {
            result = result.and(Err(Error::UnexpectedEnd));
        }
        for row in 0..rows {
            let is_small = width * height <= 176 * 144;
            filter::filter_row(
                &mut reading.picture,
                &mut reading.infos,
                (columns, rows),
                row,
                version == Version::Three,
                is_small,
            );
        }

        let picture = Arc::new(reading.picture);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = kind == PictureKind::I;
        info.is_damaged = result.is_err() || sources.iter().flatten().any(|s| s.is_damaged);
        info.missing_macroblocks = missing;
        let is_damaged = info.is_damaged;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        let (infos, [vectors, _]) = (reading.infos, reading.vectors);
        self.last_size = Some((width, height));
        if kind == PictureKind::B {
            output.show(frame);
            return result;
        }
        output.show_later(frame);
        self.references.swap(0, 1);
        self.references[1] = Some(Reference {
            picture,
            infos,
            vectors,
            time,
            is_damaged,
        });
        result
    }

    fn reset(&mut self) {
        self.references = [None, None];
    }
}
