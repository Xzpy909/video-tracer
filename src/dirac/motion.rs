//! Prediction from one or two other pictures, with blocks that overlap.

use std::sync::{Arc, OnceLock};

use crate::error::{Error, Result};
use crate::picture::{Lines, Picture, Plane};

use super::numbers::{Bits, Coder, next, place};
use super::residue::third;

const LARGEST: usize = 32;

/// A picture to predict from.
#[derive(Debug, Clone)]
pub(super) struct Reference {
    pub number: u32,
    pub picture: Arc<Picture<u8>>,
    /// For each plane the samples between the others: to the right, below and both.
    halves: Arc<[OnceLock<[Plane<u8>; 3]>; 3]>,
}

impl Reference {
    pub fn new(number: u32, picture: Arc<Picture<u8>>) -> Reference {
        Reference {
            number,
            picture,
            halves: Arc::default(),
        }
    }

    fn halves(&self, plane: usize) -> &[Plane<u8>; 3] {
        self.halves[plane].get_or_init(|| {
            let plane = &self.picture.planes[plane];
            let below = half(plane, true);
            let both = half(&below, false);
            [half(plane, false), below, both]
        })
    }
}

/// The samples in the middle between two, to the right or below.
fn half(plane: &Plane<u8>, is_below: bool) -> Plane<u8> {
    let (width, height) = (plane.width, plane.height);
    let mut samples = Vec::with_capacity(width * height);
    let filter = |near: [i32; 4]| {
        let sum = 21 * near[0] - 7 * near[1] + 3 * near[2] - near[3];
        ((sum + 16) >> 5).clamp(0, 255) as u8
    };
    if is_below {
        let row = |y: isize| {
            let y = y.clamp(0, height as isize - 1) as usize;
            &plane.samples[y * width..][..width]
        };
        for y in 0..height as isize {
            let rows = [0, 1, 2, 3].map(|distance| (row(y - distance), row(y + 1 + distance)));
            samples.extend((0..width).map(|x| {
                filter(rows.map(|(above, below)| i32::from(above[x]) + i32::from(below[x])))
            }));
        }
    } else {
        let mut line = vec![0; width + 7];
        for row in plane.samples.chunks_exact(width) {
            line[..3].fill(row[0]);
            line[3..][..width].copy_from_slice(row);
            line[3 + width..].fill(row[width - 1]);
            samples.extend(line.windows(8).map(|near| {
                let near: [u8; 8] = near.try_into().unwrap();
                let near = near.map(i32::from);
                filter([
                    near[3] + near[4],
                    near[2] + near[5],
                    near[1] + near[6],
                    near[0] + near[7],
                ])
            }));
        }
    }
    Plane {
        samples,
        width,
        height,
    }
}

/// Movement of the whole picture.
#[derive(Debug, Clone, Copy, Default)]
struct Global {
    shift: [i32; 2],
    matrix: [[i32; 2]; 2],
    matrix_bits: u32,
    perspective: [i32; 2],
    perspective_bits: u32,
}

impl Global {
    fn read(bits: &mut Bits) -> Result<Global> {
        let mut global = Global::default();
        if bits.flag() {
            global.shift = [bits.signed(), bits.signed()];
        }
        if bits.flag() {
            global.matrix_bits = bits.number();
            global.matrix = [(); 2].map(|()| [bits.signed(), bits.signed()]);
        } else {
            global.matrix = [[1, 0], [0, 1]];
        }
        if bits.flag() {
            global.perspective_bits = bits.number();
            global.perspective = [bits.signed(), bits.signed()];
        }
        match global.matrix_bits.saturating_add(global.perspective_bits) {
            0..=30 => Ok(global),
            _ => Err(Error::Invalid("the movement of the picture")),
        }
    }

    /// The vector of a block.
    fn vector(&self, x: usize, y: usize) -> [i16; 2] {
        let place = [x as i64, y as i64];
        let sum =
            |factors: [i32; 2]| i64::from(factors[0]) * place[0] + i64::from(factors[1]) * place[1];
        let scale = (1i64 << self.perspective_bits) - sum(self.perspective);
        let bits = self.matrix_bits + self.perspective_bits;
        [0, 1].map(|side| {
            let value = sum(self.matrix[side]) + (i64::from(self.shift[side]) << self.matrix_bits);
            (scale.wrapping_mul(value).wrapping_add(1 << bits) >> bits) as i16
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Block {
    /// A bit for each picture that it is predicted from. Without any it has one color.
    sources: u8,
    /// Its vectors come from the movement of the whole picture.
    is_global: bool,
    vectors: [[i16; 2]; 2],
    color: [i16; 3],
}

/// Everything about the prediction of a picture.
pub(super) struct Motion {
    /// The size of the blocks with what they share with others.
    size: (usize, usize),
    /// The distance from one block to the next.
    step: (usize, usize),
    /// Vectors are in parts of a sample, and this is how many bits these have.
    precision: u32,
    globals: Option<[Global; 2]>,
    /// The weights of the two pictures, and how many bits the sum has more.
    weights: Option<([i32; 2], u32)>,
    /// The number of blocks.
    count: (usize, usize),
    blocks: Vec<Block>,
}

impl Motion {
    /// `sources` is the number of pictures to predict from.
    pub fn read(
        bits: &mut Bits,
        sources: usize,
        size: (usize, usize),
        chroma: (usize, usize),
    ) -> Result<(Motion, bool)> {
        let mut motion = Motion::read_header(bits, sources, chroma)?;
        motion.count = (
            4 * size.0.div_ceil(4 * motion.step.0),
            4 * size.1.div_ceil(4 * motion.step.1),
        );
        motion.blocks = vec![Block::default(); motion.count.0 * motion.count.1];
        let is_fine = motion.read_blocks(bits, sources)?;
        Ok((motion, is_fine))
    }

    fn read_header(
        bits: &mut Bits,
        sources: usize,
        (x_shift, y_shift): (usize, usize),
    ) -> Result<Motion> {
        bits.align();
        let (size, step) = match bits.number() {
            0 => {
                let size = (bits.number() as usize, bits.number() as usize);
                (size, (bits.number() as usize, bits.number() as usize))
            }
            index @ 1..=4 => {
                let size = [4, 12, 16, 24][index as usize - 1];
                let step = 4 * index as usize;
                ((size, size), (step, step))
            }
            _ => return Err(Error::Invalid("the size of the blocks")),
        };
        // The size with the samples shared on both sides has to be even in each plane.
        let is_fine = |size: usize, step: usize, shift: usize| {
            let parts = 1 << shift;
            size.is_multiple_of(parts)
                && step.is_multiple_of(parts)
                && (1..=size).contains(&step)
                && step >= size / 2
                && (size - step).is_multiple_of(2 * parts)
        };
        if !is_fine(size.0, step.0, x_shift) || !is_fine(size.1, step.1, y_shift) {
            return Err(Error::Invalid("the size of the blocks"));
        }
        if size.0.max(size.1) > LARGEST {
            return Err(Error::Unsupported("such large blocks"));
        }
        let precision = bits.number();
        if precision > 3 {
            return Err(Error::Invalid("the precision of vectors"));
        }
        let mut globals = None;
        if bits.flag() {
            let mut all = [Global::default(); 2];
            for global in &mut all[..sources] {
                *global = Global::read(bits)?;
            }
            globals = Some(all);
        }
        if bits.number() != 0 {
            return Err(Error::Unsupported("another kind of prediction"));
        }
        let mut weights = None;
        if bits.flag() {
            let shift = bits.number();
            if !(1..=8).contains(&shift) {
                return Err(Error::Invalid("the weights"));
            }
            let first = bits.signed() as i16;
            let second = if sources == 2 {
                bits.signed() as i16
            } else {
                1
            };
            if (shift, first, second) != (1, 1, 1) {
                weights = Some(([first.into(), second.into()], shift));
            }
        }
        if bits.is_over() {
            return Err(Error::UnexpectedEnd);
        }
        Ok(Motion {
            size,
            step,
            precision,
            globals,
            weights,
            count: (0, 0),
            blocks: Vec::new(),
        })
    }

    /// Reads all blocks. Four times four of them share how they are divided.
    fn read_blocks(&mut self, bits: &mut Bits, sources: usize) -> Result<bool> {
        let mut is_fine = true;
        let mut coder = || {
            bits.align();
            let length = bits.number() as usize;
            let data = bits.bytes(length);
            is_fine &= data.len() == length;
            Coder::new(data)
        };
        let mut splits_coder = coder();
        let mut kinds = coder();
        let mut vectors: Vec<[Coder; 2]> = (0..sources).map(|_| [coder(), coder()]).collect();
        let mut colors = [coder(), coder(), coder()];

        let (width, height) = (self.count.0 / 4, self.count.1 / 4);
        let mut splits: Vec<u32> = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let at = splits.len();
                let expected = match (x, y) {
                    (0, 0) => 0,
                    (_, 0) => splits[at - 1],
                    (0, _) => splits[at - width],
                    _ => (splits[at - 1] + splits[at - width] + splits[at - width - 1] + 1) / 3,
                };
                let change = splits_coder.number(place::SPLIT, next, 0);
                if change > 2 {
                    return Err(Error::Invalid("how blocks are divided"));
                }
                splits.push((change + expected) % 3);
            }
        }
        for (at, split) in splits.into_iter().enumerate() {
            let (left, top) = (4 * (at % width), 4 * (at / width));
            let step = 4 >> split;
            for y in (top..top + 4).step_by(step) {
                for x in (left..left + 4).step_by(step) {
                    let block = self.read_block(&mut kinds, &mut vectors, &mut colors, (x, y));
                    for row in self.blocks[y * self.count.0..]
                        .chunks_mut(self.count.0)
                        .take(step)
                    {
                        row[x..][..step].fill(block);
                    }
                }
            }
        }
        let others = vectors.iter().flatten().chain(&colors);
        let mut coders = others.chain([&splits_coder, &kinds]);
        Ok(is_fine && !coders.any(Coder::is_damaged))
    }

    fn read_block(
        &self,
        kinds: &mut Coder,
        vectors: &mut [[Coder; 2]],
        colors: &mut [Coder; 3],
        (x, y): (usize, usize),
    ) -> Block {
        let at = y * self.count.0 + x;
        let blocks = &self.blocks;
        // To the left, above and both, if they are there.
        let near = [
            (x > 0).then(|| blocks[at - 1]),
            (y > 0).then(|| blocks[at - self.count.0]),
            (x > 0 && y > 0).then(|| blocks[at - self.count.0 - 1]),
        ];
        // What most of them have, or the only one.
        let expected = |has: &dyn Fn(&Block) -> bool| {
            let count = near.iter().flatten().filter(|block| has(block)).count();
            count > near.iter().flatten().count() / 2
        };
        let mut block = Block::default();
        for source in 0..vectors.len() {
            let bit = 1 << source;
            let is_expected = expected(&|block| block.sources & bit != 0);
            if is_expected != kinds.flag(source) {
                block.sources |= bit;
            }
        }
        if block.sources == 0 {
            let near = near.iter().flatten().filter(|block| block.sources == 0);
            let count = near.clone().count();
            for (plane, coder) in colors.iter_mut().enumerate() {
                let sum: i32 = near
                    .clone()
                    .map(|block| i32::from(block.color[plane]))
                    .sum();
                let expected = match count {
                    2 => (i32::from(sum as i16) + 1) >> 1,
                    3 => third((sum as i16).into()),
                    _ => sum,
                };
                let change = coder.signed(place::COLOR, next, 0);
                block.color[plane] = expected.wrapping_add(change) as i16;
            }
            return block;
        }
        if self.globals.is_some() {
            block.is_global = expected(&|block| block.is_global) != kinds.flag(2);
        }
        for (source, coders) in vectors.iter_mut().enumerate() {
            let bit = 1 << source;
            if block.sources & bit == 0 {
                continue;
            }
            if let (true, Some(globals)) = (block.is_global, &self.globals) {
                block.vectors[source] = globals[source].vector(x, y);
                continue;
            }
            let near = near.iter().flatten();
            let near = near.filter(|block| block.sources & bit != 0 && !block.is_global);
            let near = near.map(|block| block.vectors[source]);
            for (side, coder) in coders.iter_mut().enumerate() {
                let mut all = [0; 3];
                let mut count = 0;
                for vector in near.clone() {
                    all[count] = i32::from(vector[side]);
                    count += 1;
                }
                let expected = match count {
                    2 => (all[0] + all[1] + 1) >> 1,
                    3 => {
                        all.sort_unstable();
                        all[1]
                    }
                    _ => all[0],
                };
                let change = coder.signed(place::VECTOR, next, 0);
                block.vectors[source][side] = expected.wrapping_add(change) as i16;
            }
        }
        block
    }

    /// Predicts a plane from the pictures. The samples have six more bits.
    pub fn predict(
        &self,
        plane: usize,
        (width, height): (usize, usize),
        (x_shift, y_shift): (usize, usize),
        references: &[Reference],
    ) -> Vec<u16> {
        let size = (self.size.0 >> x_shift, self.size.1 >> y_shift);
        let step = (self.step.0 >> x_shift, self.step.1 >> y_shift);
        let shared = ((size.0 - step.0) / 2, (size.1 - step.1) / 2);
        let columns = Edges::new(size.0, shared.0);
        let rows = Edges::new(size.1, shared.1);
        let mut sums = vec![0u16; width * height];
        let mut samples = [0; LARGEST * LARGEST];
        for (number, block) in self.blocks.iter().enumerate() {
            let (right, down) = (number % self.count.0, number / self.count.0);
            let x = (right * step.0) as isize - shared.0 as isize;
            let y = (down * step.1) as isize - shared.1 as isize;
            if x >= width as isize || y >= height as isize {
                continue;
            }
            let samples = &mut samples[..size.0 * size.1];
            let fetch = |source: usize, to: &mut [u16]| {
                let [right, down] = block.vectors[source];
                let vector = (i32::from(right) >> x_shift, i32::from(down) >> y_shift);
                let place = (x as i32, y as i32);
                fetch(
                    to,
                    size,
                    (&references[source], plane),
                    place,
                    vector,
                    self.precision,
                );
            };
            self.fill(samples, block, plane, fetch);
            let columns = columns.weights(right, self.count.0);
            let rows = rows.weights(down, self.count.1);
            let skipped = (-x).max(0) as usize;
            for (row, (samples, weight)) in samples.chunks_exact(size.0).zip(rows).enumerate() {
                let Some(y) = y.checked_add_unsigned(row).filter(|&y| y >= 0) else {
                    continue;
                };
                if y as usize >= height {
                    break;
                }
                let start = (x + skipped as isize) as usize;
                let to = &mut sums[y as usize * width..][start..width];
                let samples = samples[skipped..].iter().zip(&columns[skipped..]);
                for (sum, (&sample, &column)) in to.iter_mut().zip(samples) {
                    *sum = sum.wrapping_add(sample.wrapping_mul(weight * column));
                }
            }
        }
        sums
    }

    /// Gives the samples of a block. `fetch` takes them from one of the pictures.
    fn fill(&self, to: &mut [u16], block: &Block, plane: usize, fetch: impl Fn(usize, &mut [u16])) {
        if block.sources == 0 {
            to.fill(block.color[plane].wrapping_add(128) as u16);
            return;
        }
        if block.sources != 3 {
            fetch(usize::from(block.sources) - 1, to);
            if let Some(([first, second], shift)) = self.weights {
                for sample in to {
                    let value = i32::from(*sample) * (first + second);
                    *sample = ((value + (1 << (shift - 1))) >> shift).clamp(0, 255) as u16;
                }
            }
            return;
        }
        let mut second = [0; LARGEST * LARGEST];
        let second = &mut second[..to.len()];
        fetch(0, to);
        fetch(1, second);
        let (weights, shift) = self.weights.unwrap_or(([1, 1], 1));
        for (sample, &other) in to.iter_mut().zip(&*second) {
            let value = i32::from(*sample) * weights[0] + i32::from(other) * weights[1];
            *sample = ((value + (1 << (shift - 1))) >> shift).clamp(0, 255) as u16;
        }
    }
}

/// The weights of the rows or columns of blocks: in the middle of a picture, and at the first and
/// the last one, which share nothing there.
struct Edges([[u16; LARGEST]; 3]);

impl Edges {
    fn new(size: usize, shared: usize) -> Edges {
        let slope = |place: usize| match shared {
            1 => [3, 5][place],
            _ => 1 + (6 * place + shared - 1) / (2 * shared - 1),
        };
        let mut middle = [8; LARGEST];
        for place in 0..2 * shared {
            middle[place] = slope(place) as u16;
        }
        for place in (0..2 * shared).take(size) {
            if size - 1 - place >= 2 * shared {
                middle[size - 1 - place] = slope(place) as u16;
            }
        }
        let (mut first, mut last) = (middle, middle);
        first[..size / 2].fill(8);
        last[size / 2..].fill(8);
        Edges([middle, first, last])
    }

    fn weights(&self, number: usize, count: usize) -> &[u16; LARGEST] {
        match number {
            0 => &self.0[1],
            _ if number == count - 1 => &self.0[2],
            _ => &self.0[0],
        }
    }
}

/// Takes a block from a picture.
fn fetch(
    to: &mut [u16],
    (width, height): (usize, usize),
    (reference, plane): (&Reference, usize),
    (x, y): (i32, i32),
    vector: (i32, i32),
    precision: u32,
) {
    let split = |value: i32| {
        let part = value & ((1 << precision) - 1);
        (value >> precision, part << (3 - precision))
    };
    let ((right, x_part), (down, y_part)) = (split(vector.0), split(vector.1));
    let (x, y) = (x + right, y + down);
    let whole = &reference.picture.planes[plane];
    // It lies between up to four samples of a picture that is twice as large. That one is stored
    // in four parts.
    let sides = |part: i32| [(part >> 2, 4 - (part & 3)), ((part >> 2) + 1, part & 3)];
    to.fill(0);
    let mut room = [0; LARGEST * LARGEST];
    for (down, y_weight) in sides(y_part) {
        for (right, x_weight) in sides(x_part) {
            let weight = (x_weight * y_weight) as u16;
            if weight == 0 {
                continue;
            }
            let source = match (right % 2, down % 2) {
                (0, 0) => whole,
                (right, down) => &reference.halves(plane)[(right + 2 * down - 1) as usize],
            };
            let view = source.view(Lines::All);
            let place = (x + right / 2, y + down / 2);
            let (samples, stride) = view.block(place.0, place.1, width, height, &mut room);
            for (to, samples) in to.chunks_exact_mut(width).zip(samples.chunks(stride)) {
                for (to, &sample) in to.iter_mut().zip(samples) {
                    *to += weight * u16::from(sample);
                }
            }
        }
    }
    for sample in to {
        *sample = (*sample + 8) >> 4;
    }
}

#[cfg(test)]
impl Motion {
    /// How many columns the blocks cover.
    pub fn width(&self) -> usize {
        self.count.0 * self.step.0 + (self.size.0 - self.step.0) / 2
    }
}
