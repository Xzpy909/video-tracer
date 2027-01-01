//! MSA1. All values have arithmetic coding, with models that start anew in each picture.

use std::sync::Arc;

use super::super::Bytes;
use super::transform::{draw, matrix, predict};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::scan::ZIGZAG;

/// How often each value occurs.
#[derive(Clone)]
pub(super) struct Model {
    weights: Vec<u32>,
    /// The sum of all weights before a value, which makes 32768 in total. These are not always up
    /// to date.
    pub sums: Vec<u32>,
    total: u32,
    /// How many values there are between two updates, and how many are left until the next one.
    step: u32,
    left: u32,
}

impl Model {
    pub fn new(count: usize) -> Model {
        let mut model = Model {
            weights: vec![1; count],
            sums: vec![0; count],
            total: count as u32,
            step: 0,
            left: 0,
        };
        model.update();
        model.step = (count as u32 + 6) / 2;
        model.left = model.step;
        model
    }

    fn update(&mut self) {
        if self.total > 0x8000 {
            self.total = 0;
            for weight in &mut self.weights {
                *weight = weight.div_ceil(2);
                self.total += *weight;
            }
        }
        let scale = 0x8000_0000 / self.total;
        let mut sum = 0u32;
        for (own, weight) in self.sums.iter_mut().zip(&self.weights) {
            *own = sum.wrapping_mul(scale) >> 16;
            sum += weight;
        }
    }

    pub fn add(&mut self, value: usize) {
        self.weights[value] += 1;
        self.left -= 1;
        if self.left == 0 {
            self.total += self.step;
            self.update();
            self.step = (self.step * 5 / 4).min(8 * self.weights.len() as u32 + 48);
            self.left = self.step;
        }
    }
}

/// The same for a bit.
pub(super) struct BitModel {
    zeros: u32,
    total: u32,
    /// How often a 0 occurs, out of 8192.
    pub zero: u32,
    step: u32,
    left: u32,
}

impl BitModel {
    pub fn new() -> BitModel {
        BitModel {
            zeros: 1,
            total: 2,
            zero: 0x1000,
            step: 4,
            left: 4,
        }
    }

    pub fn add(&mut self, bit: bool) {
        self.zeros += u32::from(!bit);
        self.left -= 1;
        if self.left > 0 {
            return;
        }
        self.total += self.step;
        if self.total > 0x2000 {
            self.total = self.total.div_ceil(2);
            self.zeros = self.zeros.div_ceil(2);
            self.total += u32::from(self.total == self.zeros);
        }
        self.step = (self.step * 5 / 4).min(64);
        self.zero = self.zeros.wrapping_mul(0x8000_0000 / self.total) >> 18;
        self.left = self.step;
    }
}

/// Where the values come from.
pub(super) trait Coder {
    /// Reads a value of `1 << count`.
    fn bits(&mut self, count: u32) -> u32;

    fn symbol(&mut self, model: &mut Model) -> usize;

    fn bit(&mut self, model: &mut BitModel) -> bool;

    /// Fails if the data ends too early or cannot be right.
    fn check(&self) -> Result<()>;

    fn coefficient(&mut self, size: usize) -> i32 {
        match size {
            0 | 1 => size as i32,
            _ => (1 << (size - 1)) + self.bits(size as u32 - 1) as i32,
        }
    }

    /// Reads a number with its sign.
    fn number(&mut self, sizes: &mut Model) -> i32 {
        let size = self.symbol(sizes);
        let is_positive = size > 0 && self.bits(1) == 1;
        match (self.coefficient(size), is_positive) {
            (number, true) => number,
            (number, false) => -number,
        }
    }
}

/// How much of the interval there has to be.
pub(super) const LEAST: u32 = 1 << 24;

struct Reader<'a> {
    data: &'a [u8],
    range: u32,
    low: u32,
    is_damaged: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Reader<'a> {
        let (first, data) = data.split_at(data.len().min(4));
        Reader {
            data,
            range: u32::MAX,
            low: first
                .iter()
                .fold(0, |low, &byte| low << 8 | u32::from(byte)),
            is_damaged: false,
        }
    }

    fn take(&mut self, start: u32, size: u32) {
        self.low = self.low.wrapping_sub(start);
        self.range = size;
        while self.range < LEAST {
            self.range = (self.range << 8).max(1);
            self.low <<= 8;
            let byte = self.data.split_off_first();
            self.low |= byte.map_or(0, |&byte| byte.into());
            if byte.is_none() && self.low == 0 || self.low > self.range {
                self.is_damaged = true;
                self.low = 1;
            }
        }
    }
}

impl Coder for Reader<'_> {
    fn bits(&mut self, count: u32) -> u32 {
        let range = self.range >> count;
        let value = self.low / range;
        // The rest of the division belongs to the last value.
        let value = if count == 1 { value.min(1) } else { value };
        self.take(value * range, range);
        value
    }

    fn symbol(&mut self, model: &mut Model) -> usize {
        let range = self.range >> 15;
        let place = self.low / range;
        let value = model.sums.partition_point(|&sum| sum <= place) - 1;
        let start = model.sums[value] * range;
        let end = model
            .sums
            .get(value + 1)
            .map_or(self.range, |sum| sum * range);
        self.take(start, end - start);
        model.add(value);
        value
    }

    fn bit(&mut self, model: &mut BitModel) -> bool {
        let zero = model.zero * (self.range >> 13);
        let bit = self.low >= zero;
        match bit {
            true => self.take(zero, self.range - zero),
            false => self.take(0, zero),
        }
        model.add(bit);
        bit
    }

    fn check(&self) -> Result<()> {
        match self.is_damaged {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        }
    }
}

/// All that is known of a plane within a picture.
pub(super) struct Blocks {
    /// The size of a block.
    size: usize,
    /// How the last block was stored. There is a model for what follows each way.
    last: usize,
    ways: Vec<Model>,
    /// For blocks with a single value.
    value: i32,
    values: Model,
    /// For blocks with up to four values.
    others: Model,
    entries: Model,
    counts: Model,
    numbers: Vec<Model>,
    /// For blocks with a transform. There are 8x8 samples for each of the first coefficients.
    first: Vec<i32>,
    matrix: [i32; 64],
    first_sizes: Model,
    signs: BitModel,
    runs: Model,
    /// For blocks with means and differences.
    scale: i32,
    means: Model,
    differences: Model,
}

impl Blocks {
    /// `width` and `height` are those of the plane.
    pub fn new(quality: u8, is_chroma: bool, width: usize, height: usize) -> Blocks {
        Blocks {
            size: if is_chroma { 8 } else { 16 },
            last: 4,
            ways: vec![Model::new(5); 5],
            value: 0,
            values: Model::new(12),
            others: Model::new(256),
            entries: Model::new(256),
            counts: Model::new(3),
            numbers: vec![Model::new(5); 125],
            first: vec![0; (width / 8) * (height / 8)],
            matrix: matrix(quality, is_chroma),
            first_sizes: Model::new(12),
            signs: BitModel::new(),
            runs: Model::new(256),
            scale: 17 - 7 * i32::from(quality) / 50,
            means: Model::new(256),
            differences: Model::new(12),
        }
    }

    /// Reads a block into the plane. `x` and `y` count blocks, and `start` is where the first one
    /// is.
    pub fn read(
        &mut self,
        coder: &mut impl Coder,
        plane: &mut Plane<u8>,
        start: usize,
        (x, y): (usize, usize),
    ) -> Result<()> {
        let size = self.size;
        let stride = plane.width;
        let at = start + (y * stride + x) * size;
        self.last = coder.symbol(&mut self.ways[self.last]);
        match self.last {
            0 => {
                self.value = self.value.wrapping_add(coder.number(&mut self.values));
                for row in plane.samples[at..].chunks_mut(stride).take(size) {
                    row[..size].fill(self.value as u8);
                }
            }
            1 => self.read_few(coder, plane, at),
            2 => {
                let count = size / 8;
                for part in 0..count * count {
                    let (own_x, own_y) = (part % count, part / count);
                    let place = (x * count + own_x, y * count + own_y);
                    let mut block = self.read_coefficients(coder, stride / 8, place)?;
                    draw(&mut block, plane, at + 8 * (own_y * stride + own_x));
                }
            }
            3 => self.read_differences(coder, plane, at),
            _ => {}
        }
        coder.check()
    }

    /// Reads a block where most samples have one of up to four values.
    fn read_few(&mut self, coder: &mut impl Coder, plane: &mut Plane<u8>, at: usize) {
        let count = coder.symbol(&mut self.counts) + 2;
        let mut entries = [0; 4];
        for entry in &mut entries[..count] {
            *entry = coder.symbol(&mut self.entries) as u8;
        }
        let mut last = [0; 16];
        for row in plane.samples[at..].chunks_mut(plane.width).take(self.size) {
            let (mut before, mut above) = (0, 0);
            for (sample, last) in row.iter_mut().zip(&mut last[..self.size]) {
                let corner = std::mem::replace(&mut above, *last);
                before = coder.symbol(&mut self.numbers[before + 5 * above + 25 * corner]);
                *last = before;
                *sample = match entries.get(before) {
                    Some(&entry) => entry,
                    None => coder.symbol(&mut self.others) as u8,
                };
            }
        }
    }

    fn read_coefficients(
        &mut self,
        coder: &mut impl Coder,
        stride: usize,
        (x, y): (usize, usize),
    ) -> Result<[i32; 64]> {
        let mut block = [0; 64];
        let at = y * stride + x;
        let near = |back: usize| at.checked_sub(back).map_or(0, |at| self.first[at]);
        let near = [near(1), near(stride + 1), near(stride)];
        let first = coder.number(&mut self.first_sizes);
        let first = first.wrapping_add(predict((x, y), near));
        self.first[at] = first;
        block[0] = first.wrapping_mul(self.matrix[0]);
        let mut place = 1;
        while place < 64 {
            let (zeros, size) = match coder.symbol(&mut self.runs) {
                0 => return Ok(block),
                0xf0 => {
                    place += 16;
                    continue;
                }
                value => (value >> 4, value & 15),
            };
            place += zeros;
            if size == 0 || place >= 64 {
                return Err(Error::Invalid("the coefficients"));
            }
            let is_positive = coder.bit(&mut self.signs);
            let value = coder.coefficient(size);
            let to = usize::from(ZIGZAG[place]);
            block[to] = self.matrix[to] * if is_positive { value } else { -value };
            place += 1;
        }
        match place {
            64 => Ok(block),
            _ => Err(Error::Invalid("the coefficients")),
        }
    }

    /// Reads a block with a mean for each 2x2 samples, and then their differences.
    fn read_differences(&mut self, coder: &mut impl Coder, plane: &mut Plane<u8>, at: usize) {
        let (size, half) = (self.size, self.size / 2);
        let mut values = [0; 256];
        for y in 0..size {
            for x in 0..size {
                let value = match x < half && y < half {
                    true => coder.symbol(&mut self.means) as i32,
                    false => coder.number(&mut self.differences),
                };
                values[y * size + x] = value * self.scale;
            }
        }
        for y in 0..half {
            for x in 0..half {
                let first = y * size + x;
                let [a, b] = [first, first + half].map(|at| values[at]);
                let [c, d] = [first, first + half].map(|at| values[at + half * size]);
                let samples = [
                    (a - b) - (c - d),
                    (a + b) - (c + d),
                    (a - b) + (c - d),
                    (a + b) + (c + d),
                ];
                let to = at + 2 * (y * plane.width + x);
                for (index, sample) in samples.into_iter().enumerate() {
                    let to = to + index / 2 * plane.width + index % 2;
                    plane.samples[to] = sample.clamp(0, 255) as u8;
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// Empty after an error, until the next key frame.
    picture: Option<Arc<Picture<u8>>>,
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.picture = None;
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        if width % 16 != 0 || height % 16 != 0 {
            return Err(Error::Unsupported("parts of macroblocks at the edges"));
        }
        let mut data = Bytes(data);
        let kind = u32::from_be_bytes(data.array()?);
        if kind & !0x301 != 0 {
            return Err(Error::Invalid("the kind of picture"));
        }
        let is_key = kind & 1 == 0;
        data.take(6)?;
        let mut numbers = [0; 4];
        for number in &mut numbers {
            *number = usize::from(data.word()?);
        }
        let [x, y, own_width, own_height] = numbers;
        if x + own_width > width || y + own_height > height {
            return Err(Error::Invalid("the part that changes"));
        }
        if own_width % 16 != 0 || own_height % 16 != 0 {
            return Err(Error::Invalid("the part that changes"));
        }
        data.take(4)?;
        let quality = data.byte()?;
        if !(1..=100).contains(&quality) {
            return Err(Error::Invalid("the quality"));
        }
        data.take(4)?;
        if is_key && data.0.is_empty() {
            return Err(Error::UnexpectedEnd);
        }
        let mut picture = match self.picture.take() {
            Some(picture) => picture,
            None if is_key => Arc::new(Picture::new(width, height, ChromaFormat::Yuv420, 3, 128)?),
            None => return Err(Error::Missing("a key frame")),
        };
        let mut result = Ok(());
        if !data.0.is_empty() {
            let mut coder = Reader::new(data.0);
            let planes = &mut Arc::make_mut(&mut picture).planes;
            let mut blocks: [Blocks; 3] = std::array::from_fn(|index| {
                let plane = &planes[index];
                Blocks::new(quality, index > 0, plane.width, plane.height)
            });
            let places =
                (0..own_height / 16).flat_map(|y| (0..own_width / 16).map(move |x| (x, y)));
            result = places.into_iter().try_for_each(|place| {
                let mut all = blocks.iter_mut().zip(&mut *planes).enumerate();
                all.try_for_each(|(index, (blocks, plane))| {
                    let (x, y) = if index > 0 { (x / 2, y / 2) } else { (x, y) };
                    let start = y * plane.width + x;
                    blocks.read(&mut coder, plane, start, place)
                })
            });
        }
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = is_key;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(picture.clone());
        output.show(Frame { samples, info });
        if result.is_ok() {
            self.picture = Some(picture);
        }
        result
    }

    fn reset(&mut self) {
        self.picture = None;
    }
}
