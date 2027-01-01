//! The coefficients of a plane. Each picture is divided into bands: a small version of it, and
//! the details that lead to one that is twice as large, several times over.

use crate::error::{Error, Result};

use super::numbers::{Bits, Coder, place};
use super::wavelet;

/// How many times a picture is divided at most.
const MOST_LEVELS: usize = 5;

/// How precise coefficients are, by band. It is subtracted from the number of a slice.
type Matrix = [[u32; 4]; MOST_LEVELS];

/// The usual ones, by filter and level, from the smallest one on. All those with the same filter
/// are for up to 4 levels.
const MATRICES: [[[u32; 4]; 4]; wavelet::COUNT] = [
    [[5, 3, 3, 0], [0, 4, 4, 1], [0, 5, 5, 2], [0, 6, 6, 3]],
    [[4, 2, 2, 0], [0, 4, 4, 2], [0, 5, 5, 3], [0, 7, 7, 5]],
    [[5, 3, 3, 0], [0, 4, 4, 1], [0, 5, 5, 2], [0, 6, 6, 3]],
    [[8, 4, 4, 0], [0, 4, 4, 0], [0, 4, 4, 0], [0, 4, 4, 0]],
    [[8, 4, 4, 0], [0, 4, 4, 0], [0, 4, 4, 0], [0, 4, 4, 0]],
    [
        [0, 4, 4, 8],
        [0, 8, 8, 12],
        [0, 13, 13, 17],
        [0, 17, 17, 21],
    ],
    [[3, 1, 1, 0], [0, 4, 4, 2], [0, 6, 6, 5], [0, 9, 9, 7]],
];

const MOST_QUANT: u32 = 115;

/// Turns stored numbers back into coefficients.
#[derive(Clone, Copy)]
struct Quant {
    factor: u32,
    offset: u32,
}

impl Quant {
    /// The steps double with every fourth number.
    fn new(number: u32, is_intra: bool) -> Option<Quant> {
        if number > MOST_QUANT {
            return None;
        }
        let base = 1u64 << (number / 4);
        let factor = match number % 4 {
            0 => 4 * base,
            1 => (503_829 * base + 52_958) / 105_917,
            2 => (665_857 * base + 58_854) / 117_708,
            _ => (440_253 * base + 32_722) / 65_444,
        };
        let offset = match (number, is_intra) {
            (0, _) => 1,
            (1, true) => 2,
            (_, true) => factor.div_ceil(2),
            (_, false) => (factor * 3 + 4) / 8,
        };
        Some(Quant {
            factor: factor as u32,
            offset: offset as u32 + 2,
        })
    }

    #[inline(always)]
    fn size(self, value: u32) -> i32 {
        (value.wrapping_mul(self.factor).wrapping_add(self.offset) >> 2) as i32
    }

    #[inline(always)]
    fn value(self, value: i32) -> i32 {
        match value {
            0 => 0,
            1.. => self.size(value as u32),
            _ => self.size(value.unsigned_abs()).wrapping_neg(),
        }
    }
}

/// The bands of a plane. The small picture is at the top left, with its details to the right of
/// it, below and diagonally, and so on.
pub(super) struct Bands {
    pub samples: Vec<i32>,
    pub width: usize,
    pub height: usize,
    /// How many times the picture was divided.
    pub depth: usize,
}

/// Where a band is.
#[derive(Clone, Copy)]
struct Band {
    start: usize,
    width: usize,
    height: usize,
    /// 0 for the small picture, 1 for details from left to right, 2 for those from top to bottom,
    /// and 3 for both.
    kind: usize,
}

impl Bands {
    /// Bands for a plane of this size, which becomes larger so that it can be divided.
    fn new((width, height): (usize, usize), depth: usize) -> Bands {
        let size = 1 << depth;
        let (width, height) = (width.next_multiple_of(size), height.next_multiple_of(size));
        Bands {
            samples: vec![0; width * height],
            width,
            height,
            depth,
        }
    }

    /// `level` counts from the smallest picture.
    fn band(&self, level: usize, kind: usize) -> Band {
        let shift = self.depth - level;
        let (width, height) = (self.width >> shift, self.height >> shift);
        Band {
            start: (kind / 2) * height * self.width + kind % 2 * width,
            width,
            height,
            kind,
        }
    }

    /// Adds to each sample of the smallest picture what is expected from those around it.
    fn add_expected(&mut self) {
        let band = self.band(0, 0);
        let stride = self.width;
        for y in 0..band.height {
            for x in 0..band.width {
                let at = y * stride + x;
                let expected = match (x, y) {
                    (0, 0) => 0,
                    (_, 0) => self.samples[at - 1],
                    (0, _) => self.samples[at - stride],
                    _ => {
                        let sum = self.samples[at - 1]
                            .wrapping_add(self.samples[at - stride])
                            .wrapping_add(self.samples[at - stride - 1]);
                        third(sum)
                    }
                };
                self.samples[at] = self.samples[at].wrapping_add(expected);
            }
        }
    }
}

/// A third of a number, in the way of the format.
pub(super) fn third(sum: i32) -> i32 {
    sum.wrapping_add(1).wrapping_mul(21845).wrapping_add(10922) >> 16
}

/// All levels with their kinds of bands.
fn bands(depth: usize) -> impl Iterator<Item = (usize, usize)> {
    (0..depth).flat_map(|level| (usize::from(level > 0)..4).map(move |kind| (level, kind)))
}

/// How the coefficients of a picture are stored.
pub(super) struct Layout {
    pub filter: usize,
    depth: usize,
    storage: Storage,
}

enum Storage {
    /// Each band on its own, divided into blocks. The first numbers are for the smallest picture,
    /// and the others for each level.
    Bands {
        blocks: [(usize, usize); MOST_LEVELS + 1],
        /// Each block can change how precise coefficients are.
        has_changes: bool,
    },
    /// Everything that belongs to a part of the picture together.
    Slices {
        count: (usize, usize),
        matrix: Matrix,
        size: SliceSize,
    },
}

enum SliceSize {
    /// The number of bytes as a fraction.
    Fixed(u64, u64),
    /// Each one has its size. There can be something in front, and the sizes have a factor.
    Own(usize, usize),
}

/// What tells how to read [`Layout`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Bands,
    FixedSlices,
    OwnSlices,
}

impl Layout {
    pub fn read(
        bits: &mut Bits,
        kind: Kind,
        size: (usize, usize),
        has_row_wavelets: bool,
    ) -> Result<Layout> {
        let filter = bits.number() as usize;
        if filter >= wavelet::COUNT {
            return Err(Error::Invalid("the wavelet"));
        }
        let depth = bits.number() as usize;
        if !(1..=MOST_LEVELS).contains(&depth) {
            return Err(Error::Unsupported("such a number of levels"));
        }
        if has_row_wavelets && (bits.flag() || bits.flag()) {
            return Err(Error::Unsupported("other wavelets for rows"));
        }
        let storage = if kind == Kind::Bands {
            let mut blocks = [(1, 1); MOST_LEVELS + 1];
            let mut has_changes = false;
            if bits.flag() {
                for (level, blocks) in blocks[..=depth].iter_mut().enumerate() {
                    let most = |size: usize| size >> (depth - level);
                    *blocks = (
                        read_count(bits, most(size.0))?,
                        read_count(bits, most(size.1))?,
                    );
                }
                has_changes = match bits.number() {
                    0 => false,
                    1 => true,
                    _ => return Err(Error::Invalid("the mode of blocks")),
                };
            }
            Storage::Bands {
                blocks,
                has_changes,
            }
        } else {
            let count = (read_count(bits, size.0)?, read_count(bits, size.1)?);
            let (first, second) = (bits.number(), bits.number());
            let size = match kind {
                Kind::FixedSlices if second == 0 => {
                    return Err(Error::Invalid("the size of slices"));
                }
                Kind::FixedSlices => SliceSize::Fixed(first.into(), second.into()),
                _ => SliceSize::Own(first as usize, second as usize),
            };
            Storage::Slices {
                count,
                matrix: read_matrix(bits, filter, depth)?,
                size,
            }
        };
        if bits.is_over() {
            return Err(Error::UnexpectedEnd);
        }
        bits.align();
        Ok(Layout {
            filter,
            depth,
            storage,
        })
    }
}

/// How many parts something has.
fn read_count(bits: &mut Bits, most: usize) -> Result<usize> {
    match bits.number() as usize {
        count if (1..=most.max(1)).contains(&count) => Ok(count),
        _ => Err(Error::Invalid("the number of parts")),
    }
}

fn read_matrix(bits: &mut Bits, filter: usize, depth: usize) -> Result<Matrix> {
    let mut matrix = Matrix::default();
    if bits.flag() {
        for (level, kind) in bands(depth) {
            matrix[level][kind] = bits.number();
        }
        return Ok(matrix);
    }
    let usual = &MATRICES[filter];
    if depth > usual.len() {
        return Err(Error::Invalid("there is no matrix for so many levels"));
    }
    for (level, (row, usual)) in matrix.iter_mut().zip(&usual[..depth]).enumerate() {
        *row = *usual;
        if filter == 3 {
            // This one does not make the samples smaller in each step.
            *row = row.map(|value| value + 4 * (depth - 1 - level) as u32);
        }
    }
    Ok(matrix)
}

/// The data of a band: the first number for how precise it is, and the coefficients.
type BandData<'a> = (u32, &'a [u8]);

/// What belongs to the coefficients of a picture, for each of the three planes.
pub(super) enum Data<'a> {
    Bands([Vec<BandData<'a>>; 3]),
    /// For each slice the number for how precise it is, and the coefficients. Those of the second
    /// and third plane take turns if they are in the same place.
    Slices([Vec<(u32, Bits<'a>)>; 3], bool),
}

impl<'a> Data<'a> {
    /// Finds the data of the parts. What is missing is empty, and the flag is `false` then.
    pub fn read(bits: &mut Bits<'a>, layout: &Layout) -> (Data<'a>, bool) {
        let mut is_fine = true;
        match &layout.storage {
            Storage::Bands { .. } => {
                let planes = [(); 3].map(|()| {
                    let bands = bands(layout.depth).map(|_| {
                        bits.align();
                        let length = bits.number() as usize;
                        if length == 0 {
                            return (0, &[][..]);
                        }
                        let quant = bits.number();
                        let data = bits.bytes(length);
                        is_fine &= data.len() == length && quant <= MOST_QUANT;
                        (quant, data)
                    });
                    bands.collect()
                });
                (Data::Bands(planes), is_fine)
            }
            Storage::Slices { count, size, .. } => {
                let count = count.0 * count.1;
                let mut planes = [(); 3].map(|()| Vec::new());
                let mut number = 0;
                while number < count && !bits.is_over() {
                    match *size {
                        SliceSize::Fixed(bytes, parts) => {
                            let end = |slice: usize| slice as u64 * bytes / parts;
                            let bytes = (end(number + 1) - end(number)) as usize;
                            let mut slice = bits.split(8 * bytes);
                            let quant = slice.take(7);
                            let size = slice.take((8 * bytes).max(1).ilog2() + 1);
                            let luma = slice.split(size as usize);
                            planes[0].push((quant, luma));
                            planes[1].push((quant, slice.clone()));
                            planes[2].push((quant, slice));
                        }
                        SliceSize::Own(before, factor) => {
                            bits.bytes(before);
                            let quant = bits.take(8);
                            for plane in &mut planes {
                                let length = bits.take(8) as usize * factor;
                                plane.push((quant, Bits::new(bits.bytes(length))));
                            }
                        }
                    }
                    number += 1;
                }
                is_fine &= number == count && !bits.is_over();
                let is_shared = matches!(size, SliceSize::Fixed(..));
                (Data::Slices(planes, is_shared), is_fine)
            }
        }
    }
}

/// How pictures are stored, apart from the layout.
#[derive(Clone, Copy)]
pub(super) struct Options {
    pub is_intra: bool,
    pub has_coder: bool,
    /// The smallest picture has differences to what is expected.
    pub has_expected: bool,
    /// Old encoders did not store changes for bands with only one block.
    pub lacks_changes: bool,
}

/// Reads the coefficients of a plane and puts its samples back together. The flag is `false` if
/// something is wrong.
pub(super) fn decode(
    data: &Data,
    layout: &Layout,
    plane: usize,
    size: (usize, usize),
    options: Options,
) -> (Bands, bool) {
    let mut to = Bands::new(size, layout.depth);
    let is_fine = match (data, &layout.storage) {
        (Data::Bands(planes), Storage::Bands { .. }) => {
            let mut is_fine = true;
            for ((level, kind), &(quant, data)) in bands(layout.depth).zip(&planes[plane]) {
                if !data.is_empty() {
                    is_fine &= read_band(&mut to, (level, kind), (quant, data), layout, options);
                }
            }
            is_fine
        }
        (Data::Slices(planes, is_shared), Storage::Slices { count, matrix, .. }) => {
            let turn = (*is_shared && plane > 0).then(|| plane - 1);
            read_slices(&mut to, &planes[plane], *count, matrix, turn)
        }
        _ => return (to, true),
    };
    if options.has_expected {
        to.add_expected();
    }
    wavelet::restore(&mut to, layout.filter);
    (to, is_fine)
}

pub(super) fn read_band(
    to: &mut Bands,
    (level, kind): (usize, usize),
    (mut quant, data): BandData,
    layout: &Layout,
    options: Options,
) -> bool {
    let Storage::Bands {
        blocks,
        has_changes,
    } = layout.storage
    else {
        return false;
    };
    let blocks = blocks[if kind == 0 { 0 } else { level + 1 }];
    let is_one = blocks == (1, 1);
    let has_changes = has_changes && !(options.lacks_changes && is_one);
    let band = to.band(level, kind);
    let smaller = (level > 0).then(|| to.band(level - 1, kind));
    let (mut bits, mut coder) = (Bits::new(data), Coder::new(data));
    let edge = |index: usize, count: usize, size: usize| size * index / count;
    for down in 0..blocks.1 {
        let rows = edge(down, blocks.1, band.height)..edge(down + 1, blocks.1, band.height);
        for right in 0..blocks.0 {
            let columns = edge(right, blocks.0, band.width)..edge(right + 1, blocks.0, band.width);
            let mut flag = || match options.has_coder {
                true => coder.flag(place::EMPTY),
                false => bits.flag(),
            };
            if !is_one && flag() {
                continue;
            }
            if has_changes {
                let change = match options.has_coder {
                    true => coder.signed(place::QUANT, |place| place, place::QUANT_DATA),
                    false => bits.signed(),
                };
                quant = quant.wrapping_add_signed(change);
            }
            let Some(quant) = Quant::new(quant, options.is_intra) else {
                return false;
            };
            for y in rows.clone() {
                if options.has_coder {
                    let smaller = smaller.map(|band| band.start + y / 2 * to.width);
                    let at = band.start + y * to.width;
                    read_row(
                        to,
                        &mut coder,
                        (at, y, band.kind),
                        columns.clone(),
                        smaller,
                        quant,
                    );
                    if coder.is_damaged() {
                        return false;
                    }
                } else {
                    let row = &mut to.samples[band.start + y * to.width..];
                    for sample in &mut row[columns.clone()] {
                        *sample = quant.value(bits.signed());
                    }
                }
            }
        }
    }
    options.has_coder || !bits.is_over()
}

/// Reads a row of a block. `smaller` is where the row of the same band for the next smaller
/// picture starts.
#[inline]
fn read_row(
    to: &mut Bands,
    coder: &mut Coder,
    (start, y, kind): (usize, usize, usize),
    columns: std::ops::Range<usize>,
    smaller: Option<usize>,
    quant: Quant,
) {
    for x in columns {
        let at = start + x;
        let above = if y > 0 { to.samples[at - to.width] } else { 0 };
        let (mut left, mut corner) = (0, 0);
        if x > 0 {
            left = to.samples[at - 1];
            corner = if y > 0 {
                to.samples[at - to.width - 1]
            } else {
                0
            };
        }
        let has_smaller = smaller.is_some_and(|row| to.samples[row + x / 2] != 0);
        let place =
            place::FIRST + usize::from(left | above | corner == 0) + 2 * usize::from(has_smaller);
        let next = |place: usize| match place {
            0 | 1 => place::AFTER_ZERO,
            2 | 3 => place::AFTER_OTHER,
            8 | 13 => place,
            _ => place + 1,
        };
        let value = coder.number(place, next, place::DATA);
        if value == 0 {
            to.samples[at] = 0;
            continue;
        }
        let beside = match kind {
            1 => above,
            2 => left,
            _ => 0,
        };
        let size = quant.size(value);
        let is_negative = coder.flag(place::SIGN.wrapping_add_signed(beside.signum() as isize));
        to.samples[at] = if is_negative {
            size.wrapping_neg()
        } else {
            size
        };
    }
}

/// `turn` tells which of two planes this is that are in the same place.
fn read_slices(
    to: &mut Bands,
    slices: &[(u32, Bits)],
    count: (usize, usize),
    matrix: &Matrix,
    turn: Option<usize>,
) -> bool {
    let mut is_fine = true;
    for (number, (quant, bits)) in slices.iter().enumerate() {
        let mut bits = bits.clone();
        let (right, down) = (number % count.0, number / count.0);
        for (level, kind) in bands(to.depth) {
            let band = to.band(level, kind);
            let quant = quant.saturating_sub(matrix[level][kind]);
            let Some(quant) = Quant::new(quant, true) else {
                is_fine = false;
                break;
            };
            let columns = band.width * right / count.0..band.width * (right + 1) / count.0;
            for y in band.height * down / count.1..band.height * (down + 1) / count.1 {
                let row = &mut to.samples[band.start + y * to.width..][columns.clone()];
                match turn {
                    None => {
                        for sample in row {
                            *sample = quant.value(bits.signed());
                        }
                    }
                    Some(turn) => {
                        for sample in row {
                            let pair = [bits.signed(), bits.signed()];
                            *sample = quant.value(pair[turn]);
                        }
                    }
                }
            }
        }
    }
    is_fine
}

#[cfg(test)]
pub(super) fn test_bands(size: (usize, usize), layout: &Layout) -> Bands {
    Bands::new(size, layout.depth)
}

/// For each band the number of coefficients in its blocks, and whether these can change how
/// precise they are.
#[cfg(test)]
pub(super) fn coefficient_counts(
    to: &Bands,
    layout: &Layout,
) -> Vec<((usize, usize), Vec<usize>, bool)> {
    let Storage::Bands {
        blocks,
        has_changes,
    } = layout.storage
    else {
        return Vec::new();
    };
    let counts = bands(layout.depth).map(|(level, kind)| {
        let blocks = blocks[if kind == 0 { 0 } else { level + 1 }];
        let band = to.band(level, kind);
        let count = |block| band.count_in((block % blocks.0, block / blocks.0), blocks);
        let counts = (0..blocks.0 * blocks.1).map(count).collect();
        ((level, kind), counts, has_changes)
    });
    counts.collect()
}

#[cfg(test)]
impl Band {
    fn count_in(&self, part: (usize, usize), count: (usize, usize)) -> usize {
        let length = |size: usize, part: usize, count: usize| {
            size * (part + 1) / count - size * part / count
        };
        length(self.width, part.0, count.0) * length(self.height, part.1, count.1)
    }
}

#[cfg(test)]
impl Bands {
    pub fn count_in_slice(&self, slice: usize, count: (usize, usize)) -> usize {
        let part = (slice % count.0, slice / count.0);
        let bands = bands(self.depth).map(|(level, kind)| self.band(level, kind));
        bands.map(|band| band.count_in(part, count)).sum()
    }
}

#[cfg(test)]
impl Layout {
    /// The number of slices, and what comes before each one and the factor of the sizes, or the
    /// size as a fraction.
    #[expect(clippy::type_complexity)]
    pub fn slices(
        &self,
    ) -> (
        (usize, usize),
        std::result::Result<(usize, usize), (u64, u64)>,
    ) {
        match &self.storage {
            Storage::Bands { .. } => unreachable!(),
            Storage::Slices { count, size, .. } => match *size {
                SliceSize::Fixed(bytes, parts) => (*count, Err((bytes, parts))),
                SliceSize::Own(before, factor) => (*count, Ok((before, factor))),
            },
        }
    }
}
