//! Which blocks are coded, and what they are predicted from.

use std::ops::Range;

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::ChromaFormat;
use crate::vlc::Vlc;

use super::headers::{Codes, Info};
use super::vp4;

/// Where the blocks of 4x4 are that belong together, in their order in the stream.
const HILBERT: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (1, 1),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 3),
    (1, 2),
    (2, 2),
    (2, 3),
    (3, 3),
    (3, 2),
    (3, 1),
    (2, 1),
    (2, 0),
    (3, 0),
];

/// The order of the blocks of one plane. Rows are counted from the bottom.
#[derive(Debug)]
pub struct PlaneLayout {
    /// The number of blocks in each direction.
    pub width: usize,
    pub height: usize,
    /// The blocks in the order of the stream.
    pub order: Vec<u32>,
    /// Which part of `order` each superblock has. These are up to 4x4 blocks.
    pub superblocks: Vec<Range<usize>>,
}

impl PlaneLayout {
    fn new(width: usize, height: usize) -> PlaneLayout {
        let mut order = Vec::with_capacity(width * height);
        let mut superblocks = Vec::new();
        for top in (0..height).step_by(4) {
            for left in (0..width).step_by(4) {
                let start = order.len();
                let places = HILBERT.iter().map(|&(x, y)| (left + x, top + y));
                let inside = places.filter(|&(x, y)| x < width && y < height);
                order.extend(inside.map(|(x, y)| (y * width + x) as u32));
                superblocks.push(start..order.len());
            }
        }
        PlaneLayout {
            width,
            height,
            order,
            superblocks,
        }
    }
}

/// The order of everything in a picture.
#[derive(Debug)]
pub struct Layout {
    chroma: ChromaFormat,
    pub is_vp3: bool,
    pub is_vp4: bool,
    pub planes: [PlaneLayout; 3],
    /// Where the macroblocks are, in their order in the stream.
    pub macroblocks: Vec<(usize, usize)>,
    /// The same for blocks of chroma with this size. Only VP4 has them.
    pub chroma_macroblocks: Vec<(usize, usize)>,
}

/// Puts macroblocks in the order of the stream.
fn macroblocks(width: usize, height: usize) -> Vec<(usize, usize)> {
    let mut macroblocks = Vec::with_capacity(width * height);
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let places = [(x, y), (x, y + 1), (x + 1, y + 1), (x + 1, y)];
            macroblocks.extend(places.iter().filter(|&&(x, y)| x < width && y < height));
        }
    }
    macroblocks
}

impl Layout {
    pub fn new(info: &Info) -> Layout {
        let (width, height) = (info.coded_width / 16, info.coded_height / 16);
        let planes = [0, 1, 2].map(|plane| {
            let (x, y) = info.chroma.shifts(plane);
            PlaneLayout::new((2 * width) >> x, (2 * height) >> y)
        });
        Layout {
            chroma: info.chroma,
            is_vp3: info.is_vp3,
            is_vp4: info.is_vp4,
            planes,
            macroblocks: macroblocks(width, height),
            chroma_macroblocks: match info.is_vp4 {
                true => macroblocks(width.div_ceil(2), height.div_ceil(2)),
                false => Vec::new(),
            },
        }
    }
}

/// What a block is predicted from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reference {
    /// It is not coded, and stays as it was in the last picture.
    #[default]
    Copy,
    /// Nothing.
    None,
    /// The last picture.
    Last,
    /// The last key frame.
    Golden,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Block {
    pub reference: Reference,
    /// Which of the qualities of the picture it has.
    pub quality: u8,
    /// The first coefficient.
    pub dc: i16,
    /// Where to look in the other picture, in halves of samples.
    pub vector: [i8; 2],
}

/// All blocks of a plane.
#[derive(Debug, Default)]
pub struct PlaneBlocks {
    pub blocks: Vec<Block>,
    /// Those that are coded, in the order of the stream.
    pub coded: Vec<u32>,
}

/// Bits that are stored as the lengths of runs of the same bit.
struct Runs<F> {
    bit: Option<bool>,
    left: u32,
    /// Whether the next run can have the same bit, because the last one had the greatest
    /// length. This is never so in VP3.
    can_repeat: bool,
    pub is_vp3: bool,
    read_length: F,
}

/// The longest run that one code can stand for.
pub const LONGEST_RUN: u32 = 4129;

impl<F: Fn(&mut BitReader) -> u32> Runs<F> {
    fn new(layout: &Layout, read_length: F) -> Runs<F> {
        Runs {
            bit: None,
            left: 0,
            can_repeat: false,
            is_vp3: layout.is_vp3,
            read_length,
        }
    }

    fn next(&mut self, bits: &mut BitReader) -> bool {
        let bit = match self.bit {
            Some(bit) if self.left > 0 => bit,
            Some(bit) if !self.can_repeat => !bit,
            _ => bits.flag(),
        };
        if self.left == 0 {
            self.left = (self.read_length)(bits);
            self.can_repeat = self.left == LONGEST_RUN && !self.is_vp3;
        }
        self.bit = Some(bit);
        self.left -= 1;
        bit
    }
}

/// Reads how many ones there are before the next zero.
fn ones(bits: &mut BitReader, most: u32) -> u32 {
    let count = (!bits.peek(32)).leading_zeros().min(most);
    bits.skip(if count < most { count + 1 } else { count });
    count
}

fn long_run(bits: &mut BitReader) -> u32 {
    let (first, count) =
        [(1, 0), (2, 1), (4, 1), (6, 2), (10, 3), (18, 4), (34, 12)][ones(bits, 6) as usize];
    first + bits.take(count)
}

fn short_run(bits: &mut BitReader) -> u32 {
    let (first, count) = [(1, 1), (3, 1), (5, 1), (7, 2), (11, 2), (15, 4)][ones(bits, 5) as usize];
    first + bits.take(count)
}

/// Finds out which blocks are coded.
pub fn read_coded(bits: &mut BitReader, layout: &Layout, is_key: bool) -> Result<[PlaneBlocks; 3]> {
    let mut planes = layout.planes.each_ref().map(|plane| PlaneBlocks {
        blocks: vec![Block::default(); plane.order.len()],
        coded: Vec::with_capacity(plane.order.len()),
    });
    if is_key {
        for (plane, layout) in planes.iter_mut().zip(&layout.planes) {
            plane.coded.extend(&layout.order);
            for block in &mut plane.blocks {
                block.reference = Reference::None;
            }
        }
        return Ok(planes);
    }
    if layout.is_vp4 {
        read_patterns(bits, layout, &mut planes)?;
        return Ok(planes);
    }
    // First for all superblocks whether only some of their blocks are coded, and then for the
    // others whether all are.
    let count = layout.planes.iter().map(|plane| plane.superblocks.len());
    let mut runs = Runs::new(layout, long_run);
    let is_partial: Vec<bool> = (0..count.sum()).map(|_| runs.next(bits)).collect();
    let mut runs = Runs::new(layout, long_run);
    let is_full: Vec<bool> = is_partial
        .iter()
        .map(|&is_partial| !is_partial && runs.next(bits))
        .collect();
    bits.check()?;
    let mut runs = Runs::new(layout, short_run);
    let mut kinds = is_partial.iter().zip(is_full);
    for (plane, layout) in planes.iter_mut().zip(&layout.planes) {
        for (superblock, (&is_partial, is_full)) in layout.superblocks.iter().zip(&mut kinds) {
            for &block in &layout.order[superblock.clone()] {
                if is_full || is_partial && runs.next(bits) {
                    plane.blocks[block as usize].reference = Reference::Last;
                    plane.coded.push(block);
                }
            }
        }
    }
    bits.check()?;
    Ok(planes)
}

/// How many macroblocks in a row are the same in VP4.
fn macroblock_run(bits: &mut BitReader) -> usize {
    let mut run = 1;
    loop {
        match ones(bits, 9) {
            0 => return run,
            9 if bits.left() > 0 => run += 256,
            count => return run + (1 << (count - 1)) + bits.take(count - 1) as usize,
        }
    }
}

/// Finds out which blocks are coded in VP4.
fn read_patterns(
    bits: &mut BitReader,
    layout: &Layout,
    planes: &mut [PlaneBlocks; 3],
) -> Result<()> {
    let orders = [
        &layout.macroblocks,
        &layout.chroma_macroblocks,
        &layout.chroma_macroblocks,
    ];
    // First whether all blocks of a macroblock are coded, and then for the others whether any
    // are.
    let count = orders.iter().map(|order| order.len()).sum();
    let mut read_flags = |count: usize| {
        let mut flags = Vec::with_capacity(count);
        if count > 0 {
            let mut flag = bits.flag();
            while flags.len() < count {
                let run = macroblock_run(bits);
                if run > count - flags.len() {
                    return Err(Error::Invalid("the length of a run"));
                }
                flags.resize(flags.len() + run, flag);
                flag = !flag;
            }
        }
        Ok(flags)
    };
    let is_full = read_flags(count)?;
    let mut is_partial = read_flags(is_full.iter().filter(|&&flag| !flag).count())?.into_iter();
    bits.check()?;

    let codes = vp4::PATTERNS.map(|codes| {
        let codes = codes.iter().zip(1..);
        Vlc::new(codes.map(|(&(code, length), pattern)| (code, length, pattern)))
    });
    let mut kind = 0;
    let mut is_full = is_full.into_iter();
    for ((plane, layout), order) in planes.iter_mut().zip(&layout.planes).zip(orders) {
        for (&place, is_full) in order.iter().zip(&mut is_full) {
            let pattern = if is_full {
                15
            } else if is_partial.next() == Some(true) {
                let pattern = codes[kind].read(bits)?;
                kind = vp4::NEXT_PATTERNS[usize::from(pattern) - 1];
                pattern
            } else {
                0
            };
            for (number, (x, y)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                let (x, y) = (2 * place.0 + x, 2 * place.1 + y);
                if pattern & 8 >> number > 0 && x < layout.width && y < layout.height {
                    plane.blocks[y * layout.width + x].reference = Reference::Last;
                }
            }
        }
        let is_coded = |&&block: &&u32| plane.blocks[block as usize].reference == Reference::Last;
        plane.coded.extend(layout.order.iter().filter(is_coded));
    }
    bits.check()
}

/// How the blocks of a macroblock are predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// From the same place in the last picture.
    Still,
    Intra,
    /// With a vector.
    Vector,
    /// With the vector of the last macroblock that had one.
    LastVector,
    /// With the one before that.
    SecondLastVector,
    /// From the same place in the last key frame.
    Golden,
    GoldenVector,
    /// With a vector for each block.
    FourVectors,
}

use Mode::{FourVectors, Golden, GoldenVector, Intra, LastVector, SecondLastVector, Still, Vector};

/// In the order of their numbers.
pub const MODES: [Mode; 8] = [
    Still,
    Intra,
    Vector,
    LastVector,
    SecondLastVector,
    Golden,
    GoldenVector,
    FourVectors,
];

/// The modes from the shortest code to the longest one.
#[rustfmt::skip]
pub const MODE_ORDERS: [[Mode; 8]; 6] = [
    [LastVector, SecondLastVector, Vector, Still, Intra, Golden, GoldenVector, FourVectors],
    [LastVector, SecondLastVector, Still, Vector, Intra, Golden, GoldenVector, FourVectors],
    [LastVector, Vector, SecondLastVector, Still, Intra, Golden, GoldenVector, FourVectors],
    [LastVector, Vector, Still, SecondLastVector, Intra, Golden, GoldenVector, FourVectors],
    [Still, LastVector, SecondLastVector, Vector, Intra, Golden, GoldenVector, FourVectors],
    [Still, Golden, LastVector, SecondLastVector, Vector, Intra, GoldenVector, FourVectors],
];

/// The four blocks of luma in a macroblock.
pub fn luma_blocks((x, y): (usize, usize), width: usize) -> [usize; 4] {
    let first = 2 * y * width + 2 * x;
    [first, first + 1, first + width, first + width + 1]
}

/// Reads the mode of each macroblock. Without coded blocks of luma it has none.
fn read_modes(bits: &mut BitReader, layout: &Layout, luma: &PlaneBlocks) -> Vec<Mode> {
    let scheme = bits.take(3) as usize;
    let mut order = [Still; 8];
    match scheme {
        0 => {
            for mode in MODES {
                order[bits.take(3) as usize] = mode;
            }
        }
        7 => {}
        _ => order = MODE_ORDERS[scheme - 1],
    }
    let width = layout.planes[0].width;
    let mut read = |&place: &(usize, usize)| {
        let blocks = luma_blocks(place, width);
        let is_coded = |&block: &usize| luma.blocks[block].reference != Reference::Copy;
        match blocks.iter().any(is_coded) {
            false => Still,
            true if scheme == 7 => MODES[bits.take(3) as usize],
            true => order[ones(bits, 7) as usize],
        }
    };
    layout.macroblocks.iter().map(&mut read).collect()
}

/// Reads one part of a vector.
fn read_component(bits: &mut BitReader, has_fixed_length: bool) -> i32 {
    let size = match has_fixed_length {
        true => bits.take(5),
        false => match bits.take(3) {
            0 => return 0,
            1 => return 1,
            2 => return -1,
            3 => 2,
            4 => 3,
            5 => 4 + bits.take(2),
            6 => 8 + bits.take(3),
            _ => 16 + bits.take(4),
        },
    } as i32;
    if bits.flag() { -size } else { size }
}

/// Reads vectors of VP4.
struct Vectors {
    /// For both directions, and for each size of the last vector.
    codes: [[Codes; 7]; 2],
}

impl Vectors {
    fn new() -> Vectors {
        Vectors {
            codes: vp4::VECTORS.map(|codes| codes.map(|codes| Codes::from_lengths(&codes))),
        }
    }

    fn read(&self, bits: &mut BitReader, last: [i32; 2]) -> Result<[i32; 2]> {
        let mut vector = [0; 2];
        for ((part, last), codes) in vector.iter_mut().zip(last).zip(&self.codes) {
            let size = match last.unsigned_abs() {
                24.. => 6,
                size => 32 - size.leading_zeros(),
            };
            let value = i32::from(codes[size as usize].read(bits)?) - 31;
            *part = if last < 0 { -value } else { value };
        }
        Ok(vector)
    }
}

/// The mean of `1 << shift` numbers with this sum. Halves are rounded away from zero.
fn mean(sum: i32, shift: u32) -> i32 {
    let half = 1 << shift >> 1;
    (sum + half - i32::from(sum <= 0)) >> shift
}

/// Reads how all blocks are predicted.
pub fn read_predictions(
    bits: &mut BitReader,
    layout: &Layout,
    planes: &mut [PlaneBlocks; 3],
) -> Result<()> {
    let modes = read_modes(bits, layout, &planes[0]);
    bits.check()?;
    let vp4 = layout.is_vp4.then(Vectors::new);
    let has_fixed_length = vp4.is_none() && bits.flag();
    let mut last_golden = [0; 2];
    let mut last = [0; 2];
    let mut second_last = [0; 2];
    let (shift_x, shift_y) = layout.chroma.shifts(1);
    let widths = [layout.planes[0].width, layout.planes[1].width];
    let [luma, cb, cr] = planes;
    for (&(x, y), mode) in layout.macroblocks.iter().zip(modes) {
        // In VP4 the codes depend on another vector.
        let mut read_vector = |near: [i32; 2]| match &vp4 {
            Some(vectors) => vectors.read(bits, near),
            None => Ok([0; 2].map(|_| read_component(bits, has_fixed_length))),
        };
        let own = luma_blocks((x, y), widths[0]);
        let mut vectors = [[0; 2]; 4];
        match mode {
            Still | Intra | Golden => {}
            Vector => {
                second_last = last;
                last = read_vector(last)?;
                vectors = [last; 4];
            }
            GoldenVector => {
                last_golden = read_vector(last_golden)?;
                vectors = [last_golden; 4];
            }
            LastVector => vectors = [last; 4],
            SecondLastVector => {
                (last, second_last) = (second_last, last);
                vectors = [last; 4];
            }
            FourVectors => {
                second_last = last;
                for (vector, &block) in vectors.iter_mut().zip(&own) {
                    if luma.blocks[block].reference != Reference::Copy {
                        *vector = read_vector(second_last)?;
                        last = *vector;
                    }
                }
            }
        }
        let reference = match mode {
            Intra => Reference::None,
            Golden | GoldenVector => Reference::Golden,
            _ => Reference::Last,
        };
        let set = |block: &mut Block, vector: [i32; 2]| {
            if block.reference != Reference::Copy {
                block.reference = reference;
                block.vector = vector.map(|part| part as i8);
            }
        };
        for (&block, &vector) in own.iter().zip(&vectors) {
            set(&mut luma.blocks[block], vector);
        }

        // A block of chroma has the mean vector of all blocks in its place.
        let first = ((2 * y) >> shift_y) * widths[1] + ((2 * x) >> shift_x);
        for row in 0..2 >> shift_y {
            for column in 0..2 >> shift_x {
                let vector = [0, 1].map(|part| {
                    let get = |x: usize, y: usize| vectors[2 * y + x][part];
                    let (mean, shift) = match (shift_x, shift_y) {
                        (0, _) => (get(column, row), 0),
                        (_, 0) => (mean(get(0, row) + get(1, row), 1), 1 - part),
                        _ => {
                            let sum = get(0, 0) + get(1, 0) + get(0, 1) + get(1, 1);
                            // VP4 needs the exact one later.
                            (mean(sum, 2), usize::from(!layout.is_vp4))
                        }
                    };
                    // Between two samples it is always taken for the middle.
                    match shift {
                        0 => mean,
                        _ => mean >> 1 | mean & 1,
                    }
                });
                let block = first + row * widths[1] + column;
                set(&mut cb.blocks[block], vector);
                set(&mut cr.blocks[block], vector);
            }
        }
    }
    bits.check()
}

/// Reads which of several qualities each block has.
pub fn read_qualities(
    bits: &mut BitReader,
    layout: &Layout,
    qualities: usize,
    planes: &mut [PlaneBlocks; 3],
) -> Result<()> {
    for quality in 1..qualities as u8 {
        let mut runs = Runs::new(layout, long_run);
        for plane in planes.iter_mut() {
            for &block in &plane.coded {
                let block = &mut plane.blocks[block as usize];
                if block.quality == quality - 1 && runs.next(bits) {
                    block.quality = quality;
                }
            }
        }
    }
    bits.check()
}

/// Adds what the first coefficient of each block is expected to be.
pub fn predict_dc(blocks: &mut [Block], width: usize) {
    // For each kind of reference the last coefficient.
    let mut last = [0i16; 4];
    for index in 0..blocks.len() {
        let reference = blocks[index].reference;
        if reference == Reference::Copy {
            continue;
        }
        let (x, y) = (index % width, index / width);
        let get = |is_inside: bool, distance: usize| {
            let block = is_inside.then(|| blocks[index - distance]);
            let block = block.filter(|block| block.reference == reference);
            block.map(|block| i32::from(block.dc))
        };
        let left = get(x > 0, 1);
        let above_left = get(x > 0 && y > 0, width + 1);
        let above = get(y > 0, width);
        let above_right = get(y > 0 && x + 1 < width, width.wrapping_sub(1));
        let expected = match (left, above_left, above, above_right) {
            (None, None, None, None) => last[reference as usize].into(),
            (Some(left), Some(above_left), Some(above), _) => {
                let sum = (116 * (left + above) - 104 * above_left) / 128;
                // If it is far away from one of them, that one is better.
                let others = [above, left, above_left];
                let far = others.into_iter().find(|&other| (sum - other).abs() > 128);
                far.unwrap_or(sum)
            }
            (Some(left), _, _, Some(above_right)) => (75 * left + 53 * above_right) / 128,
            (Some(left), None, Some(above), None) => (left + above) / 2,
            (Some(left), _, None, None) => left,
            (None, Some(above_left), Some(above), Some(above_right)) => {
                (24 * (above_left + above_right) + 80 * above) / 128
            }
            (None, _, Some(above), _) => above,
            (None, Some(above_left), None, Some(above_right)) => (above_left + above_right) / 2,
            (None, None, None, Some(above_right)) => above_right,
            (None, Some(above_left), None, None) => above_left,
        };
        let dc = &mut blocks[index].dc;
        *dc = dc.wrapping_add(expected as i16);
        last[reference as usize] = *dc;
    }
}

/// The same for VP4, which takes the mean of two blocks next to it. This goes in the order of the
/// stream, so these can also be on the right or below. `last` has the last coefficient for each
/// kind of block, also of the plane before this one.
pub fn predict_dc_nearby(plane: &mut PlaneBlocks, layout: &PlaneLayout, last: &mut [i16; 4]) {
    // The coefficients that are known in this superblock, with a margin around them.
    const WIDTH: usize = 6;
    let mut known = [None; WIDTH * WIDTH];
    // The last row of the superblocks before this row.
    let mut above = vec![None; layout.width.next_multiple_of(4)];
    for (number, superblock) in layout.superblocks.iter().enumerate() {
        let left = 4 * (number % layout.width.div_ceil(4));
        known[1..5].copy_from_slice(&above[left..left + 4]);
        for row in &mut known.as_chunks_mut::<WIDTH>().0[1..5] {
            row[1..5].fill(None);
        }
        for &index in &layout.order[superblock.clone()] {
            let index = index as usize;
            let block = &mut plane.blocks[index];
            let reference = block.reference;
            if reference == Reference::Copy {
                continue;
            }
            let (x, y) = (index % layout.width % 4, index / layout.width % 4);
            let place = WIDTH * (y + 1) + x + 1;
            let places = [place - WIDTH, place + WIDTH, place - 1, place + 1];
            let mut others = places.into_iter().filter_map(|place| {
                let (other, dc): (Reference, i16) = known[place]?;
                (other == reference).then_some(i32::from(dc))
            });
            let expected = match (others.next(), others.next()) {
                (Some(first), Some(second)) => ((first + second) / 2) as i16,
                _ => last[reference as usize],
            };
            block.dc = block.dc.wrapping_add(expected);
            last[reference as usize] = block.dc;
            known[place] = Some((reference, block.dc));
        }
        above[left..left + 4].copy_from_slice(&known[4 * WIDTH + 1..][..4]);
        for row in &mut known.as_chunks_mut::<WIDTH>().0[1..5] {
            row[0] = row[4];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_of_runs() {
        for (first, long, short) in [
            (0u32, 1, 1),
            (0b0100_0000 << 24, 1, 2),
            (0b1010_0000 << 24, 3, 4),
            (0b1101_0000 << 24, 5, 6),
            (0b1110_1100 << 24, 9, 10),
            (0b1111_0110 << 24, 16, 14),
            (u32::MAX, LONGEST_RUN, 30),
        ] {
            let data = first.to_be_bytes();
            assert_eq!(long_run(&mut BitReader::new(&data)), long);
            assert_eq!(short_run(&mut BitReader::new(&data)), short);
        }
    }

    #[test]
    fn means_of_vectors() {
        let means = [-6, -5, -2, -1, 0, 1, 2, 6].map(|sum| mean(sum, 2));
        assert_eq!(means, [-2, -1, -1, 0, 0, 0, 1, 2]);
        assert_eq!([-3, -1, 1, 3].map(|sum| mean(sum, 1)), [-2, -1, 1, 2]);
    }
}
