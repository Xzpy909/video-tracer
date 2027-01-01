//! Arithmetic coding, which MSS1 and MSS2 do in different ways.

use crate::bits::BitReader;
use crate::error::{Error, Result};

/// How often each value occurs. Those that occur more often come first.
#[derive(Debug, Clone)]
pub(super) struct Model {
    /// The sum of all weights after this place.
    pub sums: Vec<u32>,
    /// The first one is always 0.
    weights: Vec<u32>,
    pub values: Vec<u8>,
    /// How large the sum can get, or nothing if that depends on the rarest value.
    most: Option<u32>,
}

impl Model {
    /// `most` is for each value.
    pub fn new(count: usize, most: Option<u32>) -> Model {
        let mut model = Model {
            sums: vec![0; count + 1],
            weights: vec![0; count + 1],
            values: vec![0; count + 1],
            most: most.map(|most| most * count as u32),
        };
        model.reset();
        model
    }

    pub fn reset(&mut self) {
        let count = self.values.len() - 1;
        for place in 0..=count {
            self.sums[place] = (count - place) as u32;
            self.weights[place] = u32::from(place > 0);
            self.values[place] = place.saturating_sub(1) as u8;
        }
    }

    /// Takes the value at a place, which then is a little more likely.
    pub fn take(&mut self, place: usize) -> usize {
        let value = self.values[place];
        let weight = self.weights[place];
        let first = (1..place).rev().take_while(|&i| self.weights[i] == weight);
        let first = first.last().unwrap_or(place);
        self.values.swap(place, first);
        self.weights[first] += 1;
        self.sums[..first].iter_mut().for_each(|sum| *sum += 1);
        let most = self.most.unwrap_or_else(|| {
            let rarest = 2 * self.weights[self.weights.len() - 1] - 1;
            ((rarest / 2 + 4 * self.sums[0]) / rarest).min(0x3fff)
        });
        while self.sums[0] > most {
            let mut sum = 0;
            for (own, weight) in self.sums.iter_mut().zip(&mut self.weights).rev() {
                *own = sum;
                *weight = weight.div_ceil(2);
                sum += *weight;
            }
        }
        value.into()
    }
}

pub(super) trait Coder {
    fn bit(&mut self) -> bool;

    /// Reads a number below `count`.
    fn number(&mut self, count: usize) -> usize;

    /// Reads a place in some sums. These go down to 0.
    fn place(&mut self, sums: &[u32]) -> usize;

    fn symbol(&mut self, model: &mut Model) -> usize {
        let place = self.place(&model.sums);
        model.take(place)
    }

    /// Fails if much more was taken than there is.
    fn check(&self) -> Result<()>;
}

/// The place for a value.
pub(super) fn find(sums: &[u32], value: u32) -> usize {
    let after = sums.iter().skip(1).position(|&sum| sum <= value);
    after.map_or(sums.len() - 1, |place| place + 1)
}

/// The interval has 16 bits, and there is a division for each value.
pub(super) struct Coder1<'a> {
    bits: BitReader<'a>,
    low: u32,
    high: u32,
    value: u32,
}

impl<'a> Coder1<'a> {
    pub fn new(data: &'a [u8]) -> Coder1<'a> {
        let mut bits = BitReader::new(data);
        Coder1 {
            low: 0,
            high: 0xffff,
            value: bits.take(16),
            bits,
        }
    }

    fn fill(&mut self) {
        loop {
            let middle = match (self.low, self.high) {
                (_, ..0x8000) => 0,
                (0x8000.., _) => 0x8000,
                (0x4000.., ..0xc000) => 0x4000,
                _ => return,
            };
            self.value = (self.value - middle) << 1 | self.bits.take(1);
            self.low = (self.low - middle) << 1;
            self.high = (self.high - middle) << 1 | 1;
        }
    }
}

impl Coder for Coder1<'_> {
    fn bit(&mut self) -> bool {
        let half = (self.high - self.low + 1) >> 1;
        let bit = 2 * self.value >= self.high + self.low;
        match bit {
            true => self.low += half,
            false => self.high = self.low + half - 1,
        }
        self.fill();
        bit
    }

    fn number(&mut self, count: usize) -> usize {
        let count = count as u32;
        let range = self.high - self.low + 1;
        let number = ((self.value - self.low + 1) * count - 1) / range;
        self.high = self.low + range * (number + 1) / count - 1;
        self.low += range * number / count;
        self.fill();
        number as usize
    }

    fn place(&mut self, sums: &[u32]) -> usize {
        let range = self.high - self.low + 1;
        let value = ((self.value - self.low + 1) * sums[0] - 1) / range;
        let place = find(sums, value);
        self.high = self.low + range * sums[place - 1] / sums[0] - 1;
        self.low += range * sums[place] / sums[0];
        self.fill();
        place
    }

    fn check(&self) -> Result<()> {
        // The last bits are left out if they are 0.
        let mut bits = self.bits.clone();
        bits.back_to(bits.position().saturating_sub(16));
        bits.check()
    }
}

/// The interval has 24 bits, and values are mapped to it without a division: some of them to one
/// number, and the others to two.
pub(super) struct Coder2<'a> {
    data: &'a [u8],
    at: usize,
    low: u32,
    high: u32,
    value: u32,
}

impl<'a> Coder2<'a> {
    pub fn new(data: &'a [u8]) -> Coder2<'a> {
        let mut coder = Coder2 {
            data,
            at: 0,
            low: 0,
            high: 0xff_ffff,
            value: 0,
        };
        coder.value = (0..3).fold(0, |value, _| value << 8 | coder.byte());
        coder
    }

    fn byte(&mut self) -> u32 {
        let byte = self.data.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        byte.into()
    }

    fn fill(&mut self) {
        while (self.high >> 15) - (self.low >> 15) < 2 {
            let change = match (self.low ^ self.high) & 0x1_0000 {
                0 => 0,
                _ => 0x8000,
            };
            self.high = ((self.high ^ change) & 0xffff) << 8 | 0xff;
            self.low = ((self.low ^ change) & 0xffff) << 8;
            self.value = ((self.value ^ change) & 0xffff) << 8 | self.byte();
        }
    }

    /// Reads a value below `count` and hands it to `find`, which gives the start and the end of
    /// the part that it is in.
    fn read<T>(&mut self, count: u32, find: impl FnOnce(u32) -> (T, u32, u32)) -> T {
        let range = self.high - self.low + 1;
        let scale = (range / count).ilog2();
        // Up to this one, each value has a single number.
        let split = 2 * (count << scale) - range;
        let value = self.value.wrapping_sub(self.low);
        let value = match value.checked_sub(split) {
            Some(more) => split + more / 2,
            None => value,
        };
        let (found, start, end) = find(value >> scale);
        let [start, end] = [start, end].map(|place| {
            let place = place << scale;
            place + place.saturating_sub(split)
        });
        self.high = self.low + end - 1;
        self.low += start;
        self.fill();
        found
    }

    /// What comes after the coded part.
    pub fn rest(&self) -> Result<&'a [u8]> {
        let difference = (self.high >> 16) - (self.low >> 16);
        // At least one, and as many as it takes to have 8 bits.
        let bits = 8 - difference.ilog2().min(7) as usize;
        let is_next = difference == 1;
        // The reader knows two bytes more than there are, and no others.
        let at = self.at.min(self.data.len() + 2);
        let used = (bits + 8 * at).div_ceil(8) - 3 + usize::from(is_next);
        self.data.get(used..).ok_or(Error::UnexpectedEnd)
    }
}

impl Coder for Coder2<'_> {
    fn bit(&mut self) -> bool {
        let half = (self.high - self.low + 1) >> 1;
        let bit = 2 * self.value >= self.high + self.low;
        match bit {
            true => self.low += half,
            false => self.high = self.low + half - 1,
        }
        self.fill();
        bit
    }

    fn number(&mut self, count: usize) -> usize {
        let number = self.read(count as u32, |number| (number, number, number + 1));
        number as usize
    }

    fn place(&mut self, sums: &[u32]) -> usize {
        self.read(sums[0], |value| {
            let place = find(sums, value);
            (place, sums[place], sums[place - 1])
        })
    }

    fn check(&self) -> Result<()> {
        match self.at <= self.data.len() + 6 {
            true => Ok(()),
            false => Err(Error::UnexpectedEnd),
        }
    }
}
