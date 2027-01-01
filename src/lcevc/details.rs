//! The differences that are added to a picture.

use super::entropy::{Chunk, Coefficients, Signals};
use super::header::{Chunks, Details, Scale, Settings};
use crate::error::Result;
use crate::picture::Plane;

/// Signals can stand for blocks of this size.
const GROUP: usize = 32;

/// How numbers in the stream become coefficients.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Steps {
    sizes: [i32; 16],
    offsets: [i32; 16],
}

impl Steps {
    /// For one of the two layers. `is_changed` stands for blocks that change the memory.
    fn new(
        settings: &Settings,
        details: &Details,
        layer: usize,
        plane: usize,
        is_changed: bool,
    ) -> Steps {
        let mut step = details.steps[layer];
        if plane > 0 && layer == 0 {
            step = ((step * settings.chroma_factor) >> 6).clamp(1, 32767);
        }
        if is_changed && layer == 0 && settings.has_memory && !details.is_fresh {
            let less = (settings.memory_factor * 257).min(1 << 15) as i32;
            step = ((((1 << 16) - less) * step) >> 16).clamp(1, 32767);
        }
        let mut steps = Steps::default();
        for (place, factor) in details.matrices[layer].iter().enumerate() {
            let size = i64::from(*factor) * i64::from(step) + (1 << 16);
            let size = ((size.min(3 << 16) * i64::from(step)) >> 16).clamp(1, 32767) as i32;
            (steps.sizes[place], steps.offsets[place]) = adjust(size, step, details.offset);
        }
        steps
    }

    fn apply(&self, coefficients: &[i16; 16]) -> [i32; 16] {
        std::array::from_fn(|i| {
            let value = i32::from(coefficients[i]);
            let moved = value * self.sizes[i] + value.signum() * self.offsets[i];
            moved.clamp(-32768, 32767)
        })
    }
}

/// Changes the size of a step a little, and finds how far to move the coefficients.
fn adjust(size: i32, step: i32, offset: Option<(i32, bool)>) -> (i32, i32) {
    let wide = i64::from(size);
    let mut moved = 0;
    if let Some((offset, is_same)) = offset
        && offset > 0
    {
        let offset = i64::from(offset) << if is_same { 9 } else { 11 };
        let sum = logarithm(size, -5242, true) + offset + logarithm(step, 5242, true);
        moved = (sum * wide) >> 16;
    }
    let change = match offset {
        None => (99_614 + logarithm(size, -5242, false)) * wide * wide / (1 << 31),
        Some((_, false)) => moved * wide / 32768,
        Some((_, true)) => 0,
    };
    let size = (wide + change).clamp(1, 32767);
    let zone = match step {
        ..=16 => i64::from(step >> 1),
        _ => (((1 << 16) - ((39 * size + 126_484) >> 1)) * size) >> 16,
    };
    let offset = match offset {
        Some((_, true)) => moved - zone,
        _ => -zone,
    };
    (size as i32, offset.clamp(-32768, 32767) as i32)
}

/// The natural logarithm with 12 bits after the point, times `scale` / 4096. It uses whole
/// numbers, so that all decoders get the same.
fn logarithm(number: i32, scale: i64, is_toward_zero: bool) -> i64 {
    const ONE: i64 = 1 << 33;
    const LN_2: i64 = 5_954_088_943;
    let number = i64::from(number);
    // The nearest power of two, and the series for the rest.
    let mut power = number.ilog2();
    if number * number >= 2 << (2 * power) {
        power += 1;
    }
    let near = 1_i64 << power;
    let ratio = (number - near) * ONE / (number + near);
    let square = ratio * ratio / ONE;
    let (mut term, mut sum) = (ratio, ratio);
    for place in 1..5 {
        term = term * square / ONE;
        sum += term / (2 * place + 1);
    }
    let result = ((i64::from(power) * LN_2 + 2 * sum) >> 21) * scale;
    match is_toward_zero {
        true => result / 4096,
        false => result >> 12,
    }
}

/// Turns four coefficients into four samples: of a square, or of two pairs side by side.
fn transform_small(c: [i32; 4], is_wide: bool) -> [i32; 4] {
    let [a, h, v, d] = c;
    let samples = match is_wide {
        true => [a + h + v, a - h - v, d + h - v, d - h + v],
        false => [a + h + v + d, a - h + v - d, a + h - v - d, a - h - v + d],
    };
    samples.map(limit)
}

/// Turns 16 coefficients into 4x4 samples.
fn transform_large(c: &[i32; 16], is_wide: bool) -> [i32; 16] {
    let mut samples = [0; 16];
    let groups: [[i32; 4]; 4] = std::array::from_fn(|i| {
        let [a, b, c, d] = [0, 1, 2, 3].map(|j| c[4 * i + j]);
        [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d]
    });
    for (number, row) in samples.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let [a, h, v, d] = groups.map(|group| group[number]);
        *row = match is_wide {
            true => [a + h + d, a - h - d, h + v - d, v - h + d].map(limit),
            false => [a + h + v + d, a - h + v - d, a + h - v - d, a - h - v + d].map(limit),
        };
    }
    // They are in groups of 2x2 until here.
    std::array::from_fn(|i| {
        let (x, y) = (i % 4, i / 4);
        samples[8 * (y / 2) + 4 * (x / 2) + 2 * (y % 2) + x % 2]
    })
}

fn limit(value: i32) -> i32 {
    value.clamp(-32768, 32767)
}

/// Decodes the details of a plane, and adds them to it. Returns the first mistake, but goes on
/// with the other tiles.
pub fn add(
    target: &mut Plane<i16>,
    settings: &Settings,
    details: &Details,
    chunks: &Chunks,
    (layer, plane): (usize, usize),
    version: u8,
) -> Result<()> {
    let steps =
        [true, false].map(|is_changed| Steps::new(settings, details, layer, plane, is_changed));
    let count = settings.coefficients();
    let signals = if layer == 0 { &chunks.signals[..] } else { &[] };
    let coefficients = &chunks.coefficients[layer];
    let tiles = signals.len().max(coefficients.len() / count);
    let mut result = Ok(());
    for number in 0..tiles {
        let coefficients = coefficients.get(number * count..).unwrap_or(&[]);
        let coefficients = &coefficients[..count.min(coefficients.len())];
        let signals = signals.get(number).copied().unwrap_or_default();
        if signals.data.is_empty() && coefficients.iter().all(|chunk| chunk.data.is_empty()) {
            continue;
        }
        let tile = Tile {
            settings,
            steps: &steps,
            layer,
            has_edges: layer == 1 && details.has_edges && settings.is_large,
            place: settings.tile(layer, plane, number),
        };
        result = result.and(tile.decode(target, coefficients, signals, version));
    }
    result
}

struct Tile<'a> {
    settings: &'a Settings,
    /// For blocks that change the memory, and for those that start again.
    steps: &'a [Steps; 2],
    layer: usize,
    has_edges: bool,
    /// Where it starts, and its size.
    place: ((usize, usize), (usize, usize)),
}

/// The coefficients of a tile.
struct Source<'a> {
    parts: Vec<Option<Coefficients<'a>>>,
    /// The next block with a coefficient, for each of them.
    next: [u32; 16],
    /// The first of these.
    first: u32,
    number: u32,
    user_bits: u32,
}

impl Source<'_> {
    /// The coefficients of the next block, if any is not zero.
    fn read(&mut self) -> Result<Option<[i16; 16]>> {
        let number = self.number;
        self.number += 1;
        if number != self.first {
            return Ok(None);
        }
        let mut coefficients = [0; 16];
        self.first = u32::MAX;
        for (place, part) in self.parts.iter_mut().enumerate() {
            let next = &mut self.next[place];
            if let Some(part) = part {
                if *next == number {
                    let (value, zeros) = part.next()?;
                    coefficients[place] = value;
                    *next = number.saturating_add(zeros + 1);
                }
                self.first = self.first.min(*next);
            }
        }
        if coefficients == [0; 16] {
            return Ok(None);
        }
        if self.user_bits > 0 {
            let value = &mut coefficients[if self.parts.len() == 16 { 5 } else { 1 }];
            let rest = *value as u16 >> self.user_bits;
            let size = (rest >> 1) as i16;
            *value = if rest & 1 != 0 { -size } else { size };
        }
        Ok(Some(coefficients))
    }
}

/// Which blocks start again, and do not change the memory.
struct Starts<'a> {
    signals: Option<Signals<'a>>,
    is_start: bool,
    /// How many more blocks have the same signal.
    left: u32,
    /// How many more groups start again as a whole.
    groups: u32,
    has_groups: bool,
}

impl Starts<'_> {
    fn load(&mut self) -> Result<()> {
        if self.left == 0 {
            (self.is_start, self.left) = match &mut self.signals {
                Some(signals) => signals.next()?,
                None => (false, u32::MAX),
            };
        }
        Ok(())
    }

    /// Whether all of the next group starts again.
    fn group(&mut self) -> Result<bool> {
        if self.groups == 0 {
            self.load()?;
            if self.is_start && self.has_groups {
                self.groups = std::mem::take(&mut self.left);
            }
        }
        let is_whole = self.groups > 0;
        self.groups -= u32::from(is_whole);
        Ok(is_whole)
    }

    fn block(&mut self) -> Result<bool> {
        self.load()?;
        self.left -= 1;
        Ok(self.is_start)
    }
}

impl Tile<'_> {
    fn decode(
        &self,
        target: &mut Plane<i16>,
        coefficients: &[Chunk],
        signals: Chunk,
        version: u8,
    ) -> Result<()> {
        let parts = coefficients.iter();
        let parts = parts.map(|chunk| Coefficients::new(chunk, version));
        let mut source = Source {
            parts: parts.collect::<Result<_>>()?,
            next: [0; 16],
            first: 0,
            number: 0,
            user_bits: if self.layer == 1 {
                self.settings.user_bits
            } else {
                0
            },
        };
        let mut starts = Starts {
            signals: match self.settings.has_memory {
                true => Signals::new(&signals, version)?,
                false => None,
            },
            is_start: false,
            left: 0,
            groups: 0,
            has_groups: self.settings.has_block_signals,
        };
        let (_, size) = self.place;
        let block = self.settings.block();
        let group = match self.settings.has_groups() {
            true => (GROUP, GROUP),
            false => size,
        };
        for top in (0..size.1).step_by(group.1) {
            for left in (0..size.0).step_by(group.0) {
                let is_whole = starts.group()?;
                for y in (top..size.1.min(top + group.1)).step_by(block) {
                    for x in (left..size.0.min(left + group.0)).step_by(block) {
                        let is_start = is_whole || starts.block()?;
                        let coefficients = source.read()?;
                        self.block(target, (x, y), is_start, coefficients);
                    }
                }
            }
        }
        Ok(())
    }

    fn block(
        &self,
        target: &mut Plane<i16>,
        (x, y): (usize, usize),
        is_start: bool,
        coefficients: Option<[i16; 16]>,
    ) {
        if coefficients.is_none() && !is_start {
            return;
        }
        let is_wide = self.settings.scales[self.layer] == Scale::Width;
        let mut samples = [0; 16];
        if let Some(coefficients) = coefficients {
            let coefficients = self.steps[usize::from(is_start)].apply(&coefficients);
            if self.settings.is_large {
                samples = transform_large(&coefficients, is_wide);
                if self.has_edges {
                    self.weaken(&mut samples);
                }
            } else {
                let [a, b, c, d, ..] = coefficients;
                samples[..4].copy_from_slice(&transform_small([a, b, c, d], is_wide));
            }
        }
        let size = self.settings.block();
        let (start, _) = self.place;
        let at = (start.1 + y) * target.width + start.0 + x;
        let rows = target.samples[at..].chunks_mut(target.width);
        for (row, samples) in rows.zip(samples.chunks_exact(size)).take(size) {
            for (target, sample) in row.iter_mut().zip(samples) {
                let old = if is_start { 0 } else { i32::from(*target) };
                *target = limit(old + sample) as i16;
            }
        }
    }

    /// Makes the differences at the edges of a block smaller.
    fn weaken(&self, samples: &mut [i32; 16]) {
        let [corner, side] = self.settings.edges;
        for (number, sample) in samples.iter_mut().enumerate() {
            let is_edge = [number % 4, number / 4].map(|place| place == 0 || place == 3);
            let factor = match is_edge {
                [true, true] => corner,
                [false, false] => 16,
                _ => side,
            };
            *sample = (factor * *sample) >> 4;
        }
    }
}
