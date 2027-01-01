//! Snow, an experimental format of FFmpeg from 2004.
//!
//! What is left after the prediction is stored as wavelets. Blocks are predicted from up to eight
//! older pictures, and fade into each other.

mod motion;
#[cfg(test)]
mod random;
mod wavelet;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::ffv1::range::{EVEN, RangeCoder, States, Transitions};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};

use motion::{Filter, MOST};
use wavelet::Kind;

/// The most levels of wavelets.
const LEVELS: usize = 8;

/// The number for a quantiser of 1, which keeps every sample as it was.
const LOSSLESS: i32 = -128;

/// Quantisers out of 128. After 32 of them they double.
#[rustfmt::skip]
const QUANTS: [i32; 32] = [
    128, 131, 134, 137, 140, 143, 146, 149, 152, 156, 159, 162, 166, 170, 173, 177, 181, 185, 189,
    193, 197, 202, 206, 211, 215, 220, 225, 230, 235, 240, 245, 251,
];

/// What is stored of a quarter of a level.
#[derive(Clone)]
struct Band {
    quant: i32,
    states: [States; 31],
}

impl Band {
    const NEW: Band = Band {
        quant: 0,
        states: [[EVEN; 32]; 31],
    };
}

/// What headers say. They only change a part of it.
struct Setup {
    chroma: ChromaFormat,
    /// Whether all states start again with each picture.
    always_resets: bool,
    levels: usize,
    /// How many older pictures there can be to predict from.
    most_references: usize,
    kind: Kind,
    quant: i32,
    bias: i32,
    /// What vectors are multiplied with.
    vector_scale: i32,
    /// Whether blocks can be divided into four.
    has_small_blocks: bool,
    /// For luma and for chroma.
    filters: [Filter; 2],
    /// Four for each level of each plane.
    bands: Vec<Band>,
    states: States,
    block_states: Vec<u8>,
}

fn band_number(plane: usize, level: usize, part: usize) -> usize {
    4 * (LEVELS * plane + level) + part
}

/// The parts of a level. Only the smallest level has all four.
fn parts(level: usize) -> std::ops::Range<usize> {
    usize::from(level > 0)..4
}

impl Setup {
    fn new() -> Setup {
        Setup {
            chroma: ChromaFormat::Yuv420,
            always_resets: false,
            levels: 1,
            most_references: 1,
            kind: Kind::Long,
            quant: 0,
            bias: 0,
            vector_scale: 0,
            has_small_blocks: false,
            filters: [Filter::default(); 2],
            bands: vec![Band::NEW; band_number(3, 0, 0)],
            states: [EVEN; 32],
            block_states: vec![EVEN; 128 + 32 * 128],
        }
    }

    fn planes(&self) -> usize {
        match self.chroma {
            ChromaFormat::Gray => 1,
            _ => 3,
        }
    }

    fn start_again(&mut self) {
        for band in &mut self.bands {
            band.states = Band::NEW.states;
        }
        self.states.fill(EVEN);
        self.block_states.fill(EVEN);
        self.kind = Kind::Long;
        (self.quant, self.bias) = (0, 0);
        (self.vector_scale, self.has_small_blocks) = (0, false);
    }

    /// Reads a header. Returns whether this is a key frame.
    fn read(&mut self, coder: &mut RangeCoder, (width, height): (usize, usize)) -> Result<bool> {
        let is_key = coder.bit(&mut { EVEN });
        if is_key || self.always_resets {
            self.start_again();
        }
        if is_key {
            self.read_key(coder)?;
        } else {
            if coder.bit(&mut self.states[0]) {
                for plane in 0..self.planes().min(2) {
                    self.filters[plane] = self.read_filter(coder, self.filters[plane])?;
                }
            }
            if coder.bit(&mut self.states[0]) {
                self.levels = self.read_level_count(coder)?;
                self.read_quants(coder);
            }
        }
        let mut change = |value: i32| value.wrapping_add(coder.signed(&mut self.states));
        self.kind = match change(self.kind as i32) {
            0 => Kind::Long,
            1 => Kind::Short,
            _ => return Err(Error::Invalid("the kind of wavelets")),
        };
        self.quant = change(self.quant);
        self.vector_scale = change(self.vector_scale);
        self.bias = change(self.bias);
        let depth = change(self.has_small_blocks.into());
        self.has_small_blocks = depth == 1;
        if !matches!(depth, 0 | 1) || !(0..=256).contains(&self.vector_scale) {
            self.vector_scale = 0;
            return Err(Error::Invalid("the size of blocks or vectors"));
        }
        if !(-127..=127).contains(&self.bias) {
            self.bias = 0;
            return Err(Error::Invalid("the rounding"));
        }
        let (x, y) = self.chroma.shifts(1);
        if (width >> x).min(height >> y) >> (self.levels - 1) <= 1 {
            return Err(Error::Invalid("there are too many levels for the size"));
        }
        match coder.is_past_end() {
            true => Err(Error::UnexpectedEnd),
            false => Ok(is_key),
        }
    }

    fn read_key(&mut self, coder: &mut RangeCoder) -> Result<()> {
        if coder.unsigned(&mut self.states) != 0 {
            return Err(Error::Unsupported("another version"));
        }
        self.always_resets = coder.bit(&mut self.states[0]);
        // Wavelets over several pictures never came.
        coder.unsigned(&mut self.states);
        coder.unsigned(&mut self.states);
        self.levels = self.read_level_count(coder)?;
        self.chroma = match coder.unsigned(&mut self.states) {
            0 => {
                let mut shift = || coder.unsigned(&mut self.states);
                match (shift(), shift()) {
                    (0, 0) => ChromaFormat::Yuv444,
                    (1, 1) => ChromaFormat::Yuv420,
                    (2, 2) => ChromaFormat::Yuv410,
                    _ => return Err(Error::Invalid("the size of the chroma planes")),
                }
            }
            1 => ChromaFormat::Gray,
            _ => return Err(Error::Unsupported("these colors")),
        };
        // Neither did smaller pictures inside.
        coder.bit(&mut self.states[0]);
        self.most_references = match coder.unsigned(&mut self.states) {
            most @ 0..8 => most as usize + 1,
            _ => return Err(Error::Invalid("the number of older pictures")),
        };
        self.read_quants(coder);
        Ok(())
    }

    fn read_level_count(&mut self, coder: &mut RangeCoder) -> Result<usize> {
        match coder.unsigned(&mut self.states) as usize {
            levels @ 1..=LEVELS => Ok(levels),
            _ => Err(Error::Invalid("the number of levels")),
        }
    }

    /// Reads a filter. Weights that it does not have stay as they were.
    fn read_filter(&mut self, coder: &mut RangeCoder, mut filter: Filter) -> Result<Filter> {
        filter.is_diagonal = coder.bit(&mut self.states[0]);
        let count = coder.unsigned(&mut self.states);
        if count > 2 {
            return Err(Error::Invalid("the length of the filter"));
        }
        let mut first = 32;
        for index in (1..=count as usize + 1).rev() {
            let weight = coder.unsigned(&mut self.states);
            if weight > 127 {
                return Err(Error::Invalid("a weight of the filter"));
            }
            let weight = if index % 2 == 1 {
                -(weight as i32)
            } else {
                weight as i32
            };
            filter.weights[index] = weight as i8;
            first -= weight;
        }
        filter.weights[0] = first as i8;
        Ok(filter)
    }

    fn read_quants(&mut self, coder: &mut RangeCoder) {
        for plane in 0..self.planes() {
            let levels = 0..self.levels;
            for (level, part) in
                levels.flat_map(|level| parts(level).map(move |part| (level, part)))
            {
                let number = band_number(plane, level, part);
                self.bands[number].quant = match (plane, part) {
                    // Both planes of chroma have the same.
                    (2, _) => self.bands[band_number(1, level, part)].quant,
                    (_, 2) => self.bands[number - 1].quant,
                    _ => coder.signed(&mut self.states),
                };
            }
        }
    }
}

/// How a block is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    vector: [i16; 2],
    /// Which of the older pictures it is from.
    reference: u8,
    /// Used for all samples of an intra block.
    colors: [u8; 3],
    is_intra: bool,
    is_small: bool,
}

const NOTHING: Node = Node {
    vector: [0; 2],
    reference: 0,
    colors: [128; 3],
    is_intra: false,
    is_small: false,
};

/// The blocks of a picture.
struct Nodes {
    /// In the smallest size that the picture has.
    all: Vec<Node>,
    columns: usize,
    rows: usize,
    /// The number of samples of a side.
    size: usize,
}

/// The whole part of the logarithm, and 0 for 0.
fn log2(value: u32) -> usize {
    value.checked_ilog2().unwrap_or(0) as usize
}

fn middle(values: [i32; 3]) -> i32 {
    let [a, b, c] = values;
    a.max(b).min(a.min(b).max(c))
}

/// The 32 states from a place on.
fn states(all: &mut [u8], at: usize) -> &mut States {
    all[at..].first_chunk_mut().expect("there are enough")
}

struct NodeReader<'a, 'b> {
    nodes: Nodes,
    coder: &'a mut RangeCoder<'b>,
    states: &'a mut [u8],
    /// How many older pictures there are.
    references: usize,
    has_colors: bool,
}

impl NodeReader<'_, '_> {
    /// Reads a block. `is_part` is set for the small blocks of a divided one.
    fn read(&mut self, (x, y): (usize, usize), is_part: bool) -> Result<()> {
        // How many of the smallest blocks a side has.
        let size = match is_part {
            true => 1,
            false => 16 / self.nodes.size,
        };
        let columns = self.nodes.columns;
        let at = size * (y * columns + x);
        let all = &self.nodes.all;
        let left = if x > 0 { all[at - 1] } else { NOTHING };
        let above = if y > 0 { all[at - columns] } else { NOTHING };
        let corner = match x > 0 && y > 0 {
            true => all[at - columns - 1],
            false => left,
        };
        let has_right = y > 0 && (x + 1) * size < columns && (x % 2 == 0 || !is_part);
        let right = match has_right {
            true => all[at - columns + size],
            false => corner,
        };
        if !is_part && size == 2 {
            let small = |node: Node| usize::from(node.is_small);
            let context = 2 * small(left) + 2 * small(above) + small(corner) + small(right);
            if !self.coder.bit(&mut self.states[4 + context]) {
                for (right, down) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    self.read((2 * x + right, 2 * y + down), true)?;
                }
                return Ok(());
            }
        }
        let context = 1 + usize::from(left.is_intra) + usize::from(above.is_intra);
        let mut node = Node {
            is_small: is_part,
            is_intra: self.coder.bit(&mut self.states[context]),
            ..left
        };
        let near = [left, above, right];
        if node.is_intra {
            let count = if self.has_colors { 3 } else { 1 };
            for (index, color) in node.colors[..count].iter_mut().enumerate() {
                let change = self.coder.signed(states(self.states, 32 * (index + 1)));
                if !(-255..=255).contains(&change) {
                    return Err(Error::Invalid("the color of a block"));
                }
                *color = color.wrapping_add(change as u8);
            }
            node.reference = 0;
            node.vector = self.expected(near, 0);
        } else {
            let context = |node: Node| log2(2 * u32::from(node.reference));
            let context = context(left) + context(above);
            node.reference = match self.references {
                1 => 0,
                count => {
                    let states = states(self.states, 128 + 1024 + 32 * context);
                    let number = self.coder.unsigned(states);
                    if number as usize >= count {
                        return Err(Error::Invalid("the number of an older picture"));
                    }
                    number as u8
                }
            };
            node.vector = self.expected(near, node.reference);
            let others = 16 * usize::from(node.reference > 0);
            for (axis, value) in node.vector.iter_mut().enumerate() {
                let distance = left.vector[axis].abs_diff(above.vector[axis]);
                let context = log2(2 * u32::from(distance)) + others;
                let change = self.coder.signed(states(self.states, 128 + 32 * context));
                *value = value.wrapping_add(change as i16);
            }
        }
        for row in self.nodes.all[at..].chunks_mut(columns).take(size) {
            row[..size].fill(node);
        }
        Ok(())
    }

    /// The vector that a block probably has. Others are made longer if their picture is nearer.
    fn expected(&self, near: [Node; 3], reference: u8) -> [i16; 2] {
        [0, 1].map(|axis| {
            middle(near.map(|node| {
                let value = i32::from(node.vector[axis]);
                match self.references {
                    1 => value,
                    _ => {
                        let scale = 256 * (i32::from(reference) + 1);
                        (value * (scale / (i32::from(node.reference) + 1)) + 128) >> 8
                    }
                }
            })) as i16
        })
    }
}

/// How much a sample of a block counts, out of 256. The others are mirrored.
fn weight(size: usize, x: usize, y: usize) -> i32 {
    let all = 4 * size * size;
    (((2 * x + 1) * (2 * y + 1) * 64 + all / 2) / all * 4) as i32
}

/// Reads a number whose size is known to be about `size` bits. It can be negative.
fn read_level(coder: &mut RangeCoder, states: &mut States, size: i32) -> u32 {
    let mut value = 0;
    let mut size = size;
    while size < 28 && coder.bit(&mut states[(4 + size) as usize]) {
        value += 1 << size.max(0);
        size += 1;
    }
    for place in (0..size).rev() {
        value += u32::from(coder.bit(&mut states[(31 - place) as usize])) << place;
    }
    value
}

/// Reads the values of a band. The lowest bit is the sign. Large values are likely near others in
/// the band, or in the same place of the band one level below.
fn read_band(
    coder: &mut RangeCoder,
    states: &mut [States; 31],
    (width, height): (usize, usize),
    below: Option<(&[u16], usize)>,
) -> Result<Vec<u16>> {
    let mut values = vec![0; width * height];
    let mut runs = read_level(coder, &mut states[30], 0);
    let mut next_run = |coder: &mut RangeCoder, states: &mut States| match runs {
        0 => u32::MAX,
        _ => {
            runs -= 1;
            read_level(coder, states, 3)
        }
    };
    let mut run = next_run(coder, &mut states[1]);
    let mut is_damaged = false;
    for y in 0..height {
        let (before, row) = values.split_at_mut(y * width);
        let above = &before[(y.max(1) - 1) * width..];
        let below = below.and_then(|(values, width)| values.chunks(width).nth(y / 2));
        let below = below.unwrap_or_default();
        let (mut left, mut corner) = (0u32, 0u32);
        let get = |row: &[u16], x: usize| row.get(x).copied().map_or(0, u32::from);
        let mut up = get(above, 0);
        for (x, value) in row[..width].iter_mut().enumerate() {
            let right = get(above, x + 1);
            let other = get(below, x / 2);
            let context = if left | corner | up | right | other != 0 {
                let sum = 3 * (left >> 1) + (corner >> 1) + (up & !1) + (right >> 1) + (other >> 1);
                let context = log2(sum);
                coder.bit(&mut states[0][context]).then_some(context)
            } else if run == 0 {
                run = next_run(coder, &mut states[1]);
                Some(0)
            } else {
                run -= 1;
                None
            };
            let mut new = 0;
            if let Some(context) = context {
                let size = read_level(coder, &mut states[context + 2], context as i32 - 4);
                // The sign depends on the signs to the left and above.
                let sign = |value: u32| match value & 255 {
                    0 | 1 => 0,
                    value => 1 - 2 * (value as i32 & 1),
                };
                let sign = (20 + sign(left) + 3 * sign(up)) as usize;
                new = 2 * (size + 1) + u32::from(coder.bit(&mut states[0][sign]));
                if new > 0xffff {
                    is_damaged = true;
                    new = 1;
                }
                *value = new as u16;
            }
            (left, corner, up) = (new, up, right);
        }
        if coder.is_past_end() {
            return Err(Error::UnexpectedEnd);
        }
    }
    match is_damaged {
        true => Err(Error::Invalid("a value is too large")),
        false => Ok(values),
    }
}

/// Turns a quantiser into what values are multiplied with.
struct Scale {
    factor: i32,
    round: i32,
}

/// The values of a plane have four more bits than samples.
const MORE_BITS: u32 = 4;
const SCALE_BITS: u32 = 11;

impl Scale {
    fn new(setup: &Setup, band: &Band) -> Scale {
        let quant = setup.quant.saturating_add(band.quant).clamp(0, 512);
        let factor = QUANTS[quant as usize % 32] << (quant / 32);
        Scale {
            factor,
            round: setup.bias.wrapping_mul(factor) >> 3,
        }
    }

    fn apply(&self, value: u16) -> i16 {
        let size = i32::from(value >> 1);
        let size = size.wrapping_mul(self.factor).wrapping_add(self.round) >> SCALE_BITS;
        (if value & 1 == 1 {
            size.wrapping_neg()
        } else {
            size
        }) as i16
    }
}

/// The lowest band of all is predicted from its neighbors, and has its real size only after that.
fn put_lowest(
    values: &[u16],
    width: usize,
    samples: &mut [i16],
    stride: usize,
    scale: Option<Scale>,
) {
    let mut above = vec![0i16; width];
    for (y, (row, values)) in samples
        .chunks_mut(stride)
        .zip(values.chunks(width))
        .enumerate()
    {
        let (mut left, mut corner) = (0, 0);
        for (x, ((sample, above), &value)) in row.iter_mut().zip(&mut above).zip(values).enumerate()
        {
            let up = i32::from(*above);
            let expected = match (x, y) {
                (_, 0) => left,
                (0, _) => up,
                _ => middle([left, up, left + up - corner]),
            };
            let size = (value >> 1) as i16;
            let value = if value & 1 == 1 { -size } else { size };
            let value = (expected + i32::from(value)) as i16;
            corner = up;
            left = value.into();
            *above = value;
            *sample = match &scale {
                Some(scale) if value != 0 => {
                    let size = u32::from(value.unsigned_abs());
                    let size = size.wrapping_mul(scale.factor as u32);
                    let size = size.wrapping_add(scale.round as u32) >> SCALE_BITS;
                    (if value < 0 { size.wrapping_neg() } else { size }) as i16
                }
                _ => value,
            };
        }
    }
}

/// Reads a plane of wavelets and puts it together.
fn read_plane(
    setup: &mut Setup,
    coder: &mut RangeCoder,
    plane: usize,
    size: (usize, usize),
) -> Result<Vec<i16>> {
    let (width, height) = size;
    let is_lossless = setup.quant == LOSSLESS;
    let mut samples = vec![0; width * height];
    let mut last: [Vec<u16>; 4] = Default::default();
    let mut last_widths = [1; 4];
    for level in 0..setup.levels {
        let shift = setup.levels - level;
        // The size of the level with all four parts.
        let whole = [width, height].map(|size| size.div_ceil(1 << (shift - 1)));
        for part in parts(level) {
            let (right, down) = (part % 2, part / 2);
            let width_here = (whole[0] + 1 - right) / 2;
            let height_here = (whole[1] + 1 - down) / 2;
            let band = &mut setup.bands[band_number(plane, level, part)];
            let below = (level > 1 || level == 1 && part > 0).then_some(&last[part][..]);
            let below = below.map(|values| (values, last_widths[part]));
            let values = read_band(coder, &mut band.states, (width_here, height_here), below)?;
            let band = &setup.bands[band_number(plane, level, part)];
            let scale = (!is_lossless).then(|| Scale::new(setup, band));
            let stride = width << shift;
            let start = down * stride / 2 + right * whole[0].div_ceil(2);
            if part == 0 {
                put_lowest(&values, width_here, &mut samples, stride, scale);
                continue;
            }
            let scale = scale.unwrap_or(Scale {
                factor: 1 << SCALE_BITS,
                round: 0,
            });
            for (row, values) in samples[start..]
                .chunks_mut(stride)
                .zip(values.chunks(width_here))
            {
                for (sample, &value) in row.iter_mut().zip(values) {
                    *sample = if value == 0 { 0 } else { scale.apply(value) };
                }
            }
            last[part] = values;
            last_widths[part] = width_here;
        }
    }
    wavelet::compose(&mut samples, size, setup.kind, setup.levels);
    if is_lossless {
        for sample in &mut samples {
            *sample <<= MORE_BITS;
        }
    }
    Ok(samples)
}

fn finish(sum: i32) -> u8 {
    ((sum + (1 << (MORE_BITS - 1))) >> MORE_BITS).clamp(0, 255) as u8
}

/// Predicts a plane from older pictures, and adds what was stored.
fn predict_plane(
    setup: &Setup,
    nodes: &Nodes,
    references: &[&Plane<u8>],
    index: usize,
    stored: &[i16],
    plane: &mut Plane<u8>,
) {
    let (shift, _) = setup.chroma.shifts(index);
    let size = nodes.size >> shift;
    let filter = &setup.filters[index.min(1)];
    let scale = (2 * setup.vector_scale) >> shift;
    let weights: Vec<i32> = (0..size * size)
        .map(|at| weight(size, at % size, at / size))
        .collect();
    let (width, height) = (plane.width, plane.height);
    // Each square is where four blocks meet, half a block before the usual place.
    for down in 0..=nodes.rows {
        let top = (size * down) as i32 - (size / 2) as i32;
        let ys = top.max(0) as usize..height.min((top + size as i32) as usize);
        for right in 0..=nodes.columns {
            let left = (size * right) as i32 - (size / 2) as i32;
            let xs = left.max(0) as usize..width.min((left + size as i32) as usize);
            if xs.is_empty() || ys.is_empty() {
                continue;
            }
            let near = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(x, y)| {
                let column = (right + x).clamp(1, nodes.columns) - 1;
                let row = (down + y).clamp(1, nodes.rows) - 1;
                nodes.all[row * nodes.columns + column]
            });
            let predict = |node: Node| match node.is_intra {
                true => [[node.colors[index]; MOST]; MOST],
                false => {
                    let [x, y] = node.vector.map(|part| i32::from(part) * scale);
                    let place = (16 * xs.start as i32 + x, 16 * ys.start as i32 + y);
                    let reference = references[usize::from(node.reference)];
                    motion::predict(reference, filter, place, (xs.len(), ys.len()))
                }
            };
            let first = predict(near[0]);
            let is_same = near[1..].iter().all(|node| *node == near[0]);
            let blocks = match is_same {
                true => [first; 4],
                false => [first, predict(near[1]), predict(near[2]), predict(near[3])],
            };
            for (row, y) in ys.clone().enumerate() {
                let range = y * width + xs.start..y * width + xs.end;
                let line = (plane.samples[range.clone()].iter_mut()).zip(&stored[range]);
                let down = (y as i32 - top) as usize;
                for (column, (sample, &stored)) in line.enumerate() {
                    let right = (xs.start as i32 - left) as usize + column;
                    let (up, back) = (size - 1 - down, size - 1 - right);
                    let sum = weights[up * size + back] * i32::from(blocks[0][row][column])
                        + weights[up * size + right] * i32::from(blocks[1][row][column])
                        + weights[down * size + back] * i32::from(blocks[2][row][column])
                        + weights[down * size + right] * i32::from(blocks[3][row][column]);
                    *sample = finish((sum >> (8 - MORE_BITS)) + i32::from(stored));
                }
            }
        }
    }
}

/// A picture that later ones can be predicted from.
struct Reference {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    transitions: Transitions,
    setup: Setup,
    /// The last one comes first.
    references: VecDeque<Reference>,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            size: None,
            transitions: Transitions::default(),
            setup: Setup::new(),
            references: VecDeque::new(),
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.references.clear();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let (width, height) = size;
        check_size(width, height)?;
        let setup = &mut self.setup;
        let mut coder = RangeCoder::new(data, &self.transitions);
        let is_key = setup.read(&mut coder, size)?;
        if is_key {
            self.references.clear();
        }
        // Nothing is predicted from pictures before a key frame.
        let count = self.references.len().min(setup.most_references);
        if count == 0 && !is_key {
            return Err(Error::Missing("a frame to predict from"));
        }
        let nodes = match is_key {
            true => None,
            false => {
                let size = if setup.has_small_blocks { 8 } else { 16 };
                let [columns, rows] = [width, height].map(|side| side.div_ceil(16) * 16 / size);
                let mut reader = NodeReader {
                    nodes: Nodes {
                        all: vec![NOTHING; columns * rows],
                        columns,
                        rows,
                        size,
                    },
                    coder: &mut coder,
                    states: &mut setup.block_states,
                    references: count,
                    has_colors: setup.chroma != ChromaFormat::Gray,
                };
                for y in 0..height.div_ceil(16) {
                    for x in 0..width.div_ceil(16) {
                        reader.read((x, y), false)?;
                    }
                    if reader.coder.is_past_end() {
                        return Err(Error::UnexpectedEnd);
                    }
                }
                Some(reader.nodes)
            }
        };
        let planes = setup.planes();
        let mut picture = Picture::tight(width, height, setup.chroma, planes, 0)?;
        let mut result = Ok(());
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let size = (plane.width, plane.height);
            let stored = match result {
                Ok(()) => read_plane(setup, &mut coder, index, size),
                Err(_) => Ok(vec![0; size.0 * size.1]),
            };
            let stored = stored.unwrap_or_else(|error| {
                result = Err(error);
                vec![0; size.0 * size.1]
            });
            let Some(nodes) = &nodes else {
                for (sample, stored) in plane.samples.iter_mut().zip(stored) {
                    *sample = finish(i32::from(stored) + (128 << MORE_BITS));
                }
                continue;
            };
            let references = self.references.iter().take(count);
            let references: Vec<_> = references.map(|r| &r.picture.planes[index]).collect();
            predict_plane(setup, nodes, &references, index, &stored, plane);
        }
        let mut used = self.references.iter().take(count);
        let is_damaged = result.is_err() || used.any(|reference| reference.is_damaged);
        let picture = Arc::new(picture);
        self.references.truncate(setup.most_references - 1);
        self.references.push_front(Reference {
            picture: picture.clone(),
            is_damaged,
        });
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = is_key;
        info.is_damaged = is_damaged;
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.references.clear();
    }
}
