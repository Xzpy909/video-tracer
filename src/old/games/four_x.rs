//! 4X Movie. Whole pictures have a transform, and the others copy blocks that are split further
//! and further. Pixels have 15 or 16 bits.

use std::collections::BTreeMap;

use super::super::{Bytes, Canvas, Pixels};
use super::show;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;
use crate::scan::ZIGZAG;

/// How far a block moves, for each byte.
#[rustfmt::skip]
pub(super) const VECTORS: [(i8, i8); 256] = [
    (0, 0), (0, -1), (-1, 0), (1, 0), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1), (0, -2), (-2, 0),
    (2, 0), (0, 2), (-1, -2), (1, -2), (-2, -1), (2, -1), (-2, 1), (2, 1), (-1, 2), (1, 2),
    (-2, -2), (2, -2), (-2, 2), (2, 2), (0, -3), (-3, 0), (3, 0), (0, 3), (-1, -3), (1, -3),
    (-3, -1), (3, -1), (-3, 1), (3, 1), (-1, 3), (1, 3), (-2, -3), (2, -3), (-3, -2), (3, -2),
    (-3, 2), (3, 2), (-2, 3), (2, 3), (0, -4), (-4, 0), (4, 0), (0, 4), (-1, -4), (1, -4), (-4, -1),
    (4, -1), (4, 1), (-1, 4), (1, 4), (-3, -3), (-3, 3), (3, 3), (-2, -4), (-4, -2), (4, -2),
    (-4, 2), (-2, 4), (2, 4), (-3, -4), (3, -4), (4, -3), (-5, 0), (-4, 3), (-3, 4), (3, 4),
    (-1, -5), (-5, -1), (-5, 1), (-1, 5), (-2, -5), (2, -5), (5, -2), (5, 2), (-4, -4), (-4, 4),
    (-3, -5), (-5, -3), (-5, 3), (3, 5), (-6, 0), (0, 6), (-6, -1), (-6, 1), (1, 6), (2, -6),
    (-6, 2), (2, 6), (-5, -4), (5, 4), (4, 5), (-6, -3), (6, 3), (-7, 0), (-1, -7), (5, -5),
    (-7, 1), (-1, 7), (4, -6), (6, 4), (-2, -7), (-7, 2), (-3, -7), (7, -3), (3, 7), (6, -5),
    (0, -8), (-1, -8), (-7, -4), (-8, 1), (4, 7), (2, -8), (-2, 8), (6, 6), (-8, 3), (5, -7),
    (-5, 7), (8, -4), (0, -9), (-9, -1), (1, 9), (7, -6), (-7, 6), (-5, -8), (-5, 8), (-9, 3),
    (9, -4), (7, -7), (8, -6), (6, 8), (10, 1), (-10, 2), (9, -5), (10, -3), (-8, -7), (-10, -4),
    (6, -9), (-11, 0), (11, 1), (-11, -2), (-2, 11), (7, -9), (-7, 9), (10, 6), (-4, 11), (8, -9),
    (8, 9), (5, 11), (7, -10), (12, -3), (11, 6), (-9, -9), (8, 10), (5, 12), (-11, 7), (13, 2),
    (6, -12), (10, 9), (-11, 8), (-7, 12), (0, 14), (14, -2), (-9, 11), (-6, 13), (-14, -4),
    (-5, -14), (5, 14), (-15, -1), (-14, -6), (3, -15), (11, -11), (-7, 14), (-5, 15), (8, -14),
    (15, 6), (3, 16), (7, -15), (-16, 5), (0, 17), (-16, -6), (-10, 14), (-16, 7), (12, 13),
    (-16, 8), (-17, 6), (-18, 3), (-7, 17), (15, 11), (16, 10), (2, -19), (3, -19), (-11, -16),
    (-18, 8), (-19, -6), (2, -20), (-17, -11), (-10, -18), (8, 19), (-21, -1), (-20, 7), (-4, 21),
    (21, 5), (15, 16), (2, -22), (-10, -20), (-22, 5), (20, -11), (-7, -22), (-12, 20), (23, -5),
    (13, -20), (24, -2), (-15, 19), (-11, 22), (16, 19), (23, -10), (-18, -18), (-9, -24),
    (24, -10), (-3, 26), (-23, 13), (-18, -20), (17, 21), (-4, 27), (27, 6), (1, -28), (-11, 26),
    (-17, -23), (7, 28), (11, -27), (29, 5), (-23, -19), (-28, -11), (-21, 22), (-30, 7), (-17, 26),
    (-27, 16), (13, 29), (19, -26), (10, -31), (-14, -30), (20, -27), (-29, 18), (-16, -31),
    (-28, -22), (21, -30), (-25, 28), (26, -29), (25, -32), (-32, -32),
];

/// What the coefficients of whole pictures are multiplied with.
#[rustfmt::skip]
const WEIGHTS: [i32; 64] = [
    16, 15, 13, 19, 24, 31, 28, 17,
    17, 23, 25, 31, 36, 63, 45, 21,
    18, 24, 27, 37, 52, 59, 49, 20,
    16, 28, 34, 40, 60, 80, 51, 20,
    18, 31, 48, 66, 68, 86, 56, 21,
    19, 38, 56, 59, 64, 64, 48, 20,
    27, 48, 55, 55, 56, 51, 35, 15,
    20, 35, 34, 32, 31, 22, 15, 8,
];

/// The most pictures that can be there in parts at the same time.
const MOST_PARTS: usize = 100;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    version: Option<u16>,
    /// The last picture, and the one before.
    last: Option<[Vec<u16>; 2]>,
    /// Pictures that are still missing some parts.
    parts: BTreeMap<u32, Vec<u8>>,
    is_damaged: bool,
}

/// Half of the inverse transform.
fn transform_8(v: [i32; 8]) -> [i32; 8] {
    // All of these have 16 bits: `1 / cos(PI / 8)`, `sqrt(2)`, `2 * cos(PI / 8)` and so on.
    let multiply = |value: i32, factor: i32| value.wrapping_mul(factor) >> 16;
    let (sum_04, other_04) = (v[0] + v[4], v[0] - v[4]);
    let sum_26 = v[2] + v[6];
    let other_26 = multiply(v[2] - v[6], 92_682) - sum_26;
    let even = [
        sum_04 + sum_26,
        other_04 + other_26,
        other_04 - other_26,
        sum_04 - sum_26,
    ];
    let (sum_53, other_53) = (v[5] + v[3], v[5] - v[3]);
    let (sum_17, other_17) = (v[1] + v[7], v[1] - v[7]);
    let first = sum_17 + sum_53;
    let both = multiply(other_53 + other_17, 121_095);
    let second = multiply(other_53, -171_254) + both - first;
    let third = multiply(sum_17 - sum_53, 92_682) - second;
    let fourth = multiply(other_17, 70_936) - both + third;
    // The last one has the other sign.
    let odd = [first, second, third, -fourth];
    std::array::from_fn(|at| match at {
        0..4 => even[at] + odd[at],
        _ => even[7 - at] - odd[7 - at],
    })
}

/// The inverse transform.
fn transform(block: &[i16; 64]) -> [i32; 64] {
    let columns: [[i32; 8]; 8] =
        std::array::from_fn(|x| transform_8(std::array::from_fn(|y| block[8 * y + x].into())));
    let rows: [[i32; 8]; 8] =
        std::array::from_fn(|y| transform_8(std::array::from_fn(|x| columns[x][y])));
    std::array::from_fn(|at| i32::from((rows[at / 8][at % 8] >> 6) as i16))
}

/// A Huffman tree. Nodes below 257 are values: a number of zeros and a number of bits, as JPEG
/// has them. The last value ends the picture.
pub(super) struct Tree(pub Vec<[u16; 2]>);

impl Tree {
    pub const VALUES: u16 = 257;

    /// Reads how often each value comes.
    pub fn read(data: &[u8]) -> Result<(Tree, usize)> {
        let mut bytes = Bytes(data);
        let mut counts = [0u32; Tree::VALUES as usize];
        let mut first = bytes.byte()?;
        loop {
            let last = bytes.byte()?;
            for value in first..=last {
                counts[usize::from(value)] = bytes.byte()?.into();
            }
            first = bytes.byte()?;
            if first == 0 {
                break;
            }
        }
        counts[256] = 1;
        let mut left: Vec<(u32, u16)> = (counts.into_iter().zip(0..))
            .filter(|(count, _)| *count > 0)
            .collect();
        let mut nodes = Vec::new();
        while left.len() > 1 {
            left.sort_unstable_by(|a, b| b.cmp(a));
            let [Some(first), Some(second)] = [left.pop(), left.pop()] else {
                break;
            };
            left.push((first.0 + second.0, Tree::VALUES + nodes.len() as u16));
            nodes.push([first.1, second.1]);
        }
        Ok((Tree(nodes), data.len() - bytes.0.len()))
    }

    fn next(&self, bits: &mut BitReader) -> Result<u16> {
        // The last node is the root.
        let mut node = Tree::VALUES - 1 + self.0.len() as u16;
        while node >= Tree::VALUES {
            node = self.0[usize::from(node - Tree::VALUES)][bits.take(1) as usize];
        }
        bits.check()?;
        Ok(node)
    }
}

/// Reads a number as JPEG has it: if the first bit is 0, it is less than 0.
fn read_number(bits: &mut BitReader, count: u32) -> i32 {
    let value = bits.take(count) as i32;
    match count > 0 && value >> (count - 1) == 0 {
        true => value - (1 << count) + 1,
        false => value,
    }
}

/// Turns the bytes around in words of 32 bits.
fn swap(data: &[u8]) -> Vec<u8> {
    let words = data.as_chunks::<4>().0.iter();
    words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect()
}

/// A whole picture with a transform.
fn read_whole(data: &[u8], width: usize, pixels: &mut [u16]) -> Result<()> {
    let mut bytes = Bytes(data);
    let size = u32::from_le_bytes(bytes.array()?) as usize;
    let numbers = bytes.take(size)?;
    // The size of what follows, and the number of codes.
    bytes.take(8)?;
    let (codes, size) = Tree::read(bytes.0)?;
    let prefixes = bytes.0.get(size.next_multiple_of(4)..);
    let prefixes = swap(prefixes.ok_or(Error::UnexpectedEnd)?);
    let (mut prefixes, mut numbers) = (BitReader::new(&prefixes), BitReader::new(numbers));
    let mut last = 0i32;
    let rows = pixels.chunks_exact_mut(16 * width);
    for rows in rows {
        for x in (0..width).step_by(16) {
            let mut blocks = [[0; 64]; 6];
            for block in &mut blocks {
                let code = codes.next(&mut prefixes)?;
                if code >= 16 {
                    return Err(Error::Invalid("the code of a first coefficient"));
                }
                let value = read_number(&mut numbers, code.into());
                last = last.wrapping_add(value * WEIGHTS[0]);
                block[0] = last as i16;
                let mut at = 1;
                while at < 64 {
                    let code = codes.next(&mut prefixes)?;
                    let count = match code {
                        0 => break,
                        0xf0 => {
                            at += 16;
                            continue;
                        }
                        _ => u32::from(code & 15),
                    };
                    if code > 255 || count == 0 {
                        return Err(Error::Invalid("the code of a coefficient"));
                    }
                    at += usize::from(code >> 4);
                    let value = read_number(&mut numbers, count);
                    let place = ZIGZAG.get(at);
                    let place = place.ok_or(Error::Invalid("too many coefficients"))?;
                    let place = usize::from(*place);
                    block[place] = (value * WEIGHTS[place]) as i16;
                    at += 1;
                }
            }
            numbers.check()?;
            for block in &mut blocks[..4] {
                block[0] = block[0].wrapping_add(0x80 * 64);
            }
            let blocks = blocks.each_ref().map(transform);
            for (y, row) in rows.chunks_exact_mut(width).enumerate() {
                for (column, pixel) in row[x..x + 16].iter_mut().enumerate() {
                    let luma = blocks[column / 8 + y / 8 * 2][y % 8 * 8 + column % 8];
                    let [blue, red] = [4, 5].map(|block| blocks[block][y / 2 * 8 + column / 2]);
                    let green = luma - ((blue + red) >> 1);
                    let blue = (luma + 2 * blue) >> 3;
                    let red = ((luma + red) & 0xf8) << 8;
                    *pixel = (blue + ((green & 0xfc) << 3) + red) as u16;
                }
            }
        }
    }
    Ok(())
}

/// A whole picture where blocks of 16x16 pixels have two colors, and two between these.
fn read_simple(data: &[u8], width: usize, pixels: &mut [u16]) -> Result<()> {
    let mut bytes = Bytes(data);
    for rows in pixels.chunks_exact_mut(16 * width) {
        for x in (0..width).step_by(16) {
            let colors = [bytes.small_word()?, bytes.small_word()?];
            let between = |near: u16, far: u16| {
                let part = |shift: u32, mask: u16| {
                    (2 * (near >> shift & mask) + (far >> shift & mask)) / 3 * (1 << shift)
                };
                part(10, 63) | part(5, 31) | part(0, 31)
            };
            let [first, second] = colors;
            let colors = [
                first,
                second,
                between(first, second),
                between(second, first),
            ];
            let bits = u32::from_le_bytes(bytes.array()?);
            for (y, row) in rows.chunks_exact_mut(width).enumerate() {
                for (column, pixel) in row[x..x + 16].iter_mut().enumerate() {
                    let place = 2 * (column / 4) + 8 * (y / 4);
                    *pixel = colors[(bits >> place & 3) as usize];
                }
            }
        }
    }
    Ok(())
}

/// What a picture that changes the last one consists of.
struct Changes<'a> {
    is_new: bool,
    bits: BitReader<'a>,
    colors: Bytes<'a>,
    vectors: Bytes<'a>,
    width: usize,
}

/// What to do with a block.
#[derive(Clone, Copy)]
enum Kind {
    Move,
    /// Two halves, one below the other.
    SplitDown,
    /// Two halves next to each other.
    SplitAcross,
    Stay,
    /// Like the first one, and something is added to all pixels.
    MoveAndAdd,
    Fill,
    TwoPixels,
}

impl Changes<'_> {
    /// Reads a code. `down` and `across` say how often the block can still be split.
    fn kind(&mut self, down: u32, across: u32) -> Result<Kind> {
        use Kind::{Fill, Move, MoveAndAdd, SplitAcross, SplitDown, Stay, TwoPixels};
        // What is possible, with the shortest code first.
        let kinds: &[Kind] = match (self.is_new, down + across < 2, down, across) {
            (true, true, ..) => &[Move, Stay, MoveAndAdd, Fill, TwoPixels],
            (true, _, 1.., 1..) => &[Move, SplitDown, SplitAcross, Stay, MoveAndAdd, Fill],
            (true, _, 1.., _) => &[Move, SplitDown, Stay, MoveAndAdd, Fill],
            (true, ..) => &[Move, SplitAcross, Stay, MoveAndAdd, Fill],
            (_, true, ..) => &[Stay, Move, MoveAndAdd, Fill, TwoPixels],
            (_, _, 1.., 1..) => &[Stay, Move, SplitDown, SplitAcross, MoveAndAdd, Fill],
            (_, _, 1.., _) => &[Stay, Move, SplitDown, MoveAndAdd, Fill],
            _ => &[Stay, Move, SplitAcross, MoveAndAdd, Fill],
        };
        let bits = &mut self.bits;
        let mut number = 0;
        if self.is_new {
            while number + 1 < kinds.len() && bits.flag() {
                number += 1;
            }
        } else if bits.flag() {
            number = match kinds.len() {
                6 => 2 + bits.take(2) as usize,
                _ if bits.flag() => 3 + bits.take(1) as usize,
                _ => 2,
            };
        } else {
            number = bits.take(1) as usize;
        }
        bits.check()?;
        Ok(kinds[number])
    }

    /// Draws a block. `at` is the number of its first pixel.
    fn draw(
        &mut self,
        last: &[u16],
        now: &mut [u16],
        at: usize,
        (down, across): (u32, u32),
    ) -> Result<()> {
        let (rows, columns) = (1 << down, 1 << across);
        let (mut vector, mut add) = ((0i8, 0i8), 0);
        let kind = self.kind(down, across)?;
        match kind {
            Kind::SplitDown => {
                let size = (down - 1, across);
                self.draw(last, now, at, size)?;
                return self.draw(last, now, at + rows / 2 * self.width, size);
            }
            Kind::SplitAcross => {
                let size = (down, across - 1);
                self.draw(last, now, at, size)?;
                return self.draw(last, now, at + columns / 2, size);
            }
            Kind::TwoPixels => {
                let second = if across == 0 { self.width } else { 1 };
                now[at] = self.colors.small_word()?;
                now[at + second] = self.colors.small_word()?;
                return Ok(());
            }
            Kind::Fill => {
                let color = self.colors.small_word()?;
                let rows = now[at..].chunks_mut(self.width).take(rows);
                rows.for_each(|row| row[..columns].fill(color));
                return Ok(());
            }
            // This is what the picture before the last one has.
            Kind::Stay if self.is_new => return Ok(()),
            Kind::Stay => {}
            Kind::Move | Kind::MoveAndAdd => {
                let byte = self.vectors.byte()?;
                vector = match self.is_new {
                    true => VECTORS[usize::from(byte)],
                    false => ((byte & 15) as i8 - 8, (byte >> 4) as i8 - 8),
                };
                if let Kind::MoveAndAdd = kind {
                    add = self.colors.small_word()?;
                }
            }
        }
        let (x, y) = (isize::from(vector.0), isize::from(vector.1));
        let from = at.checked_add_signed(y * self.width as isize + x);
        let end = last.len() - (rows - 1) * self.width - columns;
        let from = from.filter(|from| *from <= end);
        let from = from.ok_or(Error::Invalid("a block from outside of the picture"))?;
        for row in (0..rows).map(|row| row * self.width) {
            let target = &mut now[at + row..][..columns];
            let source = &last[from + row..][..columns];
            if add == 0 {
                target.copy_from_slice(source);
                continue;
            }
            // Two pixels are one number for this, so the second one can get 1 more.
            for (target, source) in target.chunks_mut(2).zip(source.chunks(2)) {
                let mut carry = 0;
                for (target, source) in target.iter_mut().zip(source) {
                    let sum = u32::from(*source) + u32::from(add) + carry;
                    *target = sum as u16;
                    carry = sum >> 16;
                }
            }
        }
        Ok(())
    }
}

impl Decoder {
    /// Changes the picture before the last one. `data` starts after the name and the size.
    fn read_changes(
        data: &[u8],
        version: u16,
        width: usize,
        last: &mut [Vec<u16>; 2],
    ) -> Result<()> {
        let [last, now] = last;
        let is_new = version > 1;
        let (header, rest) = match is_new {
            true => data.split_at_checked(20),
            false => data.split_at_checked(4),
        }
        .ok_or(Error::UnexpectedEnd)?;
        let size = |at: usize, count: usize| {
            let bytes = header[at..at + count].iter().rev();
            bytes.fold(0, |size, byte| size << 8 | usize::from(*byte))
        };
        let (bits, colors) = match is_new {
            true => (size(8, 4), size(12, 4)),
            false => (size(0, 2), size(2, 2)),
        };
        let mut rest = Bytes(rest);
        let bits = swap(rest.take(bits)?);
        let mut changes = Changes {
            is_new,
            bits: BitReader::new(&bits),
            colors: Bytes(rest.take(colors)?),
            vectors: rest,
            width,
        };
        for y in (0..now.len() / width).step_by(8) {
            for x in (0..width).step_by(8) {
                changes.draw(last, now, y * width + x, (3, 3))?;
            }
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    /// Takes the version, as the header of the file has it.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let config = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        self.version = Some((u32::from_le_bytes(*config) >> 16) as u16);
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        let version = self.version.ok_or(Error::Missing("the version"))?;
        check_size(size.0, size.1)?;
        if !size.0.is_multiple_of(16) || !size.1.is_multiple_of(16) {
            return Err(Error::Invalid("the size of the picture"));
        }
        let (name, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let rest = rest.get(4..).ok_or(Error::UnexpectedEnd)?;
        let whole;
        let (name, rest) = match name {
            b"cfrm" if version > 1 => {
                // A part of a picture.
                let (header, part) = rest.split_first_chunk::<12>().ok_or(Error::UnexpectedEnd)?;
                let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
                let (number, size) = (word(4), word(8) as usize);
                if self.parts.len() == MOST_PARTS && !self.parts.contains_key(&number) {
                    self.parts.clear();
                }
                let parts = self.parts.entry(number).or_default();
                parts.extend(part);
                if parts.len() < size {
                    return Ok(());
                }
                whole = self.parts.remove(&number).unwrap_or_default();
                (b"pfrm", &whole[..])
            }
            // The number of the picture is in front, or the sizes in old versions.
            b"ifrm" => (name, rest.get(4..).ok_or(Error::UnexpectedEnd)?),
            b"pfrm" | b"pfr2" if version > 1 => {
                (b"pfrm", rest.get(4..).ok_or(Error::UnexpectedEnd)?)
            }
            b"pfrm" | b"pfr2" => (b"pfrm", rest),
            b"ifr2" => (name, rest),
            _ => return Err(Error::Invalid("the name of a chunk")),
        };
        let has_last = self.last.is_some();
        let pixels = size.0 * size.1;
        let last = self
            .last
            .get_or_insert_with(|| [vec![0; pixels], vec![0; pixels]]);
        let result = match name {
            b"ifrm" => read_whole(rest, size.0, &mut last[1]).map(|()| true),
            b"ifr2" => read_simple(rest, size.0, &mut last[1]).map(|()| true),
            _ => {
                let result = Decoder::read_changes(rest, version, size.0, last);
                match has_last {
                    true => result.map(|()| false),
                    false => result.and(Err(Error::Missing("the picture before"))),
                }
            }
        };
        last.swap(0, 1);
        let mut canvas = Canvas::new(size.0, size.1);
        let pairs = canvas.pixels.iter_mut().zip(&last[0]);
        // In old versions, red and blue have each other's place.
        let kind = if version > 2 {
            pairs.for_each(|(pixel, &new)| *pixel = new.into());
            Pixels::Bits16
        } else {
            pairs.for_each(|(pixel, &new)| {
                *pixel = (new << 10 & 0x7c00 | new & 0x3e0 | new >> 10 & 31).into();
            });
            Pixels::Bits15
        };
        let look = (kind, &[[0; 3]; 256]);
        show(
            &canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.last = None;
        self.parts.clear();
        self.is_damaged = false;
    }
}
