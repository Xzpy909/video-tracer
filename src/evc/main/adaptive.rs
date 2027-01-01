//! The filter of the Main profile whose coefficients are in the stream.

use super::Tile;
use crate::avs::residue::read_number;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::{Picture, Plane, Sample};

/// How many kinds of 4x4 samples there are, each with its own filter.
const CLASSES: usize = 25;
/// The sum of all coefficients, where those that belong to two samples count twice.
const WHOLE: i32 = 512;

/// Coefficients for luma: those below from the last row up to the one in the middle.
type Luma = [[i32; 13]; CLASSES];
type Chroma = [i32; 7];

/// The filters that pictures can refer to.
#[derive(Debug, Clone)]
pub struct Filters {
    pub luma: Option<Box<Luma>>,
    pub chroma: Option<Chroma>,
}

/// Which coefficient of the small filter each one of the large filter takes, plus one.
const SMALL: [usize; 12] = [0, 0, 1, 0, 0, 2, 3, 4, 0, 0, 5, 6];
/// How each coefficient is coded.
const GROUPS: [usize; 12] = [0, 0, 1, 0, 0, 1, 2, 1, 0, 0, 1, 2];
const SMALL_GROUPS: [usize; 6] = [0, 0, 1, 0, 0, 1];

impl Filters {
    pub fn parse(bits: &mut BitReader) -> Result<Filters> {
        let (has_luma, has_chroma) = (bits.flag(), bits.flag());
        let mut filters = Filters {
            luma: None,
            chroma: None,
        };
        if has_luma {
            filters.luma = Some(Box::new(read_luma(bits)?));
        }
        if has_chroma {
            let orders = read_orders(bits, 2)?;
            let mut filter = [0; 7];
            for (value, group) in filter.iter_mut().zip(SMALL_GROUPS) {
                *value = read_value(bits, orders[group])?;
            }
            filter[6] = middle(&filter[..6])?;
            filters.chroma = Some(filter);
        }
        bits.check()?;
        Ok(filters)
    }
}

/// The middle coefficient, which makes the sum complete.
fn middle(others: &[i32]) -> Result<i32> {
    let value = WHOLE - 2 * others.iter().sum::<i32>();
    if others.iter().any(|other| !(-512..512).contains(other)) || !(-1024..1024).contains(&value) {
        return Err(Error::Invalid("a filter"));
    }
    Ok(value)
}

fn read_luma(bits: &mut BitReader) -> Result<Luma> {
    let error = Error::Invalid("the filters for luma");
    let count = read_number(bits)? as usize + 1;
    if count > CLASSES {
        return Err(error);
    }
    let is_large = bits.flag();
    let mut numbers = [0; CLASSES];
    if count > 1 {
        let size = (count - 1).ilog2() + 1;
        numbers.fill_with(|| bits.take(size) as usize);
    }
    if numbers.iter().any(|number| *number >= count) {
        return Err(error);
    }
    // Whether none, all or some of the classes start with a known filter.
    let uses = read_size(bits, 0)?;
    let mut is_known = [uses == 1; CLASSES];
    if uses == 2 {
        is_known.fill_with(|| bits.flag());
    }
    let mut luma = [[0; 13]; CLASSES];
    for ((filter, choices), _) in luma
        .iter_mut()
        .zip(&CHOICES)
        .zip(is_known)
        .filter(|(_, is_known)| *is_known)
    {
        let known = &KNOWN[usize::from(choices[bits.take(4) as usize])];
        for (value, known) in filter.iter_mut().zip(known) {
            *value = i32::from(*known);
        }
    }
    let has_empty = bits.flag();
    let adds_last = !has_empty && count > 1 && bits.flag();
    let groups = if is_large { &GROUPS[..] } else { &SMALL_GROUPS };
    let orders = read_orders(bits, if is_large { 3 } else { 2 })?;
    let mut is_sent = [true; CLASSES];
    if has_empty {
        is_sent[..count].fill_with(|| bits.flag());
    }
    let mut sent = [[0; 12]; CLASSES];
    for (number, _) in is_sent[..count].iter().enumerate().filter(|(_, is)| **is) {
        for (at, group) in groups.iter().enumerate() {
            let last = match adds_last && number > 0 {
                true => sent[number - 1][at],
                false => 0,
            };
            sent[number][at] = last + read_value(bits, orders[*group])?;
        }
    }
    for (filter, number) in luma.iter_mut().zip(numbers) {
        for (at, value) in filter[..12].iter_mut().enumerate() {
            let place = if is_large { at + 1 } else { SMALL[at] };
            *value += place.checked_sub(1).map_or(0, |at| sent[number][at]);
        }
        filter[12] = middle(&filter[..12])?;
    }
    Ok(luma)
}

/// Reads how the coefficients of each group are coded.
fn read_orders(bits: &mut BitReader, count: usize) -> Result<[u32; 3]> {
    let mut order = read_number(bits)? + 1;
    if order > 7 {
        return Err(Error::Invalid("a filter"));
    }
    let mut orders = [0; 3];
    for target in &mut orders[..count] {
        order += u32::from(bits.flag());
        *target = order;
    }
    Ok(orders)
}

fn read_size(bits: &mut BitReader, order: u32) -> Result<i32> {
    let mut zeros = 0;
    while !bits.flag() {
        zeros += 1;
        if zeros > 16 {
            return Err(Error::Invalid("a filter"));
        }
    }
    Ok((((1 << zeros) - 1) << order) + bits.take(zeros + order) as i32)
}

fn read_value(bits: &mut BitReader, order: u32) -> Result<i32> {
    let value = read_size(bits, order)?;
    let is_positive = value == 0 || bits.flag();
    Ok(if is_positive { value } else { -value })
}

/// What a picture needs for the filter.
pub struct Settings<'a> {
    pub luma: &'a Luma,
    /// Whether it is used for the luma of each largest block.
    pub is_used: &'a [bool],
    pub chroma: [Option<&'a Chroma>; 2],
    pub bits: u32,
    /// The largest block as a power of two.
    pub tree_log: u32,
    pub tiles: &'a [Tile],
    pub crosses_tiles: bool,
}

/// How many samples next to a block are used.
const MARGIN: usize = 3;
const STRIDE: usize = 128 + 2 * MARGIN;
type Samples = [u16; STRIDE * STRIDE];

/// Filters a picture.
pub fn filter<S: Sample>(picture: &mut Picture<S>, settings: &Settings) {
    let width = picture.planes[0].width;
    let size = 1 << settings.tree_log;
    let columns = width.div_ceil(size);
    let mut samples = Box::new([0; STRIDE * STRIDE]);
    for (number, plane) in picture.planes.iter_mut().enumerate() {
        let chroma = number.checked_sub(1).map(|number| settings.chroma[number]);
        if chroma == Some(None) {
            continue;
        }
        let shift = usize::from(number > 0);
        let source = plane.clone();
        for tile in settings.tiles {
            for y in (tile.y..tile.y + tile.height).step_by(size) {
                for x in (tile.x..tile.x + tile.width).step_by(size) {
                    let is_used = settings.is_used[y / size * columns + x / size];
                    if number == 0 && !is_used {
                        continue;
                    }
                    let right = (x + size).min(tile.x + tile.width);
                    let bottom = (y + size).min(tile.y + tile.height);
                    let crosses = settings.crosses_tiles;
                    // Samples over these edges are like a mirror. Others repeat the last ones.
                    let mirrors = match crosses {
                        true => [x == 0, false, y == 0, false],
                        false => [
                            x == tile.x,
                            right == tile.x + tile.width,
                            y == tile.y,
                            bottom == tile.y + tile.height,
                        ],
                    };
                    let bounds = Bounds {
                        tile: tile.shrink(shift),
                        x: x >> shift,
                        y: y >> shift,
                        width: (right - x) >> shift,
                        height: (bottom - y) >> shift,
                        mirrors,
                    };
                    bounds.fetch(&source, &mut samples);
                    match chroma.flatten() {
                        None => filter_luma(plane, &samples, &bounds, settings),
                        Some(filter) => {
                            filter_chroma(plane, &samples, &bounds, filter, settings.bits);
                        }
                    }
                }
            }
        }
    }
}

/// A block in a plane that is filtered at once.
struct Bounds {
    tile: Tile,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    /// For the edges on the left, on the right, at the top and at the bottom.
    mirrors: [bool; 4],
}

impl Bounds {
    /// Gets the samples of the block and around it.
    fn fetch<S: Sample>(&self, plane: &Plane<S>, samples: &mut Samples) {
        let [left, right, top, bottom] = self.mirrors;
        let (width, height) = (self.width as isize, self.height as isize);
        let tile = &self.tile;
        for (number, target) in samples
            .as_chunks_mut::<STRIDE>()
            .0
            .iter_mut()
            .take(self.height + 2 * MARGIN)
            .enumerate()
        {
            let row = number as isize - MARGIN as isize;
            // Rows over an edge that does not mirror repeat the samples of the tile on both sides.
            let (row, can_mirror) = match row {
                ..0 if top => (-row, true),
                row if row >= height && bottom => (2 * height - 2 - row, true),
                row => (row, (0..height).contains(&row)),
            };
            let limit = |start: usize, more: isize, tile_start: usize, size: usize| {
                let place = start as isize + more;
                place.clamp(tile_start as isize, (tile_start + size - 1) as isize) as usize
            };
            let y = limit(self.y, row, tile.y, tile.height);
            let source = &plane.samples[y * plane.width..][..plane.width];
            let place = |column: isize| match column {
                ..0 if left && can_mirror => -column,
                column if column >= width && right && can_mirror => 2 * width - 2 - column,
                column => column,
            };
            for (column, target) in target[..self.width + 2 * MARGIN].iter_mut().enumerate() {
                let column = place(column as isize - MARGIN as isize);
                *target = source[limit(self.x, column, tile.x, tile.width)].to_word();
            }
        }
    }
}

/// How the coefficients are used when the filter is turned or mirrored.
const TURNS: [[usize; 13]; 4] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    [9, 4, 10, 8, 1, 5, 11, 7, 3, 0, 2, 6, 12],
    [0, 3, 2, 1, 8, 7, 6, 5, 4, 9, 10, 11, 12],
    [9, 8, 10, 4, 3, 7, 11, 5, 1, 0, 2, 6, 12],
];

fn filter_luma<S: Sample>(
    plane: &mut Plane<S>,
    samples: &Samples,
    bounds: &Bounds,
    settings: &Settings,
) {
    /// The sample that belongs to each coefficient. The other one is on the opposite side.
    const PLACES: [usize; 12] = [
        3 * STRIDE,
        2 * STRIDE + 1,
        2 * STRIDE,
        2 * STRIDE - 1,
        STRIDE + 2,
        STRIDE + 1,
        STRIDE,
        STRIDE - 1,
        STRIDE - 2,
        3,
        2,
        1,
    ];
    let most = (1 << settings.bits) - 1;
    let classes = classify(samples, bounds, settings.bits);
    for row in 0..bounds.height {
        let target = &mut plane.samples[(bounds.y + row) * plane.width + bounds.x..];
        let classes = &classes[row / 4 * 32..];
        let places = target[..bounds.width].chunks_mut(4).zip(classes);
        for (column, (target, &(class, turn))) in places.enumerate() {
            let filter = &settings.luma[usize::from(class)];
            let filter = TURNS[usize::from(turn)].map(|place| filter[place]);
            let at = (row + MARGIN) * STRIDE + column * 4 + MARGIN;
            for (at, target) in (at..).zip(target) {
                let mut sum = filter[12] * i32::from(samples[at]) + WHOLE / 2;
                for (factor, place) in filter.iter().zip(PLACES) {
                    let pair = i32::from(samples[at + place]) + i32::from(samples[at - place]);
                    sum += factor * pair;
                }
                *target = S::from_word((sum >> 9).clamp(0, most) as u16);
            }
        }
    }
}

fn filter_chroma<S: Sample>(
    plane: &mut Plane<S>,
    samples: &Samples,
    bounds: &Bounds,
    filter: &Chroma,
    bits: u32,
) {
    const PLACES: [usize; 6] = [2 * STRIDE, STRIDE + 1, STRIDE, STRIDE - 1, 2, 1];
    let most = (1 << bits) - 1;
    for row in 0..bounds.height {
        let target = &mut plane.samples[(bounds.y + row) * plane.width + bounds.x..];
        let start = (row + MARGIN) * STRIDE + MARGIN;
        for (at, target) in (start..).zip(&mut target[..bounds.width]) {
            let mut sum = filter[6] * i32::from(samples[at]) + WHOLE / 2;
            for (factor, place) in filter.iter().zip(PLACES) {
                sum += factor * (i32::from(samples[at + place]) + i32::from(samples[at - place]));
            }
            *target = S::from_word((sum >> 9).clamp(0, most) as u16);
        }
    }
}

/// Finds the class of each 4x4 samples, and how the filter is turned for it. Rows have 32 of them.
fn classify(samples: &Samples, bounds: &Bounds, bits: u32) -> Box<[(u8, u8); 32 * 32]> {
    /// Pairs of 2x2 samples with those around.
    const COUNT: usize = 66;
    const ACTIVITY: [u8; 16] = [0, 1, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 4];
    /// The turn by the strongest direction and the other one.
    const TURN: [u8; 8] = [0, 1, 0, 2, 2, 3, 1, 3];
    // How much 2x2 samples change from left to right, from top to bottom and in both diagonals.
    let mut changes = Box::new([[0; 4]; COUNT * COUNT]);
    for row in 0..bounds.height / 2 + 2 {
        for column in 0..bounds.width / 2 + 2 {
            let at = (2 * row + 1) * STRIDE + 2 * column + 1;
            let mut sums = [0; 4];
            for at in [at, at + 1, at + STRIDE, at + STRIDE + 1] {
                let value = |at: usize| i32::from(samples[at]);
                let middle = 2 * value(at);
                for (sum, step) in sums.iter_mut().zip([1, STRIDE, STRIDE + 1, STRIDE - 1]) {
                    *sum += (middle - value(at - step) - value(at + step)).abs();
                }
            }
            changes[row * COUNT + column] = sums;
        }
    }
    let mut classes = Box::new([(0, 0); 32 * 32]);
    for row in 0..bounds.height / 4 {
        for column in 0..bounds.width / 4 {
            let mut sums = [0; 4];
            for row in 2 * row..2 * row + 4 {
                for changes in &changes[row * COUNT + 2 * column..][..4] {
                    sums = std::array::from_fn(|i| sums[i] + changes[i]);
                }
            }
            let [across, down, falling, rising] = sums;
            let activity = ((across + down) >> (bits - 2)).min(15);
            let straight = match down > across {
                true => (down, across, 1),
                false => (across, down, 3),
            };
            let diagonal = match falling > rising {
                true => (falling, rising, 0),
                false => (rising, falling, 2),
            };
            let is_diagonal = i64::from(diagonal.0) * i64::from(straight.1)
                > i64::from(straight.0) * i64::from(diagonal.1);
            let (main, other) = match is_diagonal {
                true => (diagonal, straight),
                false => (straight, diagonal),
            };
            let strength = match main {
                (most, least, _) if 2 * most > 9 * least => 2,
                (most, least, _) if most > 2 * least => 1,
                _ => 0,
            };
            let mut class = ACTIVITY[activity as usize];
            if strength > 0 {
                class += 5 * (((main.2 & 1) << 1) + strength) as u8;
            }
            let turn = TURN[main.2 * 2 + other.2 / 2];
            classes[row * 32 + column] = (class, turn);
        }
    }
    classes
}

/// Filters that a stream can use without sending them. The middle one follows from the others.
#[rustfmt::skip]
static KNOWN: [[i16; 12]; 64] = [
    [0, 2, 7, -12, -4, -11, -2, 31, -9, 6, -4, 30],
    [-26, 4, 17, 22, -7, 19, 40, 47, 49, -28, 35, 48],
    [-24, -8, 30, 64, -13, 18, 18, 27, 80, 0, 31, 19],
    [-4, -14, 44, 100, -7, 6, -4, 8, 90, 26, 26, -12],
    [-17, -9, 23, -3, -15, 20, 53, 48, 16, -25, 42, 66],
    [-12, -2, 1, -19, -5, 8, 66, 80, -2, -25, 20, 78],
    [2, 8, -23, -14, -3, -23, 64, 86, 35, -17, -4, 79],
    [12, 4, -39, -7, 1, -20, 78, 13, -8, 11, -42, 98],
    [0, 3, -4, 0, 2, -7, 6, 0, 0, 3, -8, 11],
    [4, -7, -25, -19, -9, 8, 86, 65, -14, -7, -7, 97],
    [3, 3, 2, -30, 6, -34, 43, 71, -10, 4, -23, 77],
    [12, -3, -34, -14, -5, -14, 88, 28, -12, 8, -34, 112],
    [-1, 6, 8, -29, 7, -27, 15, 60, -4, 6, -21, 39],
    [8, -1, -7, -22, 5, -41, 63, 40, -13, 7, -28, 105],
    [1, 3, -5, -1, 1, -10, 12, -1, 0, 3, -9, 19],
    [10, -1, -23, -14, -3, -27, 78, 24, -14, 8, -28, 102],
    [0, 0, -1, 0, 0, -1, 1, 0, 0, 0, 0, 1],
    [7, 3, -19, -7, 2, -27, 51, 8, -6, 7, -24, 64],
    [11, -10, -22, -22, -11, -12, 87, 49, -20, 4, -16, 108],
    [17, -2, -69, -4, -4, 22, 106, 31, -7, 13, -63, 121],
    [1, 4, -1, -7, 5, -26, 24, 0, 1, 3, -18, 51],
    [3, 5, -10, -2, 4, -17, 17, 1, -2, 6, -16, 27],
    [9, 2, -23, -5, 6, -45, 90, -22, 1, 7, -39, 121],
    [4, 5, -15, -2, 4, -22, 34, -2, -2, 7, -22, 48],
    [6, 8, -22, -3, 4, -32, 57, -3, -4, 11, -43, 102],
    [2, 5, -11, 1, 12, -46, 64, -32, 7, 4, -31, 85],
    [5, 5, -12, -8, 6, -48, 74, -13, -1, 7, -41, 129],
    [0, 1, -1, 0, 1, -3, 2, 0, 0, 1, -3, 4],
    [-1, 3, 16, -42, 6, -16, 2, 105, 6, 6, -31, 43],
    [7, 8, -27, -4, -4, -23, 46, 79, 64, -8, -13, 68],
    [-3, 12, -4, -34, 14, -6, -24, 179, 56, 2, -48, 15],
    [8, 0, -16, -25, -1, -29, 68, 84, 3, -3, -18, 94],
    [-3, -1, 22, -32, 2, -20, 5, 89, 0, 9, -18, 40],
    [14, 6, -51, 22, -10, -22, 36, 75, 106, -4, -11, 56],
    [1, 38, -59, 14, 8, -44, -18, 156, 80, -1, -42, 29],
    [-1, 2, 4, -9, 3, -13, 7, 17, -4, 2, -6, 17],
    [11, -2, -15, -36, 2, -32, 67, 89, -19, -1, -14, 103],
    [-1, 10, 3, -28, 7, -27, 7, 117, 34, 1, -35, 51],
    [3, 3, 4, -18, 6, -40, 36, 18, -8, 7, -25, 86],
    [-1, 3, 9, -18, 5, -26, 12, 37, -11, 3, -7, 32],
    [0, 17, -38, -9, -28, -17, 25, 48, 103, 2, 40, 69],
    [6, 4, -11, -20, 5, -32, 51, 77, 17, 0, -25, 84],
    [0, -5, 28, -24, -1, -22, 18, -9, 17, -1, -12, 107],
    [-10, -4, 17, -30, -29, 31, 40, 49, 44, -26, 67, 67],
    [-30, -12, 39, 15, -21, 32, 29, 26, 71, 20, 43, 28],
    [6, -7, -7, -34, -21, 15, 53, 60, 12, -26, 45, 89],
    [-1, -5, 59, -58, -8, -30, 2, 17, 34, -7, 25, 111],
    [7, 1, -7, -20, -9, -22, 48, 27, -4, -6, 0, 107],
    [-2, 22, 29, -70, -4, -28, 2, 19, 94, -40, 14, 110],
    [13, 0, -22, -27, -11, -15, 66, 44, -7, -5, -10, 121],
    [10, 6, -22, -14, -2, -33, 68, 15, -9, 5, -35, 135],
    [2, 11, 4, -32, -3, -20, 23, 18, 17, -1, -28, 88],
    [0, 3, -2, -1, 3, -16, 16, -3, 0, 2, -12, 35],
    [1, 6, -6, -3, 10, -51, 70, -31, 5, 6, -42, 125],
    [5, -7, 61, -71, -36, -6, -2, 15, 57, 18, 14, 108],
    [9, 1, 35, -70, -73, 28, 13, 1, 96, 40, 36, 80],
    [11, -7, 33, -72, -78, 48, 33, 37, 35, 7, 85, 76],
    [4, 15, 1, -26, -24, -19, 32, 29, -8, -6, 21, 125],
    [11, 8, 14, -57, -63, 21, 34, 51, 7, -3, 69, 89],
    [7, 16, -7, -31, -38, -5, 41, 44, -11, -10, 45, 109],
    [5, 16, 16, -46, -55, 3, 22, 32, 13, 0, 48, 107],
    [2, 10, -3, -14, -9, -28, 39, 15, -10, -5, -1, 123],
    [3, 11, 11, -27, -17, -24, 18, 22, 2, 4, 3, 100],
    [0, 1, 7, -9, 3, -20, 16, 3, -2, 0, -9, 61],
];

/// Which 16 of them each class can use.
#[rustfmt::skip]
static CHOICES: [[u8; 16]; 25] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 9, 19, 32, 41, 42, 44, 46, 63],
    [0, 1, 2, 4, 5, 6, 7, 9, 11, 16, 25, 27, 28, 31, 32, 47],
    [5, 7, 9, 11, 12, 14, 15, 16, 17, 18, 19, 21, 22, 27, 31, 35],
    [7, 8, 9, 11, 14, 15, 16, 17, 18, 19, 22, 23, 24, 25, 35, 36],
    [7, 8, 11, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 27],
    [1, 2, 3, 4, 6, 19, 29, 30, 33, 34, 37, 41, 42, 44, 47, 54],
    [1, 2, 3, 4, 6, 11, 28, 29, 30, 31, 32, 33, 34, 37, 47, 63],
    [0, 1, 4, 6, 10, 12, 13, 19, 28, 29, 31, 32, 34, 35, 36, 37],
    [6, 9, 10, 12, 13, 16, 19, 20, 28, 31, 35, 36, 37, 38, 39, 52],
    [7, 8, 10, 11, 12, 13, 19, 23, 25, 27, 28, 31, 35, 36, 38, 39],
    [1, 2, 3, 5, 29, 30, 33, 34, 40, 43, 44, 46, 54, 55, 59, 62],
    [1, 2, 3, 4, 29, 30, 31, 33, 34, 37, 40, 41, 43, 44, 59, 61],
    [0, 1, 3, 6, 19, 28, 29, 30, 31, 32, 33, 34, 37, 41, 44, 61],
    [1, 6, 10, 13, 19, 28, 29, 30, 32, 33, 34, 35, 37, 41, 48, 52],
    [0, 5, 6, 10, 19, 27, 28, 29, 32, 37, 38, 40, 41, 47, 49, 58],
    [1, 2, 3, 4, 11, 29, 33, 42, 43, 44, 45, 46, 48, 55, 56, 59],
    [0, 1, 2, 5, 7, 9, 29, 40, 43, 44, 45, 47, 48, 56, 59, 63],
    [0, 4, 5, 9, 14, 19, 26, 35, 36, 43, 45, 47, 48, 49, 50, 51],
    [9, 11, 12, 14, 16, 19, 20, 24, 26, 36, 38, 47, 49, 50, 51, 53],
    [7, 8, 13, 14, 20, 21, 24, 25, 26, 27, 35, 38, 47, 50, 52, 53],
    [1, 2, 4, 29, 33, 40, 41, 42, 43, 44, 45, 46, 54, 55, 56, 58],
    [2, 4, 32, 40, 42, 43, 44, 45, 46, 54, 55, 56, 58, 59, 60, 62],
    [0, 19, 42, 43, 45, 46, 48, 54, 55, 56, 57, 58, 59, 60, 61, 62],
    [8, 13, 36, 42, 45, 46, 51, 53, 54, 57, 58, 59, 60, 61, 62, 63],
    [8, 13, 20, 27, 36, 38, 42, 46, 52, 53, 56, 57, 59, 61, 62, 63],
];
