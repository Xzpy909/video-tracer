//! Bink, the videos of very many games. Blocks of 8x8 samples are copied from the last picture,
//! have one or two colors, runs of colors, or coefficients. What the blocks need is stored in
//! lists, one for each kind of number, and a row of blocks adds to these lists.
//!
//! Version b came long before the others. It changes one picture all the time, so blocks can also
//! be copied from a part that was already drawn.

#[cfg(test)]
mod random;
mod tables;

use std::array;
use std::sync::{Arc, OnceLock};

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::inflate::Bits;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use tables::{CODES, INTER, INTER_SEEDS, INTRA, INTRA_SEEDS, LENGTHS, PATHS, SCALES, SCAN, STEPS};

/// No code is longer.
const MOST_CODE_BITS: u32 = 7;

/// For each kind of tree, which leaf the next bits lead to and the length of its code.
type Leaves = [[(u8, u8); 1 << MOST_CODE_BITS]; 16];

fn leaves() -> &'static Leaves {
    static LEAVES: OnceLock<Box<Leaves>> = OnceLock::new();
    LEAVES.get_or_init(|| {
        let mut leaves = Box::new([[(0, 0); 1 << MOST_CODE_BITS]; 16]);
        for (leaves, (codes, lengths)) in leaves.iter_mut().zip(CODES.iter().zip(&LENGTHS)) {
            for (leaf, (&code, &length)) in codes.iter().zip(lengths).enumerate() {
                let places = leaves.iter_mut().skip(code.into());
                for place in places.step_by(1 << length) {
                    *place = (leaf as u8, length);
                }
            }
        }
        leaves
    })
}

/// Codes for the numbers from 0 to 15.
#[derive(Clone, Copy, Default)]
struct Tree {
    kind: usize,
    numbers: [u8; 16],
}

impl Tree {
    fn new(bits: &mut Bits) -> Result<Tree> {
        let kind = bits.number(4)?;
        let mut numbers = array::from_fn(|number| number as u8);
        if kind == 0 {
            return Ok(Tree { kind, numbers });
        }
        if bits.bit()? {
            // The first ones are stored, and the others follow in their order.
            let count = bits.number(3)? + 1;
            let mut is_used = [false; 16];
            for number in &mut numbers[..count] {
                *number = bits.number(4)? as u8;
                is_used[usize::from(*number)] = true;
            }
            let others = (0..16).filter(|&number| !is_used[usize::from(number)]);
            for (place, number) in numbers[count..].iter_mut().zip(others) {
                *place = number;
            }
        } else {
            // Short lists are merged into longer ones.
            for step in 0..=bits.number(2)? {
                let size = 1 << step;
                let old = numbers;
                for (new, old) in numbers.chunks_mut(2 * size).zip(old.chunks(2 * size)) {
                    let (mut first, mut second) = old.split_at(size);
                    for place in new {
                        let takes_second = match (first, second) {
                            ([], _) => true,
                            (_, []) => false,
                            _ => bits.bit()?,
                        };
                        let list = if takes_second {
                            &mut second
                        } else {
                            &mut first
                        };
                        *place = list[0];
                        *list = &list[1..];
                    }
                }
            }
        }
        Ok(Tree { kind, numbers })
    }

    #[inline(always)]
    fn read(&self, leaves: &Leaves, bits: &mut Bits) -> Result<u8> {
        let (leaf, length) = leaves[self.kind][bits.peek(MOST_CODE_BITS)];
        bits.number(length.into())?;
        Ok(self.numbers[usize::from(leaf)])
    }
}

/// The lists. Version b has no large blocks and no list with runs, and the later ones do not have
/// what comes after the runs.
const KINDS: usize = 0;
const LARGE_KINDS: usize = 1;
const COLORS: usize = 2;
const MASKS: usize = 3;
const LEFT: usize = 4;
const UP: usize = 5;
const INTRA_DC: usize = 6;
const INTER_DC: usize = 7;
const RUNS: usize = 8;
const INTRA_STEPS: usize = 9;
const INTER_STEPS: usize = 10;
const COUNTS: usize = 11;

/// The lists of version b in their order, with the size of a number and whether it has a sign.
const OLD_LISTS: [(usize, u32, bool); 10] = [
    (KINDS, 4, false),
    (COLORS, 8, false),
    (MASKS, 8, false),
    (LEFT, 5, true),
    (UP, 5, true),
    (INTRA_DC, 11, false),
    (INTER_DC, 11, true),
    (INTRA_STEPS, 4, false),
    (INTER_STEPS, 4, false),
    (COUNTS, 7, false),
];

/// A list of numbers that the next blocks take.
#[derive(Default)]
struct List {
    numbers: Vec<i16>,
    next: usize,
    /// How many bits tell how much is added.
    bits: u32,
    /// Nothing is added anymore.
    is_over: bool,
    tree: Tree,
}

impl List {
    #[inline(always)]
    fn next(&mut self) -> Result<i16> {
        let number = self.numbers.get(self.next);
        self.next += 1;
        number.copied().ok_or(Error::Invalid("too few numbers"))
    }

    /// Reads how many numbers are added now. There are only new ones after all others are used.
    fn start(&mut self, bits: &mut Bits) -> Result<usize> {
        if self.is_over || self.next < self.numbers.len() {
            return Ok(0);
        }
        self.numbers.clear();
        self.next = 0;
        let count = bits.number(self.bits)?;
        self.is_over = count == 0;
        Ok(count)
    }

    /// Adds `count` numbers. If a bit says so, they are all the same.
    fn add(
        &mut self,
        bits: &mut Bits,
        count: usize,
        mut read: impl FnMut(&mut Bits) -> Result<i16>,
    ) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        if bits.bit()? {
            let number = read(bits)?;
            self.numbers.resize(count, number);
            return Ok(());
        }
        for _ in 0..count {
            self.numbers.push(read(bits)?);
        }
        Ok(())
    }

    /// Adds kinds of blocks, where some codes repeat the last one.
    fn add_kinds(&mut self, leaves: &Leaves, bits: &mut Bits, change: usize) -> Result<()> {
        let mut count = self.start(bits)?;
        if count > 0 {
            count ^= change;
            self.is_over = count == 0;
        }
        if count == 0 {
            return Ok(());
        }
        if bits.bit()? {
            let kind = bits.number(4)? as i16;
            self.numbers.resize(count, kind);
            return Ok(());
        }
        let mut last = 0;
        while self.numbers.len() < count {
            let kind = self.tree.read(leaves, bits)?;
            let run = match kind {
                0..12 => {
                    last = kind.into();
                    1
                }
                _ => [4, 8, 12, 32][usize::from(kind) - 12],
            };
            if run > count - self.numbers.len() {
                return Err(Error::Invalid("too many blocks"));
            }
            self.numbers.resize(self.numbers.len() + run, last);
        }
        Ok(())
    }

    /// Adds first coefficients. Each one is stored as the difference to the one before.
    fn add_dc(&mut self, bits: &mut Bits, has_sign: bool) -> Result<()> {
        let count = self.start(bits)?;
        if count == 0 {
            return Ok(());
        }
        let mut number = match has_sign {
            true => signed(bits, 10)?,
            false => bits.number(11)? as i32,
        };
        self.numbers.push(number as i16);
        while self.numbers.len() < count {
            let size = bits.number(4)? as u32;
            for _ in 0..(count - self.numbers.len()).min(8) {
                number += signed(bits, size)?;
                let number = i16::try_from(number);
                let number = number.map_err(|_| Error::Invalid("a coefficient is too large"))?;
                self.numbers.push(number);
            }
        }
        Ok(())
    }
}

/// Reads a number that has a sign if it is not 0.
fn signed(bits: &mut Bits, size: u32) -> Result<i32> {
    let number = bits.number(size)? as i32;
    Ok(match number != 0 && bits.bit()? {
        true => -number,
        false => number,
    })
}

/// What a [`Places`] entry stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Empty,
    /// Four coefficients, and 16 more in groups of four after them.
    All,
    /// The 16 that are left.
    Rest,
    Four,
    One,
}

/// Coefficients that are still 0. Those with the same size are stored together, from the largest
/// to the smallest, so a bit for a whole group often says that none of them starts here.
struct Places {
    entries: [(u8, Group); 128],
    start: usize,
    end: usize,
}

impl Places {
    fn new(first: &[(u8, Group)]) -> Places {
        let mut entries = [(0, Group::Empty); 128];
        entries[64..][..first.len()].copy_from_slice(first);
        Places {
            entries,
            start: 64,
            end: 64 + first.len(),
        }
    }

    /// Calls `found` with the coefficients that start now, until it returns false.
    #[inline(always)]
    fn find(
        &mut self,
        bits: &mut Bits,
        mut found: impl FnMut(&mut Bits, usize) -> Result<bool>,
    ) -> Result<bool> {
        let mut at = self.start;
        while at < self.end {
            let (place, group) = self.entries[at];
            if group == Group::Empty || !bits.bit()? {
                at += 1;
                continue;
            }
            match group {
                Group::All => self.entries[at] = (place + 4, Group::Rest),
                Group::Rest => {
                    self.entries[at] = (place, Group::Four);
                    for number in 1..4 {
                        self.entries[self.end] = (place + 4 * number, Group::Four);
                        self.end += 1;
                    }
                    continue;
                }
                _ => {
                    self.entries[at].1 = Group::Empty;
                    at += 1;
                }
            }
            if group == Group::One {
                if !found(bits, place.into())? {
                    return Ok(false);
                }
                continue;
            }
            for place in place..place + 4 {
                if bits.bit()? {
                    self.start -= 1;
                    self.entries[self.start] = (place, Group::One);
                } else if !found(bits, place.into())? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Reads the coefficients after the first one, which `block` already has, and multiplies them.
/// Later versions have the step after them.
fn read_coefficients(
    bits: &mut Bits,
    block: &mut [i32; 64],
    factors: &[[i32; 64]; 16],
    step: Option<usize>,
) -> Result<()> {
    let mut places = Places::new(&[
        (4, Group::All),
        (24, Group::All),
        (44, Group::All),
        (1, Group::One),
        (2, Group::One),
        (3, Group::One),
    ]);
    let mut used = [0; 64];
    let mut count = 0;
    for size in (0..bits.number(4)? as u32).rev() {
        places.find(bits, |bits, place| {
            let value = (bits.number(size)? | 1 << size) as i32;
            block[usize::from(SCAN[place])] = if bits.bit()? { -value } else { value };
            used[count] = place;
            count += 1;
            Ok(true)
        })?;
    }
    let step = match step {
        Some(step) => step,
        None => bits.number(4)?,
    };
    let factors = factors.get(step).ok_or(Error::Invalid("the step"))?;
    for &place in [0].iter().chain(&used[..count]) {
        let value = &mut block[usize::from(SCAN[place])];
        *value = value.wrapping_mul(factors[place]) >> 11;
    }
    Ok(())
}

/// Reads what is added to a block without a transform. No more than `count` bits change it.
fn read_differences(bits: &mut Bits, mut count: i32) -> Result<[i32; 64]> {
    let mut block = [0i32; 64];
    let mut places = Places::new(&[
        (4, Group::All),
        (24, Group::All),
        (44, Group::All),
        (0, Group::Four),
    ]);
    let mut used = [0; 64];
    let mut used_count = 0;
    for size in (0..=bits.number(3)?).rev() {
        let part = 1 << size;
        for &place in &used[..used_count] {
            if bits.bit()? {
                let value: &mut i32 = &mut block[place];
                *value += if *value < 0 { -part } else { part };
                count -= 1;
                if count < 0 {
                    return Ok(block);
                }
            }
        }
        let goes_on = places.find(bits, |bits, place| {
            let place = usize::from(SCAN[place]);
            block[place] = if bits.bit()? { -part } else { part };
            used[used_count] = place;
            used_count += 1;
            count -= 1;
            Ok(count >= 0)
        })?;
        if !goes_on {
            break;
        }
    }
    Ok(block)
}

/// The transform for one row or column.
#[inline(always)]
fn transform_line(line: [i32; 8]) -> [i32; 8] {
    let scale = |factor: i32, value: i32| factor.wrapping_mul(value) >> 11;
    let sum = line[0] + line[4];
    let difference = line[0] - line[4];
    let middle = line[2] + line[6];
    let turned = scale(2896, line[2] - line[6]) - middle;
    let [a, b] = [line[5] + line[3], line[5] - line[3]];
    let [c, d] = [line[1] + line[7], line[1] - line[7]];
    let first = a + c;
    let both = scale(3784, b + d);
    let second = scale(-5352, b) - first + both;
    let third = scale(2896, c - a) - second;
    let fourth = scale(2217, d) + third - both;
    [
        sum + middle + first,
        difference + turned + second,
        difference - turned + third,
        sum - middle - fourth,
        sum - middle + fourth,
        difference - turned - third,
        difference + turned - second,
        sum + middle - first,
    ]
}

fn transform(block: &[i32; 64]) -> [i32; 64] {
    let mut columns = [[0; 8]; 8];
    for (x, column) in columns.iter_mut().enumerate() {
        *column = transform_line(array::from_fn(|y| block[8 * y + x]));
    }
    let mut output = [0; 64];
    for (y, row) in output.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let line = transform_line(array::from_fn(|x| columns[x][y]));
        *row = line.map(|value| (value + 127) >> 8);
    }
    output
}

/// The factors of version b: for blocks with coefficients only, and for those that are predicted.
fn old_factors() -> &'static [[[i32; 64]; 16]; 2] {
    static FACTORS: OnceLock<Box<[[[i32; 64]; 16]; 2]>> = OnceLock::new();
    FACTORS.get_or_init(|| {
        let factors = [&INTRA_SEEDS, &INTER_SEEDS].map(|seeds| {
            STEPS.map(|(number, parts)| {
                SCAN.map(|place| {
                    let place = usize::from(place);
                    let factor = u64::from(seeds[place]) * u64::from(SCALES[place]);
                    (factor * u64::from(number) / (u64::from(parts) << 18)) as i32
                })
            })
        });
        Box::new(factors)
    })
}

/// How the samples of a block are found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// It stays as it is.
    Same,
    Moved,
    /// Colors along a path through the block, each for one pixel or for several.
    Runs,
    /// Moved, and with differences for single samples.
    Changed,
    Intra,
    Fill,
    /// Moved, and with coefficients for the difference.
    Inter,
    /// Two colors.
    Mask,
    Raw,
}

const KINDS_OF_BLOCKS: [Option<Kind>; 10] = [
    Some(Kind::Same),
    None,
    Some(Kind::Moved),
    Some(Kind::Runs),
    Some(Kind::Changed),
    Some(Kind::Intra),
    Some(Kind::Fill),
    Some(Kind::Inter),
    Some(Kind::Mask),
    Some(Kind::Raw),
];

const OLD_KINDS_OF_BLOCKS: [Kind; 9] = [
    Kind::Same,
    Kind::Runs,
    Kind::Intra,
    Kind::Changed,
    Kind::Inter,
    Kind::Fill,
    Kind::Mask,
    Kind::Moved,
    Kind::Raw,
];

/// Stands for a block of 16x16 pixels, where each sample is shown as four.
const LARGE: i16 = 1;

/// Draws one plane.
struct Drawing<'a, 'b> {
    version: u8,
    bits: &'a mut Bits<'b>,
    plane: &'a mut Plane<u8>,
    /// The last picture. In version b it is the one that changes.
    last: Option<&'a Plane<u8>>,
    /// Size in blocks.
    size: (usize, usize),
    lists: [List; 12],
    /// For the first picture in version b.
    is_first: bool,
    /// Whether anything of the last picture is used.
    needs_last: bool,
}

impl Drawing<'_, '_> {
    /// `width` is that of the plane without what fills up the last block.
    fn start(&mut self, width: usize) -> Result<()> {
        let bits = &mut *self.bits;
        if self.version == b'b' {
            self.lists.iter_mut().for_each(|list| list.bits = 13);
            return Ok(());
        }
        let blocks = self.size.0;
        let rounded = width.max(8).next_multiple_of(8);
        let most = [
            (KINDS, rounded / 8),
            (LARGE_KINDS, rounded / 16),
            (COLORS, 64 * blocks),
            (MASKS, 8 * blocks),
            (LEFT, rounded / 8),
            (UP, rounded / 8),
            (INTRA_DC, rounded / 8),
            (INTER_DC, rounded / 8),
            (RUNS, 48 * blocks),
        ];
        for (list, most) in most {
            self.lists[list].bits = (most + 511).ilog2() + 1;
        }
        for list in [KINDS, LARGE_KINDS] {
            self.lists[list].tree = Tree::new(bits)?;
        }
        Ok(())
    }

    fn draw(&mut self, width: usize) -> Result<()> {
        self.start(width)?;
        if self.version == b'b' {
            for y in 0..self.size.1 {
                self.read_old_lists()?;
                for x in 0..self.size.0 {
                    let kind = usize::try_from(self.lists[KINDS].next()?).ok();
                    let kind = kind.and_then(|kind| OLD_KINDS_OF_BLOCKS.get(kind));
                    let kind = *kind.ok_or(Error::Invalid("the kind of block"))?;
                    self.block((8 * x, 8 * y), kind, 1)?;
                }
            }
            return Ok(());
        }

        // One tree for each upper half of the last color, and one for the lower half.
        let mut upper = [Tree::default(); 16];
        for tree in &mut upper {
            *tree = Tree::new(self.bits)?;
        }
        for list in [COLORS, MASKS, LEFT, UP, RUNS] {
            self.lists[list].tree = Tree::new(self.bits)?;
        }
        let mut last_upper = 0;
        for y in 0..self.size.1 {
            self.read_lists(&upper, &mut last_upper)?;
            let mut x = 0;
            while x < self.size.0 {
                let mut kind = self.lists[KINDS].next()?;
                let scale = if kind == LARGE { 2 } else { 1 };
                if kind == LARGE {
                    if x % 2 + y % 2 > 0 {
                        // The lower half of a block that was already drawn.
                        x += 2;
                        continue;
                    }
                    kind = self.lists[LARGE_KINDS].next()?;
                }
                let kind = usize::try_from(kind).ok();
                let kind = kind.and_then(|kind| *KINDS_OF_BLOCKS.get(kind)?);
                let kind = kind.ok_or(Error::Invalid("the kind of block"))?;
                let can_be_large = matches!(
                    kind,
                    Kind::Runs | Kind::Intra | Kind::Fill | Kind::Mask | Kind::Raw
                );
                if scale > 1 && !can_be_large {
                    return Err(Error::Invalid("the kind of block"));
                }
                self.block((8 * x, 8 * y), kind, scale)?;
                x += scale;
            }
        }
        Ok(())
    }

    fn read_old_lists(&mut self) -> Result<()> {
        for (list, size, has_sign) in OLD_LISTS {
            let list = &mut self.lists[list];
            let least = if has_sign { 1 << (size - 1) } else { 0 };
            for _ in 0..list.start(self.bits)? {
                let number = self.bits.number(size)? as i16;
                list.numbers.push(number - least);
            }
        }
        Ok(())
    }

    /// Reads what the next row of blocks needs.
    fn read_lists(&mut self, upper: &[Tree; 16], last_upper: &mut u8) -> Result<()> {
        let bits = &mut *self.bits;
        let leaves = leaves();
        let change = if self.version == b'k' { 0xbb } else { 0 };
        for list in [KINDS, LARGE_KINDS] {
            self.lists[list].add_kinds(leaves, bits, change)?;
        }

        let list = &mut self.lists[COLORS];
        let tree = list.tree;
        let has_sign = self.version < b'i';
        let count = list.start(bits)?;
        list.add(bits, count, |bits| {
            *last_upper = upper[usize::from(*last_upper)].read(leaves, bits)?;
            let color = i16::from(*last_upper << 4 | tree.read(leaves, bits)?);
            Ok(match color {
                _ if !has_sign => color,
                0..128 => 128 + color,
                _ => 256 - color,
            })
        })?;

        let list = &mut self.lists[MASKS];
        for _ in 0..list.start(bits)? {
            let low = list.tree.read(leaves, bits)?;
            let mask = low | list.tree.read(leaves, bits)? << 4;
            list.numbers.push(mask.into());
        }

        for list in [LEFT, UP] {
            let list = &mut self.lists[list];
            let tree = list.tree;
            let count = list.start(bits)?;
            let is_same = count > 0 && bits.bit()?;
            for _ in 0..if is_same { 1 } else { count } {
                let size = match is_same {
                    true => bits.number(4)? as i16,
                    false => tree.read(leaves, bits)?.into(),
                };
                let is_negative = size > 0 && bits.bit()?;
                list.numbers.push(if is_negative { -size } else { size });
            }
            if is_same {
                list.numbers.resize(count, list.numbers[0]);
            }
        }

        self.lists[INTRA_DC].add_dc(bits, false)?;
        self.lists[INTER_DC].add_dc(bits, true)?;

        let list = &mut self.lists[RUNS];
        let count = list.start(bits)?;
        if count > 0 && bits.bit()? {
            let run = bits.number(4)? as i16;
            list.numbers.resize(count, run);
        } else {
            for _ in 0..count {
                list.numbers.push(list.tree.read(leaves, bits)?.into());
            }
        }
        Ok(())
    }

    fn color(&mut self) -> Result<u8> {
        Ok(self.lists[COLORS].next()? as u8)
    }

    /// Returns a block of the last picture that is somewhere else.
    fn moved(&mut self, (x, y): (usize, usize)) -> Result<[u8; 64]> {
        let left = self.lists[LEFT].next()?;
        let mut up = self.lists[UP].next()?;
        if self.is_first {
            up -= 15;
        } else {
            self.needs_last = true;
        }
        let end = [8 * (self.size.0 - 1), 8 * (self.size.1 - 1)];
        let place = [
            x.checked_add_signed(left.into()).filter(|&x| x <= end[0]),
            y.checked_add_signed(up.into()).filter(|&y| y <= end[1]),
        ];
        let plane = self.last.unwrap_or(self.plane);
        match place {
            [Some(x), Some(y)] => Ok(block_at(plane, (x, y))),
            _ if self.version == b'b' => Ok(block_at(plane, (x, y))),
            _ => Err(Error::Invalid("a vector leads out of the picture")),
        }
    }

    fn coefficients(&mut self, is_intra: bool) -> Result<[i32; 64]> {
        let (dc, steps) = match is_intra {
            true => (INTRA_DC, INTRA_STEPS),
            false => (INTER_DC, INTER_STEPS),
        };
        let mut block = [0; 64];
        block[0] = self.lists[dc].next()?.into();
        let (factors, step) = if self.version == b'b' {
            let step = self.lists[steps].next()? as usize;
            (&old_factors()[usize::from(!is_intra)], Some(step))
        } else {
            (if is_intra { &INTRA } else { &INTER }, None)
        };
        read_coefficients(self.bits, &mut block, factors, step)?;
        Ok(transform(&block))
    }

    /// Reads colors along a path.
    fn runs(&mut self) -> Result<[u8; 64]> {
        let path = &PATHS[self.bits.number(4)?];
        let mut block = [0; 64];
        let mut done = 0;
        while done < 63 {
            let (run, has_one_color) = if self.version == b'b' {
                let has_one_color = self.bits.bit()?;
                (self.bits.number(tables::run_bits(done))?, has_one_color)
            } else {
                (self.lists[RUNS].next()? as usize, self.bits.bit()?)
            };
            let places = path.get(done..=done + run);
            let places = places.ok_or(Error::Invalid("a run is too long"))?;
            done += places.len();
            let mut color = 0;
            for (index, &place) in places.iter().enumerate() {
                if index == 0 || !has_one_color {
                    color = self.color()?;
                }
                block[usize::from(place)] = color;
            }
        }
        if done == 63 {
            block[usize::from(path[63])] = self.color()?;
        }
        Ok(block)
    }

    #[inline(always)]
    fn block(&mut self, place: (usize, usize), kind: Kind, scale: usize) -> Result<()> {
        let block = match kind {
            // The picture starts as a copy of the last one.
            Kind::Same => {
                self.needs_last = true;
                return Ok(());
            }
            Kind::Moved => self.moved(place)?,
            Kind::Runs => self.runs()?,
            Kind::Changed => {
                let moved = self.moved(place)?;
                let count = match self.version {
                    b'b' => self.lists[COUNTS].next()?.into(),
                    _ => self.bits.number(7)? as i32,
                };
                add(moved, &read_differences(self.bits, count)?)
            }
            Kind::Intra => self.coefficients(true)?.map(|sample| sample as u8),
            Kind::Fill => [self.color()?; 64],
            Kind::Inter => add(self.moved(place)?, &self.coefficients(false)?),
            Kind::Mask => {
                let colors = [self.color()?, self.color()?];
                let mut block = [0; 64];
                for row in block.as_chunks_mut::<8>().0 {
                    let mask = self.lists[MASKS].next()?;
                    *row = array::from_fn(|x| colors[usize::from(mask >> x & 1 == 1)]);
                }
                block
            }
            Kind::Raw => {
                let mut block = [0; 64];
                for sample in &mut block {
                    *sample = self.color()?;
                }
                block
            }
        };
        let (x, y) = place;
        let rows = self.plane.samples.chunks_exact_mut(self.plane.width);
        for (index, row) in rows.skip(y).take(8 * scale).enumerate() {
            let samples = &block[index / scale * 8..][..8];
            let row = &mut row[x..][..8 * scale];
            if scale == 1 {
                row.copy_from_slice(samples);
                continue;
            }
            for (pair, &sample) in row.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                *pair = [sample; 2];
            }
        }
        Ok(())
    }
}

fn block_at(plane: &Plane<u8>, (x, y): (usize, usize)) -> [u8; 64] {
    let mut block = [0; 64];
    let rows = plane.samples[y * plane.width..].chunks_exact(plane.width);
    for (row, samples) in block.as_chunks_mut::<8>().0.iter_mut().zip(rows) {
        row.copy_from_slice(&samples[x..][..8]);
    }
    block
}

fn add(mut block: [u8; 64], differences: &[i32; 64]) -> [u8; 64] {
    for (sample, &difference) in block.iter_mut().zip(differences) {
        *sample = sample.wrapping_add(difference as u8);
    }
    block
}

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// The letter at the end of the name.
    version: u8,
    has_alpha: bool,
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            version: b'i',
            has_alpha: false,
            last: None,
            is_damaged: false,
        }
    }
}

impl Decoder {
    /// Draws the planes, and returns whether any of them needs the last picture.
    fn draw(
        &self,
        data: &[u8],
        (width, height): (usize, usize),
        picture: &mut Picture<u8>,
        needs_last: &mut bool,
    ) -> Result<()> {
        if self.version == b'b' && self.has_alpha {
            return Err(Error::Unsupported("version b with transparency"));
        }
        let bits = &mut Bits::new(data);
        // Before the planes there can be a number that tells where the next one starts.
        let has_start = self.version >= b'i';
        let order: &[usize] = match (self.has_alpha, self.version >= b'h') {
            (true, true) => &[3, 0, 2, 1],
            (true, false) => &[3, 0, 1, 2],
            (false, true) => &[0, 2, 1],
            (false, false) => &[0, 1, 2],
        };
        for &index in order {
            if has_start && matches!(index, 0 | 3) {
                bits.number(16)?;
                bits.number(16)?;
            }
            let shift = usize::from(matches!(index, 1 | 2));
            let plane = &mut picture.planes[index];
            if self.version == b'k' && bits.bit()? {
                let sample = bits.number(8)? as u8;
                plane.samples.fill(sample);
            } else {
                let last = self.last.as_ref().filter(|_| self.version != b'b');
                let mut drawing = Drawing {
                    version: self.version,
                    bits: &mut *bits,
                    plane,
                    last: last.map(|last| &last.planes[index]),
                    size: (width.div_ceil(8 << shift), height.div_ceil(8 << shift)),
                    lists: Default::default(),
                    is_first: self.version == b'b' && self.last.is_none(),
                    needs_last: false,
                };
                let result = drawing.draw(width >> shift);
                *needs_last |= drawing.needs_last;
                result?;
            }
            // Each plane starts with a new number of 32 bits.
            let gap = (bits.left() % 32 + 32 - 8 * data.len() % 32) % 32;
            for _ in 0..gap.min(bits.left()) {
                bits.bit()?;
            }
            if bits.left() == 0 {
                break;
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

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        if let [b'B', b'I', b'K', version] = fourcc.map(|byte| byte.to_ascii_uppercase()) {
            self.version = version.to_ascii_lowercase();
        }
    }

    /// Takes the flags in the header of a file.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let flags = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        self.has_alpha = u32::from_le_bytes(*flags) & 1 << 20 > 0;
        self.reset();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        let mut picture = match &self.last {
            Some(last) => Picture::clone(last),
            None => {
                let [width, height] = [width, height].map(|size| size.next_multiple_of(32));
                let planes = if self.has_alpha { 4 } else { 3 };
                Picture::new(width, height, ChromaFormat::Yuv420, planes, 0)?
            }
        };
        let mut needs_last = false;
        let result = self.draw(data, (width, height), &mut picture, &mut needs_last);
        let is_key = !needs_last;
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let picture = Arc::new(picture);
        self.last = Some(Arc::clone(&picture));
        let mut info = FrameInfo::new(width, height, timestamp);
        info.color.full_range = Some(self.version == b'k');
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        output.show(Frame {
            samples: Samples::Bytes(picture),
            info,
        });
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.is_damaged = false;
    }
}

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}
