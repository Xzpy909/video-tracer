//! Coefficients and their transforms.

use std::array;
use std::sync::LazyLock;

use super::lengths;
use crate::bits::BitReader;
use crate::error::Result;
use crate::picture::Plane;
use crate::rv40;
use crate::vlc::Vlc;

/// What coefficients are multiplied with, times 16.
const QUANTS: [i32; 32] = [
    60, 67, 76, 85, 96, 108, 121, 136, 152, 171, 192, 216, 242, 272, 305, 341, 383, 432, 481, 544,
    606, 683, 767, 854, 963, 1074, 1212, 1392, 1566, 1708, 1978, 2211,
];

/// The quantiser for the first coefficient of Cb and Cr.
const CHROMA_FIRST: [u8; 32] = [
    0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15, 16, 17, 18, 18, 19, 20, 20, 21,
    21, 22, 22, 23, 23,
];

/// The one for their other coefficients.
const CHROMA_OTHERS: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 17, 18, 19, 20, 20, 21, 22, 22,
    23, 23, 24, 24, 25, 25,
];

/// Codes for the coefficients of some quantisers. The first ones are for luma.
struct Levels {
    first: [Vlc; 2],
    second: [Vlc; 2],
    third: [Vlc; 2],
    large: Vlc,
}

struct Codes {
    intra: Vec<Levels>,
    inter: Vec<Levels>,
    /// Which blocks have coefficients, for 8x8 samples and for the four quarters of 16x16.
    small_patterns: Vec<Vlc>,
    large_patterns: Vec<Vlc>,
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    let tables = |lengths: &'static str, size: usize| {
        let tables = lengths.as_bytes().chunks(size);
        tables.map(|lengths| rv40::codes(lengths, |i| i as u16))
    };
    let levels = |[first, second, third, large]: [&'static str; 4]| {
        let mut first = tables(first, 864);
        let mut second = tables(second, 108);
        let mut third = tables(third, 108);
        let pair = |tables: &mut dyn Iterator<Item = Vlc>| {
            array::from_fn(|_| tables.next().expect("there are two for each"))
        };
        let levels = tables(large, 32).map(|large| Levels {
            first: pair(&mut first),
            second: pair(&mut second),
            third: pair(&mut third),
            large,
        });
        levels.collect()
    };
    Codes {
        intra: levels([
            lengths::FIRST_INTRA,
            lengths::SECOND_INTRA,
            lengths::THIRD_INTRA,
            lengths::LEVELS_INTRA,
        ]),
        inter: levels([
            lengths::FIRST_INTER,
            lengths::SECOND_INTER,
            lengths::THIRD_INTER,
            lengths::LEVELS_INTER,
        ]),
        small_patterns: tables(lengths::SMALL_PATTERNS, 64).collect(),
        large_patterns: tables(lengths::LARGE_PATTERNS, 64).collect(),
    }
});

/// Everything that the coefficients of a block depend on.
#[derive(Clone, Copy)]
pub struct Quant {
    pub value: usize,
    /// Chooses the codes.
    pub code: usize,
    pub is_intra: bool,
}

impl Quant {
    fn levels(self) -> &'static Levels {
        match self.is_intra {
            true => &CODES.intra[intra_set(self.code)],
            false => &CODES.inter[inter_set(self.code)],
        }
    }

    /// Returns a bit for each block that has coefficients: four of luma, and then Cb and Cr.
    /// `has_small` is for transforms of 4x4 samples.
    pub fn small_pattern(self, bits: &mut BitReader, has_small: bool) -> Result<u32> {
        let codes = &CODES.small_patterns[4 * inter_set(self.code) + self.subset(has_small)];
        Ok(codes.read(bits)?.into())
    }

    fn subset(self, has_small: bool) -> usize {
        2 * usize::from(!self.is_intra) + usize::from(!has_small)
    }

    /// The same for 16 blocks of luma in rows, and then four of Cb and four of Cr.
    pub fn large_pattern(self, bits: &mut BitReader, has_small: bool) -> Result<u32> {
        let set = inter_set(self.code);
        let codes = match self.subset(has_small) {
            0 => &CODES.small_patterns[4 * set..],
            subset => &CODES.large_patterns[12 * set + 4 * (subset - 1)..],
        };
        let mut pattern = 0;
        for (quarter, codes) in (0..).zip(&codes[..4]) {
            let part = u32::from(codes.read(bits)?);
            let place = 2 * (quarter & 1) + 8 * (quarter >> 1);
            pattern |= (part & 3) << place | (part >> 2 & 3) << (place + 4);
            pattern |= (part >> 4 & 1) << (16 + quarter) | (part >> 5) << (20 + quarter);
        }
        Ok(pattern)
    }
}

/// The codes for quantisers in blocks that are predicted from other pictures.
fn inter_set(quant: usize) -> usize {
    match quant {
        7..31 => (quant - 3) / 4,
        _ => 0,
    }
}

fn intra_set(quant: usize) -> usize {
    match quant {
        0..10 => 0,
        10..16 => 1,
        16..20 => 2,
        20..25 => 3,
        25..30 => 4,
        _ => 0,
    }
}

/// Reads a large coefficient. `least` is the smallest one.
#[cold]
fn read_large(bits: &mut BitReader, codes: &Levels, least: i32) -> Result<i32> {
    let code = i32::from(codes.large.read(bits)?);
    Ok(least
        + match code {
            0..=23 => code,
            _ => (1 << (code - 23)) + bits.take(code as u32 - 23) as i32 + 22,
        })
}

/// Reads 2x2 coefficients. `group` tells how large each one is, as digits from 0 to 2, or 3 for
/// the first one. The largest of each means that it follows.
#[inline(always)]
fn read_corner(
    bits: &mut BitReader,
    codes: &Levels,
    group: u16,
    output: &mut [i16],
    places: [usize; 4],
    quants: [i32; 2],
) -> Result<()> {
    let digits = [group / 27, group / 9 % 3, group / 3 % 3, group % 3];
    for (index, (digit, place)) in digits.into_iter().zip(places).enumerate() {
        let largest = if index == 0 { 3 } else { 2 };
        let value = match i32::from(digit) {
            0 => continue,
            digit if digit == largest => read_large(bits, codes, largest)?,
            digit => digit,
        };
        let value = if bits.flag() { -value } else { value };
        let quant = quants[usize::from(index > 0)];
        output[place] = ((value * quant + 8) >> 4) as i16;
    }
    Ok(())
}

/// Reads 4x4 coefficients into a larger block with this many in a row.
fn read_block(
    bits: &mut BitReader,
    codes: &Levels,
    is_chroma: bool,
    output: &mut [i16],
    stride: usize,
    [first_quant, quant]: [i32; 2],
) -> Result<()> {
    let is_chroma = usize::from(is_chroma);
    let pattern = codes.first[is_chroma].read(bits)?;
    let corners = [
        (true, 0, pattern >> 3, first_quant),
        (pattern & 4 > 0, 2, 0, quant),
        (pattern & 2 > 0, 2 * stride, 0, quant),
        (pattern & 1 > 0, 2 * stride + 2, 0, quant),
    ];
    for (index, (is_there, at, mut group, first)) in corners.into_iter().enumerate() {
        if !is_there {
            continue;
        }
        match index {
            0 => {}
            3 => group = codes.third[is_chroma].read(bits)?,
            _ => group = codes.second[is_chroma].read(bits)?,
        }
        let places = match index {
            // Columns come first here.
            2 => [at, at + stride, at + 1, at + stride + 1],
            _ => [at, at + 1, at + stride, at + stride + 1],
        };
        read_corner(bits, codes, group, output, places, [first, quant])?;
    }
    Ok(())
}

/// The coefficients for 16x16 samples of luma, and those for Cb and Cr.
pub struct Coefficients {
    planes: [[i16; 256]; 3],
}

/// How the coefficients belong together.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// 8x8 samples with transforms of 4x4, and the same with one transform.
    SmallQuarters,
    Small,
    /// 16x16 samples with transforms of 4x4, and the same with one transform. Cb and Cr then have
    /// one of 8x8.
    LargeQuarters,
    Large,
}

impl Coefficients {
    /// Reads the blocks that `pattern` has.
    pub fn read(
        bits: &mut BitReader,
        quant: Quant,
        pattern: u32,
        shape: Shape,
    ) -> Result<Coefficients> {
        let codes = quant.levels();
        let mut planes = [[0; 256]; 3];
        let is_large = matches!(shape, Shape::LargeQuarters | Shape::Large);
        let (luma_count, chroma_count) = if is_large { (16, 4) } else { (4, 1) };
        let has_quarters = matches!(shape, Shape::SmallQuarters | Shape::LargeQuarters);
        let luma = QUANTS[quant.value];
        let first = QUANTS[usize::from(CHROMA_FIRST[quant.value])];
        let others = QUANTS[usize::from(CHROMA_OTHERS[quant.value])];
        let mut pattern = pattern;
        for (plane, output) in planes.iter_mut().enumerate() {
            let count = if plane == 0 { luma_count } else { chroma_count };
            // How many blocks there are in a row.
            let columns = if count == 16 { 4 } else { 2 };
            for index in 0..count {
                let is_there = pattern & 1 > 0;
                pattern >>= 1;
                if !is_there {
                    continue;
                }
                let (start, stride) = match has_quarters || count == 1 {
                    true => (16 * index, 4),
                    false => {
                        let stride = 4 * columns;
                        (
                            4 * (index % columns) + 4 * stride * (index / columns),
                            stride,
                        )
                    }
                };
                let quants = match plane {
                    0 => [luma; 2],
                    _ if index == 0 || has_quarters => [first, others],
                    _ => [others; 2],
                };
                let output = &mut output[start..];
                read_block(bits, codes, plane > 0, output, stride, quants)?;
            }
        }
        Ok(Coefficients { planes })
    }

    /// Adds one of the small blocks to a plane.
    pub fn add_4x4(&self, index: usize, block: usize, plane: &mut Plane<u8>, x: usize, y: usize) {
        let input = self.planes[index][16 * block..].first_chunk().unwrap();
        add(transform::<4, 16, 5>(input, line_4), plane, x, y);
    }

    /// Adds the whole block to a plane. `SIZE` is that of the transform.
    pub fn add_8x8(&self, index: usize, plane: &mut Plane<u8>, x: usize, y: usize) {
        let input = self.planes[index].first_chunk().unwrap();
        add(transform::<8, 64, 7>(input, line_8), plane, x, y);
    }

    pub fn add_16x16(&self, plane: &mut Plane<u8>, x: usize, y: usize) {
        add(
            transform::<16, 256, 7>(&self.planes[0], line_16),
            plane,
            x,
            y,
        );
    }
}

fn add<const SIZE: usize>(block: [[i32; SIZE]; SIZE], plane: &mut Plane<u8>, x: usize, y: usize) {
    let rows = plane.samples[y * plane.width + x..].chunks_mut(plane.width);
    for (row, differences) in rows.zip(&block) {
        for (sample, difference) in row.iter_mut().zip(differences) {
            *sample = (i32::from(*sample) + difference).clamp(0, 255) as u8;
        }
    }
}

/// Transforms the columns and then the rows.
#[inline(always)]
fn transform<const SIZE: usize, const COUNT: usize, const SHIFT: u32>(
    input: &[i16; COUNT],
    line: impl Fn([i32; SIZE]) -> [i32; SIZE],
) -> [[i32; SIZE]; SIZE] {
    let round = |value: i32| (value + (1 << (SHIFT - 1))) >> SHIFT;
    let mut columns = [[0; SIZE]; SIZE];
    for (x, column) in columns.iter_mut().enumerate() {
        *column = line(array::from_fn(|y| input[SIZE * y + x].into())).map(round);
        if SIZE == 16 {
            *column = column.map(|value| value.clamp(-0x8000, 0x7fff));
        }
    }
    array::from_fn(|y| line(array::from_fn(|x| columns[x][y])).map(round))
}

fn line_4([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    let (sum, difference) = (13 * (a + c), 13 * (a - c));
    let (first, second) = (17 * b + 7 * d, 7 * b - 17 * d);
    [
        sum + first,
        difference + second,
        difference - second,
        sum - first,
    ]
}

/// Puts the parts of even and odd coefficients together.
#[inline(always)]
fn join<const HALF: usize, const SIZE: usize>(even: [i32; HALF], odd: [i32; HALF]) -> [i32; SIZE] {
    array::from_fn(|i| match i < HALF {
        true => even[i] + odd[i],
        false => even[SIZE - 1 - i] - odd[SIZE - 1 - i],
    })
}

#[inline(always)]
fn multiply<const SIZE: usize>(weights: &[[i32; SIZE]; SIZE], values: [i32; SIZE]) -> [i32; SIZE] {
    weights.map(|weights| (0..SIZE).map(|i| weights[i] * values[i]).sum())
}

fn line_8(line: [i32; 8]) -> [i32; 8] {
    const ODD: [[i32; 4]; 4] = [
        [51, 43, 29, 10],
        [43, -10, -51, -29],
        [29, -51, 10, 43],
        [10, -29, 43, -51],
    ];
    let [a, b, c, d, e, f, g, h] = line;
    let even = [37 * (a + e), 37 * (a - e)];
    let even = join::<2, 4>(even, [48 * c + 20 * g, 20 * c - 48 * g]);
    join(even, multiply(&ODD, [b, d, f, h]))
}

fn line_16(line: [i32; 16]) -> [i32; 16] {
    const MIDDLE: [[i32; 4]; 4] = [
        [36, 31, 20, 7],
        [31, -7, -36, -20],
        [20, -36, 7, 31],
        [7, -20, 31, -36],
    ];
    const ODD: [[i32; 8]; 8] = [
        [37, 35, 32, 28, 23, 17, 11, 4],
        [35, 23, 4, -17, -32, -37, -28, -11],
        [32, 4, -28, -35, -11, 23, 37, 17],
        [28, -17, -35, 4, 37, 11, -32, -23],
        [23, -32, -11, 37, -4, -35, 17, 28],
        [17, -37, 23, 11, -35, 28, 4, -32],
        [11, -28, 37, -32, 17, 4, -23, 35],
        [4, -11, 17, -23, 28, -32, 35, -37],
    ];
    let even = [26 * (line[0] + line[8]), 26 * (line[0] - line[8])];
    let turned = [34 * line[4] + 14 * line[12], 14 * line[4] - 34 * line[12]];
    let even = join::<2, 4>(even, turned);
    let even = join::<4, 8>(even, multiply(&MIDDLE, array::from_fn(|i| line[4 * i + 2])));
    join(even, multiply(&ODD, array::from_fn(|i| line[2 * i + 1])))
}
