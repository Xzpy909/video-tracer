//! ClearVideo by Iterated Systems. Key frames are like JPEG. The other ones consist of tiles, which
//! are copies from the last picture with something added, and which can be split.

use super::clearvideo_tables::{
    CHANGE_COUNTS, CHANGES, FIRST_LENGTHS, FIRSTS, OTHER_LENGTHS, OTHERS, SPLIT_LENGTHS, SPLITS,
    VECTOR_COUNTS, VECTORS,
};
use super::*;
use crate::bits::BitReader;
use crate::picture::{ChromaFormat, Plane};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// What stands for values that have no code.
const OTHER: u16 = 0x1bff;
const OTHER_VECTOR: u16 = 0x13;
const OTHER_CHANGE: u16 = 1;

/// The codes for tiles of a size. The largest ones have nothing added, and the smallest ones are
/// not split. The largest ones in Cb and Cr take the vector from luma.
#[derive(Default)]
pub(super) struct Level {
    pub split: Option<Vlc>,
    pub vector: Option<Vlc>,
    pub change: Option<Vlc>,
}

pub(crate) struct ClearVideo {
    firsts: Vlc,
    others: Vlc,
    levels: [Vec<Level>; 3],
    tile: usize,
    /// Whether there are some numbers in front (`CLV1`).
    has_start: bool,
}

/// Gives each length the next code. Returns the bits, the length and the meaning.
pub(super) fn codes(
    lengths: impl IntoIterator<Item = i8>,
    values: impl IntoIterator<Item = u16>,
) -> Vec<(u32, u8, u16)> {
    let mut next = 0u64;
    let pairs = lengths.into_iter().zip(values);
    let codes = pairs.map(|(length, value)| {
        let size = length.unsigned_abs();
        let code = next >> (32 - size);
        next += 1 << (32 - size);
        (code as u32, length.max(0) as u8, value)
    });
    codes.filter(|code| code.1 > 0).collect()
}

/// The same from how many codes there are of each length. Takes the values from the front.
fn counted(counts: &[u16; 16], values: &mut &[u16]) -> Vec<(u32, u8, u16)> {
    let count = counts.iter().map(|&count| usize::from(count)).sum();
    let (own, rest) = values.split_at(count);
    *values = rest;
    let lengths = (counts.iter().zip(1i8..))
        .flat_map(|(&count, length)| std::iter::repeat_n(length, count.into()));
    codes(lengths, own.iter().copied())
}

pub(super) fn first_codes() -> Vec<(u32, u8, u16)> {
    codes(FIRST_LENGTHS, FIRSTS.map(u16::from))
}

pub(super) fn other_codes() -> Vec<(u32, u8, u16)> {
    codes(OTHER_LENGTHS, OTHERS)
}

/// The codes of a [`Level`] as lists.
#[derive(Default)]
pub(super) struct Lists {
    pub split: Option<Vec<(u32, u8, u16)>>,
    pub vector: Option<Vec<(u32, u8, u16)>>,
    pub change: Option<Vec<(u32, u8, u16)>>,
}

/// The lists for all sizes in each plane.
pub(super) fn lists() -> [Vec<Lists>; 3] {
    let changes = CHANGES.map(|change| change as u16);
    let (mut vectors, mut changes) = (&VECTORS[..], &changes[..]);
    let mut splits = SPLIT_LENGTHS.iter().zip(SPLITS).zip(&CHANGE_COUNTS);
    let mut counts = VECTOR_COUNTS.iter();
    [4, 3, 3].map(|count| {
        let mut change = None;
        let levels = (0..count).map(|level| {
            let mut lists = Lists {
                change: change.take(),
                ..Lists::default()
            };
            if level > 0 || count == 4 {
                lists.vector = Some(counted(counts.next().unwrap(), &mut vectors));
            }
            if level < count - 1 {
                let ((lengths, values), counts) = splits.next().unwrap();
                lists.split = Some(codes(*lengths, values.map(u16::from)));
                change = Some(counted(counts, &mut changes));
            }
            lists
        });
        levels.collect()
    })
}

impl Default for ClearVideo {
    fn default() -> ClearVideo {
        ClearVideo {
            firsts: Vlc::new(first_codes()),
            others: Vlc::new(other_codes()),
            levels: lists().map(|levels| {
                let levels = levels.into_iter().map(|lists| Level {
                    split: lists.split.map(Vlc::new),
                    vector: lists.vector.map(Vlc::new),
                    change: lists.change.map(Vlc::new),
                });
                levels.collect()
            }),
            tile: 16,
            has_start: false,
        }
    }
}

/// Transforms eight numbers.
fn transform(
    block: &mut [i16; 64],
    (start, step): (usize, usize),
    bias: i32,
    (shift, large, small): (u32, u32, u32),
) {
    let [a, b, c, d, e, f, g, h] = std::array::from_fn(|at| i32::from(block[start + at * step]));
    let round = (1 << small) >> 1;
    let mix = |x: i32, a: i32, y: i32, b: i32| (x * a + y * b + round) >> small;
    let (t0, t1) = (mix(2841, b, 565, h), mix(565, b, -2841, h));
    let (t2, t3) = (mix(1609, f, 2408, d), mix(2408, f, -1609, d));
    let (t4, t5) = (mix(1108, c, -2676, g), mix(2676, c, 1108, g));
    let sum = (a + e) * (1 << large) + bias;
    let difference = (a - e) * (1 << large) + bias;
    let turn = |value: i32| value.wrapping_mul(181).wrapping_add(128) >> 8;
    let even = [sum + t5, difference + t4, difference - t4, sum - t5];
    let odd = [
        t0 + t2,
        turn(t0 - t2 + t1 - t3),
        turn(t0 - t2 - t1 + t3),
        t1 + t3,
    ];
    for (at, (even, odd)) in even.into_iter().zip(odd).enumerate() {
        block[start + at * step] = ((even + odd) >> shift) as i16;
        block[start + (7 - at) * step] = ((even - odd) >> shift) as i16;
    }
}

/// A vector to the right and down.
pub(super) type Vector = [i16; 2];

/// Where a tile of a plane is, and its size.
#[derive(Clone, Copy)]
struct Tile {
    index: usize,
    x: usize,
    y: usize,
    size: usize,
}

/// Copies a tile of the last picture and adds something to it.
fn copy(
    tile: Tile,
    planes: &mut [Plane<u8>],
    last: &[Plane<u8>],
    vector: Vector,
    change: i16,
) -> Result<()> {
    let Tile { index, x, y, size } = tile;
    let (plane, last) = (&mut planes[index], &last[index]);
    let from = |at: usize, by: i16, most: usize| {
        let from = at.checked_add_signed(by.into());
        from.filter(|from| from.max(&at) + size <= most)
    };
    let left = from(x, vector[0], plane.width);
    let top = from(y, vector[1], plane.height);
    let (Some(left), Some(top)) = (left, top) else {
        return Err(Error::Invalid("a copy from outside the picture"));
    };
    for row in 0..size {
        let from = &last.samples[(top + row) * last.width + left..][..size];
        let to = &mut plane.samples[(y + row) * plane.width + x..][..size];
        for (to, &from) in to.iter_mut().zip(from) {
            *to = (i32::from(from) + i32::from(change)).clamp(0, 255) as u8;
        }
    }
    Ok(())
}

fn add(a: Vector, b: Vector) -> Vector {
    [a[0].wrapping_add(b[0]), a[1].wrapping_add(b[1])]
}

/// The vector that a tile most likely has. Takes those of the row until there, and of the row above.
pub(super) fn guess(
    before: &[Vector],
    above: &[Vector],
    (column, row): (usize, usize),
    (across, down): (usize, usize),
    tile: usize,
) -> Vector {
    let left = before.last().copied().unwrap_or_default();
    let guess = if row == 0 {
        left
    } else if column == 0 || column == across - 1 {
        above[column]
    } else {
        let (b, c) = (above[column], above[column + 1]);
        std::array::from_fn(|at| {
            let (low, high) = (left[at].min(b[at]), left[at].max(b[at]));
            low.max(high.min(c[at]))
        })
    };
    // It stays in the picture.
    let limit = |value: i16, at: usize, count: usize| {
        let least = -((at * tile) as i32);
        let most = ((count - at - 1) * tile) as i32;
        i32::from(value).max(least).min(most) as i16
    };
    [limit(guess[0], column, across), limit(guess[1], row, down)]
}

impl ClearVideo {
    /// Draws a tile and everything in it. Returns the vector that it has itself.
    fn draw_tile(
        &self,
        bits: &mut BitReader,
        level: usize,
        tile: Tile,
        planes: &mut [Plane<u8>],
        last: &[Plane<u8>],
        vector: Vector,
    ) -> Result<Vector> {
        let codes = &self.levels[tile.index][level];
        let split = match &codes.split {
            Some(codes) => codes.read(bits)?,
            None => 0,
        };
        let mut own = [0; 2];
        if let Some(codes) = &codes.vector {
            own = match codes.read(bits)? {
                OTHER_VECTOR => [bits.take_signed(8) as i16, bits.take_signed(8) as i16],
                code => code.to_le_bytes().map(|value| i16::from(value as i8)),
            };
        }
        let sum = add(vector, own);
        let change = match &codes.change {
            Some(codes) => match codes.read(bits)? {
                OTHER_CHANGE => bits.take_signed(16) as i16,
                change => change as i16,
            },
            None => 0,
        };
        if split == 0 {
            copy(tile, planes, last, sum, change)?;
            return Ok(own);
        }
        let size = tile.size / 2;
        for part in 0..4 {
            let part_of = Tile {
                x: tile.x + part / 2 * size,
                y: tile.y + part % 2 * size,
                size,
                ..tile
            };
            if split >> part & 1 == 1 {
                self.draw_tile(bits, level + 1, part_of, planes, last, vector)?;
            } else {
                copy(part_of, planes, last, sum, change)?;
            }
        }
        Ok(own)
    }

    /// Draws a picture that depends on the last one.
    fn draw_changes(&self, bits: &mut BitReader, planes: &mut [Plane<u8>]) -> Result<()> {
        let last = planes.to_vec();
        let tile = self.tile;
        let [across, down] = [planes[0].width, planes[0].height].map(|size| size.div_ceil(tile));
        let mut above: Vec<Vector> = vec![[0; 2]; across];
        for row in 0..down {
            let mut vectors: Vec<Vector> = Vec::with_capacity(across);
            for column in 0..across {
                if bits.left() == 0 {
                    return Err(Error::UnexpectedEnd);
                }
                let place = (column, row);
                let mut vector = guess(&vectors, &above, place, (across, down), tile);
                let is_copy = bits.flag();
                for index in 0..3 {
                    let size = if index == 0 { tile } else { tile / 2 };
                    let tile = Tile {
                        index,
                        x: column * size,
                        y: row * size,
                        size,
                    };
                    let used = if index == 0 {
                        vector
                    } else {
                        vector.map(|value| value / 2)
                    };
                    if is_copy {
                        copy(tile, planes, &last, used, 0)?;
                        continue;
                    }
                    let own = self.draw_tile(bits, 0, tile, planes, &last, used)?;
                    if index == 0 {
                        vector = add(vector, own);
                    }
                }
                vectors.push(vector);
            }
            above = vectors;
        }
        bits.check()
    }

    fn read_block(&self, bits: &mut BitReader, has_others: bool, scale: i32) -> Result<[i16; 64]> {
        let mut block = [0; 64];
        block[0] = self.firsts.read(bits)? as i16 - 63;
        let (mut at, mut is_last) = (1, !has_others);
        while !is_last {
            let (zeros, value);
            match self.others.read(bits)? {
                OTHER => {
                    is_last = bits.flag();
                    zeros = bits.take(6) as usize;
                    value = bits.take_signed(8);
                }
                code => {
                    is_last = code >> 12 == 1;
                    zeros = usize::from(code >> 4 & 0xff);
                    let size = i32::from(code & 15);
                    value = if bits.flag() { -size } else { size };
                }
            }
            at += zeros;
            let place = *ZIGZAG
                .get(at)
                .ok_or(Error::Invalid("too many coefficients"))?;
            let size = scale * (2 * value.abs() + 1) - i32::from(scale % 2 == 0);
            block[usize::from(place)] = (size * value.signum()) as i16;
            at += 1;
        }
        Ok(block)
    }

    fn draw_all(
        &self,
        bits: &mut BitReader,
        planes: &mut [Plane<u8>],
        (width, height): (usize, usize),
        scale: i32,
    ) -> Result<()> {
        // The first coefficients at the start of the row above, and to the left.
        let (mut above, mut left) = ([32i16; 3], [32i16; 4]);
        for y in 0..height.div_ceil(16) {
            for x in 0..width.div_ceil(16) {
                let flags: [bool; 6] = std::array::from_fn(|_| bits.flag());
                for (number, has_others) in flags.into_iter().enumerate() {
                    let index = number.saturating_sub(3);
                    let (x, y, is_first, place) = match number {
                        0..4 => (
                            16 * x + number % 2 * 8,
                            16 * y + number / 2 * 8,
                            x == 0 && number % 2 == 0,
                            number / 2,
                        ),
                        _ => (8 * x, 8 * y, x == 0, number - 2),
                    };
                    let mut block = self.read_block(bits, has_others, scale)?;
                    let before = if is_first {
                        &above[index]
                    } else {
                        &left[place]
                    };
                    block[0] = block[0].wrapping_add(*before);
                    if is_first {
                        above[index] = block[0];
                    }
                    left[place] = block[0];
                    block[0] = block[0].wrapping_mul(32);
                    (0..8).for_each(|row| transform(&mut block, (8 * row, 1), 128, (8, 11, 0)));
                    (0..8)
                        .for_each(|column| transform(&mut block, (column, 8), 0x2000, (14, 8, 3)));
                    let plane = &mut planes[index];
                    for (row, samples) in block.as_chunks::<8>().0.iter().enumerate() {
                        let to = &mut plane.samples[(y + row) * plane.width + x..][..8];
                        to.copy_from_slice(&samples.map(|sample| sample.clamp(0, 255) as u8));
                    }
                }
                bits.check()?;
            }
        }
        Ok(())
    }

    /// What comes after the numbers in front.
    fn start<'a>(&self, data: &'a [u8]) -> Result<Bytes<'a>> {
        let mut bytes = Bytes(data);
        if self.has_start {
            let count = usize::from(bytes.byte()?) + 1;
            bytes.take(8 * count)?;
        }
        Ok(bytes)
    }
}

impl Change for ClearVideo {
    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.has_start = fourcc.eq_ignore_ascii_case(b"CLV1");
    }

    /// Only the size of the tiles is known.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let tile = match config.len() {
            0 => 16,
            110 => u32::from_le_bytes(config[94..98].try_into().unwrap()),
            150 => u32::from_be_bytes(config[134..138].try_into().unwrap()),
            _ => return Err(Error::Unsupported("this configuration")),
        };
        // Tiles are split three times.
        if !tile.is_power_of_two() || !(16..=1024).contains(&tile) {
            return Err(Error::Unsupported("this size of the tiles"));
        }
        self.tile = tile as usize;
        Ok(())
    }

    /// Some packets only say that nothing changes.
    fn has_picture(&self, data: &[u8]) -> bool {
        let kind = self.start(data).ok().and_then(|bytes| bytes.0.first());
        kind.is_none_or(|kind| kind & 0x7f != 0x30)
    }

    fn start(&mut self, (width, height): (usize, usize)) -> Result<Picture<u8>> {
        let size = [width, height].map(|size| size.next_multiple_of(self.tile));
        Picture::new(size[0], size[1], ChromaFormat::Yuv420, 3, 0)
    }

    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        size: (usize, usize),
    ) -> Result<IsWhole> {
        let mut bytes = ClearVideo::start(self, data)?;
        let is_whole = bytes.byte()? & 2 != 0;
        let planes = &mut picture.planes;
        if is_whole {
            // The size of the packet.
            bytes.take(4)?;
            let scale = bytes.byte()?.into();
            self.draw_all(&mut BitReader::new(bytes.0), planes, size, scale)?;
        } else {
            self.draw_changes(&mut BitReader::new(bytes.0), planes)?;
        }
        // Vectors can reach what is behind the sides.
        for (index, plane) in planes.iter_mut().enumerate() {
            let shift = index.min(1);
            let (wide, high) = (size.0 >> shift, size.1 >> shift);
            for (y, row) in plane.samples.chunks_exact_mut(plane.width).enumerate() {
                row[if y < high { wide } else { 0 }..].fill(0x80);
            }
        }
        Ok(is_whole)
    }
}
