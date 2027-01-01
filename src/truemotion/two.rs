//! TrueMotion 2. Each picture has seven streams of numbers, for example for luma with high or low
//! resolution. What each block of 4x4 pixels is made of is in the last stream. Samples are the
//! sum of differences, which go on from one block to the next.

use super::show;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// The streams in their order.
const CHROMA_HIGH: usize = 0;
const CHROMA_LOW: usize = 1;
const LUMA_HIGH: usize = 2;
const LUMA_LOW: usize = 3;
const UPDATE: usize = 4;
const MOTION: usize = 5;
const KINDS: usize = 6;

/// Codes for numbers, as a tree.
struct Tree {
    /// For each place the two places after it, or a value.
    nodes: Vec<Node>,
    /// What comes after the first few bits, and how many of them there are.
    quick: Vec<(Node, u32)>,
}

#[derive(Debug, Clone, Copy)]
enum Node {
    Branch([u32; 2]),
    Value(u32),
}

const QUICK_BITS: u32 = 8;

impl Tree {
    fn read(bits: &mut BitReader) -> Result<Tree> {
        let [size, longest, _shortest] = [0; 3].map(|_| bits.take(5));
        let count = bits.take(17) as usize;
        if size == 0 || longest > 25 || count == 0 || count > 1 << 16 {
            return Err(Error::Invalid("the codes"));
        }
        let mut tree = Tree {
            nodes: Vec::new(),
            quick: Vec::new(),
        };
        let length = tree.read_node(bits, size, longest.max(1), 0, count)?;
        bits.check()?;
        if length.max(1) != longest.max(1) || tree.nodes.len().div_ceil(2) != count.div_ceil(2) {
            return Err(Error::Invalid("the codes"));
        }
        tree.quick = (0..1 << QUICK_BITS)
            .map(|start: u32| {
                let mut node = tree.nodes[0];
                for length in 0..QUICK_BITS {
                    match node {
                        Node::Value(_) => return (node, length),
                        Node::Branch(next) => {
                            let bit = start >> (QUICK_BITS - 1 - length) & 1;
                            node = tree.nodes[next[bit as usize] as usize];
                        }
                    }
                }
                (node, QUICK_BITS)
            })
            .collect();
        Ok(tree)
    }

    /// Reads a part of the tree, and returns the length of its longest code.
    fn read_node(
        &mut self,
        bits: &mut BitReader,
        size: u32,
        longest: u32,
        length: u32,
        count: usize,
    ) -> Result<u32> {
        if length > longest || self.nodes.len() >= count {
            return Err(Error::Invalid("the codes"));
        }
        let place = self.nodes.len();
        if !bits.flag() {
            self.nodes.push(Node::Value(bits.take(size)));
            return Ok(length);
        }
        self.nodes.push(Node::Value(0));
        let first = self.nodes.len() as u32;
        let longer = self.read_node(bits, size, longest, length + 1, count)?;
        let second = self.nodes.len() as u32;
        let other = self.read_node(bits, size, longest, length + 1, count)?;
        self.nodes[place] = Node::Branch([first, second]);
        Ok(longer.max(other))
    }

    /// The only value, or the one with the code that has only zeros.
    fn first(&self) -> u32 {
        let mut node = self.nodes[0];
        loop {
            match node {
                Node::Value(value) => return value,
                Node::Branch(next) => node = self.nodes[next[0] as usize],
            }
        }
    }

    #[inline(always)]
    fn take(&self, bits: &mut BitReader) -> Result<u32> {
        let (mut node, length) = self.quick[bits.peek(QUICK_BITS) as usize];
        bits.skip(length);
        if length == 0 && bits.flag() {
            // There is only one code, which is a 0.
            return Err(Error::Invalid("there is no such code"));
        }
        loop {
            match node {
                Node::Value(value) => return Ok(value),
                Node::Branch(next) => node = self.nodes[next[usize::from(bits.flag())] as usize],
            }
        }
    }
}

/// Numbers that were read, and how many of them were used.
#[derive(Default)]
struct Stream {
    values: Vec<i32>,
    /// What the codes stand for.
    steps: Vec<i32>,
    next: usize,
}

impl Stream {
    /// Reads a stream and returns what comes after it. A stream without data stays as it was.
    fn read<'a>(&mut self, data: &'a [u8], is_kinds: bool) -> Result<&'a [u8]> {
        self.next = 0;
        let mut bits = BitReader::new(data);
        let size = bits.take(32) as usize;
        let end = size.saturating_mul(4).saturating_add(4);
        let (data, rest) = data.split_at_checked(end).ok_or(Error::UnexpectedEnd)?;
        if size == 0 {
            return Ok(rest);
        }
        let mut bits = BitReader::new(data);
        bits.skip(32);
        let count = bits.take(32);
        let mut count = (count >> 1, count & 1 == 1);
        if count.1 {
            let size = match bits.take(32) {
                0x8000_0000 => bits.take(32),
                size => size,
            };
            count.1 = (1..1 << 31).contains(&size);
        }
        if count.1 {
            self.read_steps(&mut bits)?;
            align(&mut bits);
        }
        // Sizes that are not needed.
        let is_long = bits.take(32) == 0x8000_0000;
        bits.skip(if is_long { 64 } else { 32 });
        bits.check()?;
        let tree = Tree::read(&mut bits)?;
        align(&mut bits);
        let count = count.0 as usize;
        if count > 0xff_ffff {
            return Err(Error::Invalid("the number of codes"));
        }
        self.values.clear();
        let value = |number: u32| match is_kinds {
            true => Ok(number as i32),
            false => match number {
                0..64 => Ok(self.steps.get(number as usize).copied().unwrap_or(0)),
                _ => Err(Error::Invalid("a number beyond the table")),
            },
        };
        match bits.take(32) {
            0 => self.values.resize(count, value(tree.first())?),
            1..0x8000_0000 if count <= bits.left() => {
                for _ in 0..count {
                    self.values.push(value(tree.take(&mut bits)?)?);
                }
            }
            _ => return Err(Error::Invalid("the number of codes")),
        }
        bits.check()?;
        Ok(rest)
    }

    fn read_steps(&mut self, bits: &mut BitReader) -> Result<()> {
        let (count, size) = (bits.take(9), bits.take(5));
        if count == 0 || count > 64 || size == 0 {
            return Err(Error::Invalid("the table of differences"));
        }
        self.steps = (0..count).map(|_| bits.take_signed(size)).collect();
        Ok(())
    }

    #[inline(always)]
    fn take(&mut self) -> Result<i32> {
        let value = self.values.get(self.next).ok_or(Error::UnexpectedEnd)?;
        self.next += 1;
        Ok(*value)
    }
}

/// Goes to the next number of 32 bits.
fn align(bits: &mut BitReader) {
    bits.skip((bits.position().wrapping_neg() % 32) as u32);
}

/// A plane, with blocks of `N`x`N` samples.
#[derive(Default)]
struct Plane<const N: usize> {
    width: usize,
    /// Without limits, because other blocks can go on from there.
    samples: Vec<i32>,
}

type Block<const N: usize> = [[i32; N]; N];

impl<const N: usize> Plane<N> {
    fn new(across: usize, down: usize) -> Plane<N> {
        Plane {
            width: N * across,
            samples: vec![0; N * N * across * down],
        }
    }

    fn block(&self, x: usize, y: usize) -> Block<N> {
        std::array::from_fn(|row| {
            let start = (y + row) * self.width + x;
            self.samples[start..start + N].try_into().unwrap()
        })
    }

    fn set(&mut self, x: usize, y: usize, block: &Block<N>) {
        for (y, row) in (y..).zip(block) {
            self.samples[y * self.width + x..][..N].copy_from_slice(row);
        }
    }
}

/// What the next block of a plane goes on from.
struct Edge<'a, const N: usize> {
    /// The last row of the block above.
    above: &'a mut [i32; N],
    /// The last sample of the last row to the left, if there is one.
    left: Option<i32>,
    /// How much the samples change from one to the next, for each row.
    steps: &'a mut [i32; N],
}

impl<const N: usize> Edge<'_, N> {
    /// Makes a block out of differences.
    fn add(&mut self, differences: Block<N>) -> Block<N> {
        let mut block = [[0; N]; N];
        let rows = block.iter_mut().zip(&mut *self.steps);
        for ((row, step), differences) in rows.zip(differences) {
            let places = row.iter_mut().zip(&mut *self.above);
            for ((sample, above), difference) in places.zip(differences) {
                *step = step.wrapping_add(difference);
                *above = above.wrapping_add(*step);
                *sample = *above;
            }
        }
        block
    }

    /// Goes on after a block that was made in another way.
    fn follow(&mut self, block: &Block<N>) {
        let mut last = self.above[N - 1];
        for (step, row) in self.steps.iter_mut().zip(block) {
            *step = row[N - 1].wrapping_sub(last);
            last = row[N - 1];
        }
        *self.above = block[N - 1];
    }

    /// The sum of the changes, which is how far the last row is from the one above.
    fn height(&self) -> i32 {
        self.steps
            .iter()
            .fold(0, |sum, &step| sum.wrapping_add(step))
    }

    /// Makes the changes of two rows the same.
    fn even_out(&mut self, row: usize) {
        let sum = self.steps[row].wrapping_add(self.steps[row + 1]);
        self.steps[row] = sum >> 1;
        self.steps[row + 1] = sum.wrapping_sub(sum >> 1);
    }

    /// Puts the first sample above between its neighbors.
    fn even_out_start(&mut self) {
        let left = self.left.unwrap_or(0).wrapping_sub(self.height());
        self.above[0] = left.wrapping_add(self.above[1]) >> 1;
    }
}

impl Edge<'_, 2> {
    /// Makes a block of chroma with a single difference.
    fn add_low(&mut self, difference: i32) -> Block<2> {
        self.even_out_start();
        self.even_out(0);
        self.add([[difference, 0], [0; 2]])
    }
}

impl Edge<'_, 4> {
    /// Makes a block of luma with four differences.
    fn add_low(&mut self, [a, b, c, d]: [i32; 4]) -> Block<4> {
        self.even_out_start();
        self.above[2] = self.above[1].wrapping_add(self.above[3]) >> 1;
        self.even_out(0);
        self.even_out(2);
        self.add([[a, 0, b, 0], [0; 4], [c, 0, d, 0], [0; 4]])
    }

    /// Makes a block of luma without any.
    fn add_none(&mut self) -> Block<4> {
        let height = self.height();
        let left = self.left.map_or(0, |left| left.wrapping_sub(height));
        let right = self.above[3];
        let width = right.wrapping_sub(left);
        *self.above = [
            left.wrapping_add(width >> 2),
            left.wrapping_add(width >> 1),
            right.wrapping_sub(width >> 2),
            right,
        ];
        let places = [
            height >> 2,
            height >> 1,
            height.wrapping_sub(height >> 2),
            height,
        ];
        let mut last = 0;
        *self.steps = places.map(|place| {
            let step = place.wrapping_sub(last);
            last = place;
            step
        });
        self.add([[0; 4]; 4])
    }
}

/// A picture with luma, and with how far red and blue are from it for 2x2 pixels.
struct Planes {
    luma: Plane<4>,
    /// For red and for blue.
    chroma: [Plane<2>; 2],
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    streams: [Stream; 7],
    last: Option<Planes>,
    is_damaged: bool,
}

impl Decoder {
    /// Returns whether it is a key frame, and the result.
    fn decode_picture(&mut self, data: &[u8]) -> Result<(bool, Result<()>)> {
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        if width % 4 > 0 || height % 4 > 0 {
            return Err(Error::Unsupported("sizes that do not fit the blocks"));
        }
        // All of it is in numbers of 32 bits with the least significant byte first.
        let words = data.as_chunks::<4>().0.iter();
        let data: Vec<u8> = words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect();
        let (header, mut data) = data.split_at_checked(40).ok_or(Error::UnexpectedEnd)?;
        if !matches!(header[..4], [0 | 1, 1, 0, 0]) {
            return Err(Error::Invalid("the start of the frame"));
        }
        for (index, stream) in self.streams.iter_mut().enumerate() {
            data = stream.read(data, index == KINDS)?;
        }
        let (across, down) = (width / 4, height / 4);
        if self.streams[KINDS].values.len() < across * down {
            return Err(Error::UnexpectedEnd);
        }
        let mut planes = Planes {
            luma: Plane::new(across, down),
            chroma: [(); 2].map(|_| Plane::new(across, down)),
        };
        let mut is_key = true;
        let result = self.decode_blocks(&mut planes, (across, down), &mut is_key);
        self.last = Some(planes);
        Ok((is_key, result))
    }

    fn decode_blocks(
        &mut self,
        planes: &mut Planes,
        (across, down): (usize, usize),
        is_key: &mut bool,
    ) -> Result<()> {
        let streams = &mut self.streams;
        let mut luma_above = vec![[0; 4]; across];
        let mut chroma_above = [(); 2].map(|_| vec![[0; 2]; across]);
        for y in 0..down {
            let mut luma_steps = [0; 4];
            let mut chroma_steps = [[0; 2]; 2];
            for x in 0..across {
                let left = x.checked_sub(1).map(|x| luma_above[x][3]);
                let mut luma = Edge {
                    above: &mut luma_above[x],
                    left,
                    steps: &mut luma_steps,
                };
                let mut all_steps = chroma_steps.iter_mut();
                let mut chroma = chroma_above.each_mut().map(|above| Edge {
                    left: x.checked_sub(1).map(|x| above[x][1]),
                    above: &mut above[x],
                    steps: all_steps.next().unwrap(),
                });

                let kind = streams[KINDS].take()?;
                let (luma, chroma) = match kind {
                    0..=3 => {
                        let chroma = match kind {
                            0 => {
                                let mut differences = [[[0; 2]; 2]; 2];
                                for place in 0..4 {
                                    for block in &mut differences {
                                        block[place / 2][place % 2] =
                                            streams[CHROMA_HIGH].take()?;
                                    }
                                }
                                let [red, blue] = &mut chroma;
                                [red.add(differences[0]), blue.add(differences[1])]
                            }
                            _ => {
                                let mut blocks = [[[0; 2]; 2]; 2];
                                for (block, edge) in blocks.iter_mut().zip(&mut chroma) {
                                    *block = edge.add_low(match kind {
                                        3 => 0,
                                        _ => streams[CHROMA_LOW].take()?,
                                    });
                                }
                                blocks
                            }
                        };
                        let block = match kind {
                            0 | 1 => {
                                let mut differences = [[0; 4]; 4];
                                for difference in differences.as_flattened_mut() {
                                    *difference = streams[LUMA_HIGH].take()?;
                                }
                                luma.add(differences)
                            }
                            2 => {
                                let mut differences = [0; 4];
                                for difference in &mut differences {
                                    *difference = streams[LUMA_LOW].take()?;
                                }
                                luma.add_low(differences)
                            }
                            _ => luma.add_none(),
                        };
                        (
                            block.map(|row| row.map(|sample| sample.clamp(0, 255))),
                            chroma,
                        )
                    }
                    4..=6 => {
                        *is_key = false;
                        let last = self.last.as_ref().ok_or(Error::Missing("a key frame"))?;
                        let (mut from_x, mut from_y) = (4 * x, 4 * y);
                        if kind == 6 {
                            let mut find = |from: usize, blocks: usize| {
                                let place = from as i64 + i64::from(streams[MOTION].take()?);
                                match place {
                                    0.. if place <= 4 * (blocks as i64 - 1) => Ok(place as usize),
                                    _ => Err(Error::Invalid("a vector out of the picture")),
                                }
                            };
                            from_x = find(from_x, across)?;
                            from_y = find(from_y, down)?;
                        }
                        let mut block = last.luma.block(from_x, from_y);
                        let chroma_x =
                            (2 * x).wrapping_add_signed((from_x as isize - 4 * x as isize) >> 1);
                        let chroma_y =
                            (2 * y).wrapping_add_signed((from_y as isize - 4 * y as isize) >> 1);
                        let mut blocks = last
                            .chroma
                            .each_ref()
                            .map(|plane| plane.block(chroma_x, chroma_y));
                        if kind == 4 {
                            let mut change = |sample: &mut i32| -> Result<()> {
                                *sample = sample.wrapping_add(streams[UPDATE].take()?);
                                Ok(())
                            };
                            for place in 0..4 {
                                for block in &mut blocks {
                                    change(&mut block[place / 2][place % 2])?;
                                }
                            }
                            block.as_flattened_mut().iter_mut().try_for_each(change)?;
                        }
                        luma.follow(&block);
                        for (edge, block) in chroma.iter_mut().zip(&blocks) {
                            edge.follow(block);
                        }
                        (block, blocks)
                    }
                    _ => return Err(Error::Invalid("the kind of a block")),
                };
                planes.luma.set(4 * x, 4 * y, &luma);
                for (plane, block) in planes.chroma.iter_mut().zip(&chroma) {
                    plane.set(2 * x, 2 * y, block);
                }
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

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let decoded = self.decode_picture(data);
        if decoded.is_err() {
            self.is_damaged = true;
        }
        let (is_key, result) = decoded?;
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let (Some(planes), Some((width, height))) = (&self.last, self.size) else {
            return result;
        };
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, 0)?;
        // Green is luma, and then come blue and red.
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let rows = plane.samples.chunks_exact_mut(width);
            for (y, (row, luma)) in rows
                .zip(planes.luma.samples.chunks_exact(width))
                .enumerate()
            {
                let pairs = row.iter_mut().zip(luma);
                if index == 0 {
                    pairs.for_each(|(sample, &luma)| *sample = luma.clamp(0, 255) as u8);
                    continue;
                }
                let chroma = &planes.chroma[2 - index].samples[y / 2 * (width / 2)..];
                for (x, (sample, luma)) in pairs.enumerate() {
                    *sample = luma.wrapping_add(chroma[x / 2]).clamp(0, 255) as u8;
                }
            }
        }
        show(picture, None, timestamp, (is_key, self.is_damaged), output);
        result
    }

    fn reset(&mut self) {
        self.streams = Default::default();
        self.last = None;
        self.is_damaged = false;
    }
}
