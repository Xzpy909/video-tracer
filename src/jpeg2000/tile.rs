//! Tiles: how they are divided into bands and blocks, and which data belongs to which block.

use super::block::{self, Segment, Style};
use super::fast;
use super::wavelet;
use crate::error::{Error, Result};
use crate::parallel::for_each;

/// A part of a picture, without the last column and row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Area {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Area {
    pub fn width(&self) -> usize {
        self.x1.saturating_sub(self.x0) as usize
    }

    pub fn height(&self) -> usize {
        self.y1.saturating_sub(self.y0) as usize
    }

    fn is_empty(&self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    /// Does the same with the sides at the left and right, and with those above and below.
    pub fn map(self, x: impl Fn(u32) -> u32, y: impl Fn(u32) -> u32) -> Area {
        Area {
            x0: x(self.x0),
            y0: y(self.y0),
            x1: x(self.x1),
            y1: y(self.y1),
        }
    }

    /// The part that is in both.
    pub fn and(self, other: Area) -> Area {
        Area {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

/// Divides by a power of two, and rounds up.
fn shrink(value: u32, power: u32) -> u32 {
    ((u64::from(value) + ((1 << power) - 1)) >> power) as u32
}

/// How a component of a tile is stored.
#[derive(Debug, Clone, Default)]
pub(super) struct Coding {
    /// How many times the picture was made smaller.
    pub steps: u32,
    /// Width and height of blocks, as powers of two like the next.
    pub block: (u32, u32),
    /// Width and height of precincts for each size of the picture.
    pub precincts: Vec<(u32, u32)>,
    pub style: Style,
    /// It uses the wavelet without losses.
    pub is_whole: bool,
}

/// How large the steps between two values are.
#[derive(Debug, Clone, Default)]
pub(super) struct Quantization {
    /// How many bits more there can be.
    pub guard: u32,
    /// A power of two and a part of 2048 for each band.
    pub bands: Vec<(u32, u32)>,
    pub has_steps: bool,
}

/// A part of the order of the packets.
#[derive(Debug, Clone, Copy)]
pub(super) struct Order {
    pub kind: u8,
    pub first_level: u32,
    pub last_level: u32,
    pub first_component: usize,
    pub last_component: usize,
    pub layers: u32,
}

/// A tree of numbers, where each one is the smallest of up to four below it.
struct Tree {
    /// For each number a limit that it is not below, and whether it is the number.
    nodes: Vec<(u32, bool)>,
    /// Where each row of the tree starts, from the largest to the smallest, and its width.
    rows: Vec<(usize, usize)>,
}

impl Tree {
    fn new(mut width: usize, mut height: usize) -> Tree {
        let (mut size, mut rows) = (0, Vec::new());
        loop {
            rows.push((size, width));
            size += width * height;
            if width * height <= 1 {
                break;
            }
            (width, height) = (width.div_ceil(2), height.div_ceil(2));
        }
        Tree {
            nodes: vec![(0, false); size],
            rows,
        }
    }

    /// The number, or `limit` if it is not below that.
    fn read(&mut self, bits: &mut Bits, x: usize, y: usize, limit: u32) -> Result<u32> {
        let mut value = 0;
        for (row, &(start, width)) in self.rows.iter().enumerate().rev() {
            let node = &mut self.nodes[start + (y >> row) * width + (x >> row)];
            node.0 = node.0.max(value);
            while node.0 < limit && !node.1 {
                match bits.read(1)? {
                    0 => node.0 += 1,
                    _ => node.1 = true,
                }
            }
            value = node.0;
        }
        Ok(value.min(limit))
    }
}

/// Reads the headers of packets.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    byte: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            at: 0,
            byte: 0,
            left: 0,
        }
    }

    fn read(&mut self, count: u32) -> Result<u32> {
        let mut value = 0;
        for _ in 0..count {
            if self.left == 0 {
                // The byte after one with 255 has only 7 bits.
                self.left = if self.byte == 0xff { 7 } else { 8 };
                self.byte = *self.data.get(self.at).ok_or(Error::UnexpectedEnd)?;
                self.at += 1;
            }
            self.left -= 1;
            value = value << 1 | u32::from(self.byte) >> self.left & 1;
        }
        Ok(value)
    }

    /// Where the next byte is.
    fn end(self) -> usize {
        self.at + usize::from(self.byte == 0xff)
    }

    fn read_passes(&mut self) -> Result<u32> {
        for (count, first) in [(1, 1), (1, 2), (2, 3), (5, 6)] {
            let value = self.read(count)?;
            if value < (1 << count) - 1 {
                return Ok(first + value);
            }
        }
        Ok(37 + self.read(7)?)
    }
}

/// How a block is stored in HTJ2K.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// As before.
    Usual,
    /// Nothing but passes without data so far, which both kinds can have.
    Unknown,
    /// The size of the data for the first pass, and the one for the others.
    Fast(usize, usize),
}

pub(super) struct Block {
    /// Where it is in the component.
    x: usize,
    y: usize,
    pub width: usize,
    pub height: usize,
    /// How many bits are zero everywhere, if the block is there.
    pub skipped: Option<u32>,
    /// How many bits a size has at least.
    size_bits: u32,
    passes: u32,
    data: Vec<u8>,
    segments: Vec<Segment>,
    kind: Kind,
}

/// What a packet has for a block.
struct Part {
    band: usize,
    block: usize,
    passes: u32,
    size: usize,
}

impl Block {
    /// Reads how much data there is for some passes.
    fn read_sizes(
        &mut self,
        bits: &mut Bits,
        style: Style,
        mut passes: u32,
        mut add: impl FnMut(u32, usize),
    ) -> Result<()> {
        while bits.read(1)? != 0 {
            self.size_bits += 1;
        }
        if self.size_bits > 24 {
            return Err(Error::Invalid("the size of a block"));
        }
        if self.kind != Kind::Usual {
            return self.read_fast_sizes(bits, style, passes, add);
        }
        while passes > 0 {
            let most = |number: usize| match number {
                _ if style.has_single_passes() => 1,
                _ if !style.is_plain() => u32::MAX,
                0 => 10,
                number => 1 + number as u32 % 2,
            };
            let number = self.segments.len();
            if (self.segments.last()).is_none_or(|last| last.passes >= most(number - 1)) {
                self.segments.push(Segment::default());
            }
            let most = most(self.segments.len() - 1);
            let Some(segment) = self.segments.last_mut() else {
                break;
            };
            let count = passes.min(most - segment.passes);
            let size = bits.read(self.size_bits + count.ilog2())? as usize;
            segment.passes += count;
            segment.size += size;
            self.passes += count;
            passes -= count;
            add(count, size);
        }
        Ok(())
    }

    fn read_fast_sizes(
        &mut self,
        bits: &mut Bits,
        style: Style,
        passes: u32,
        mut add: impl FnMut(u32, usize),
    ) -> Result<()> {
        if let Kind::Fast(_, others) = &mut self.kind {
            let left = 2 - (self.passes + 2) % 3;
            if passes > left {
                return Err(Error::Unsupported("several sets of passes in HTJ2K"));
            }
            let size = bits.read(self.size_bits + passes.ilog2())? as usize;
            *others += size;
            self.passes += passes;
            add(passes, size);
            return Ok(());
        }
        // The last of each three passes before the others is one that can be the first.
        let others = (self.passes + passes - 1) % 3;
        let first = if passes > others {
            passes - others
        } else {
            passes
        };
        let count = self.size_bits + first.ilog2();
        let mut size = bits.read(count)?;
        let is_fast = passes > others
            && size > 0
            && (!style.is_mixed() || self.size_bits > 3 && size > 1 && size >> (count - 1) == 0);
        self.passes += passes;
        if is_fast {
            add(first, size as usize);
            let mut rest = 0;
            if others > 0 {
                rest = bits.read(self.size_bits + others.ilog2())? as usize;
                add(others, rest);
            }
            self.kind = Kind::Fast(size as usize, rest);
            return Ok(());
        }
        // It looks like one of the usual kind.
        let more = passes.ilog2() - first.ilog2();
        size = size << more | bits.read(more)?;
        if size > 0 {
            if !style.is_mixed() {
                return Err(Error::Invalid("the size of a block"));
            }
            self.kind = Kind::Usual;
            self.segments.push(Segment {
                passes: self.passes,
                size: size as usize,
            });
            add(passes, size as usize);
        }
        Ok(())
    }

    /// Removes the passes of a part without data.
    fn drop_part(&mut self, part: &Part) {
        if let (Kind::Usual, Some(segment)) = (self.kind, self.segments.last_mut()) {
            segment.passes -= part.passes.min(segment.passes);
            segment.size -= part.size.min(segment.size);
            if segment.passes == 0 {
                self.segments.pop();
            }
        }
    }

    /// The coefficients with the sign as the highest bit, and whether they are fine.
    fn decode(&self, style: Style, orientation: usize) -> (Vec<u32>, bool) {
        let size = (self.width, self.height);
        let empty = || vec![0; self.width * self.height];
        let Some(skipped) = self.skipped else {
            return (empty(), true);
        };
        match self.kind {
            Kind::Unknown => (empty(), true),
            Kind::Fast(first, others) => {
                let has_all = self.data.len() >= first + others;
                let passes = match has_all {
                    true => self.passes,
                    false => self.passes - (self.passes - 1) % 3,
                };
                let causal = style.is_causal();
                match fast::decode(&self.data, first, passes, causal, size, skipped) {
                    Ok(samples) => (samples, has_all),
                    Err(_) => (empty(), false),
                }
            }
            Kind::Usual => {
                let has_one = !style.has_single_passes() && self.segments.len() < 2;
                if self.data.is_empty() && has_one {
                    return (empty(), true);
                }
                let segments = &self.segments;
                block::decode(&self.data, segments, style, orientation, size, skipped)
            }
        }
    }
}

/// The blocks of a band in a precinct.
pub(super) struct Group {
    pub columns: usize,
    /// In which packet a block is for the first time, and how many bits it leaves out.
    layers: Tree,
    skipped: Tree,
    pub blocks: Vec<Block>,
}

pub(super) struct Band {
    /// 1 if it has the details from left to right, 2 for those from top to bottom, 3 for both.
    orientation: usize,
    area: Area,
    /// Where it is in the component.
    x: usize,
    y: usize,
    /// How many bits the coefficients have, and how large one step is.
    pub bits: u32,
    step: f32,
}

impl Band {
    /// Makes the blocks in a part of the band.
    fn group(&self, area: Area, (width, height): (u32, u32), coding: &Coding) -> Group {
        let area = area.and(self.area);
        let (mut columns, mut rows) = (0, 0);
        let (first_x, first_y) = (area.x0 >> width, area.y0 >> height);
        if !area.is_empty() {
            columns = shrink(area.x1, width) - first_x;
            rows = shrink(area.y1, height) - first_y;
        }
        let mut blocks = Vec::new();
        for y in first_y..first_y + rows {
            for x in first_x..first_x + columns {
                let block = Area {
                    x0: x << width,
                    y0: y << height,
                    x1: (x + 1) << width,
                    y1: (y + 1) << height,
                };
                let block = block.and(area);
                blocks.push(Block {
                    x: self.x + (block.x0 - self.area.x0) as usize,
                    y: self.y + (block.y0 - self.area.y0) as usize,
                    width: block.width(),
                    height: block.height(),
                    skipped: None,
                    size_bits: 3,
                    passes: 0,
                    data: Vec::new(),
                    segments: Vec::new(),
                    kind: if coding.style.is_fast() {
                        Kind::Unknown
                    } else {
                        Kind::Usual
                    },
                });
            }
        }
        let (columns, rows) = (columns as usize, rows as usize);
        Group {
            columns,
            layers: Tree::new(columns, rows),
            skipped: Tree::new(columns, rows),
            blocks,
        }
    }
}

/// A part of a level, whose blocks come together in packets.
#[derive(Default)]
pub(super) struct Precinct {
    /// How many packets there were.
    layers: u32,
    /// The bands, from the first packet on that has something.
    groups: Vec<Group>,
}

impl Precinct {
    /// Reads the header of a packet, and returns its size.
    fn read_header(
        &mut self,
        bands: &[Band],
        (style, shift): (Style, u32),
        layer: u32,
        data: &[u8],
        parts: &mut Vec<Part>,
    ) -> Result<usize> {
        let mut bits = Bits::new(data);
        if bits.read(1)? == 0 {
            return Ok(bits.end());
        }
        for (number, (group, band)) in self.groups.iter_mut().zip(bands).enumerate() {
            for (index, block) in group.blocks.iter_mut().enumerate() {
                let (x, y) = (index % group.columns, index / group.columns);
                let is_included = if block.skipped.is_some() {
                    bits.read(1)? != 0
                } else {
                    group.layers.read(&mut bits, x, y, layer + 1)? <= layer
                };
                if !is_included {
                    continue;
                }
                if block.skipped.is_none() {
                    let skipped = group.skipped.read(&mut bits, x, y, 100)?;
                    if skipped > band.bits + shift {
                        return Err(Error::Invalid("the bits of a block"));
                    }
                    block.skipped = Some(skipped);
                }
                let passes = bits.read_passes()?;
                let add = |passes, size| {
                    parts.push(Part {
                        band: number,
                        block: index,
                        passes,
                        size,
                    });
                };
                block.read_sizes(&mut bits, style, passes, add)?;
            }
        }
        Ok(bits.end())
    }
}

/// What makes the picture twice as large, or the smallest picture.
pub(super) struct Level {
    area: Area,
    /// Width and height of precincts as powers of two.
    precinct: (u32, u32),
    /// The numbers of the first precinct from the left and from above.
    first: (u32, u32),
    columns: u32,
    pub precincts: Vec<Precinct>,
    pub bands: Vec<Band>,
}

impl Level {
    /// The blocks of a precinct for each band.
    pub fn groups(&self, coding: &Coding, number: usize) -> Vec<Group> {
        let index = number as u32;
        let x = self.first.0 + index % self.columns;
        let y = self.first.1 + index / self.columns;
        // Bands with details are half as large as the picture that they belong to.
        let less = u32::from(self.bands.len() > 1);
        let (width, height) = (self.precinct.0 - less, self.precinct.1 - less);
        let area = Area {
            x0: x << width,
            y0: y << height,
            x1: (x + 1) << width,
            y1: (y + 1) << height,
        };
        let size = (coding.block.0.min(width), coding.block.1.min(height));
        let bands = self.bands.iter();
        bands.map(|band| band.group(area, size, coding)).collect()
    }
}

pub(super) struct Component {
    pub area: Area,
    /// How much smaller than the picture it is.
    scale: (u32, u32),
    pub coding: Coding,
    /// How many bits the values of an important part were moved up.
    pub shift: u32,
    pub levels: Vec<Level>,
}

/// The samples of a component.
#[derive(Debug, Clone)]
pub(super) enum Samples {
    Whole(Vec<i32>),
    Real(Vec<f32>),
}

/// What is needed to make a [`Component`].
pub(super) struct Layout<'a> {
    pub tile: Area,
    pub scale: (u32, u32),
    pub bits: u32,
    pub coding: &'a Coding,
    pub quantization: &'a Quantization,
    pub shift: u32,
}

impl Component {
    /// `room` is how many precincts there can still be.
    pub fn new(layout: &Layout, room: &mut usize) -> Result<Component> {
        let coding = layout.coding;
        let area = layout.tile.map(
            |x| x.div_ceil(layout.scale.0),
            |y| y.div_ceil(layout.scale.1),
        );
        let steps = coding.steps;
        let mut levels: Vec<Level> = Vec::new();
        for (number, &precinct) in (0..=steps).zip(&coding.precincts) {
            let own = area.map(|x| shrink(x, steps - number), |y| shrink(y, steps - number));
            let first = (own.x0 >> precinct.0, own.y0 >> precinct.1);
            let (mut columns, mut rows) = (0, 0);
            if !own.is_empty() {
                columns = shrink(own.x1, precinct.0) - first.0;
                rows = shrink(own.y1, precinct.1) - first.1;
            }
            let count = columns as usize * rows as usize;
            *room = (room.checked_sub(count)).ok_or(Error::Invalid("too many precincts"))?;
            let orientations = if number == 0 { 0..1 } else { 1..4 };
            let mut bands = Vec::new();
            for orientation in orientations {
                let smaller = levels.last().map_or(Area::default(), |last| last.area);
                let (is_right, is_below) = (orientation & 1, orientation >> 1);
                let power = if number == 0 {
                    steps
                } else {
                    steps - number + 1
                };
                let side = |value: u32, is_after: usize| {
                    let half = (is_after as i64) << power >> 1;
                    ((i64::from(value) - half + (1 << power) - 1) >> power) as u32
                };
                let index = (3 * number as usize + orientation).saturating_sub(3);
                let size = layout.quantization.bands.get(index);
                let &(exponent, part) = size.ok_or(Error::Invalid("the steps of a band"))?;
                let bits = (layout.quantization.guard + exponent).saturating_sub(1);
                if bits > 31 {
                    return Err(Error::Unsupported("so many bits in JPEG 2000"));
                }
                let mut step = 1.0;
                if layout.quantization.has_steps {
                    let power = layout.bits as i32 - exponent as i32;
                    step = 2f32.powi(power) * (part as f32 / 2048.0 + 1.0);
                }
                if !coding.is_whole {
                    let steps = (steps + 1 - number) as i32;
                    step = wavelet::scale(step, orientation, steps);
                }
                bands.push(Band {
                    orientation,
                    area: area.map(|x| side(x, is_right), |y| side(y, is_below)),
                    x: is_right * smaller.width(),
                    y: is_below * smaller.height(),
                    bits,
                    step,
                });
            }
            levels.push(Level {
                area: own,
                precinct,
                first,
                columns,
                precincts: std::iter::repeat_with(Precinct::default)
                    .take(count)
                    .collect(),
                bands,
            });
        }
        Ok(Component {
            area,
            scale: layout.scale,
            coding: coding.clone(),
            shift: layout.shift,
            levels,
        })
    }

    /// Where each precinct of a level starts in the picture, as row and column.
    fn starts(&self, tile: Area, number: usize) -> Vec<(u64, u64)> {
        let level = &self.levels[number];
        let power = self.coding.steps - number as u32;
        let start = |index: u32, first: u32, size: u32, side: u32, scale: u32, start: u32| {
            if index == 0 && side & ((1 << size) - 1) != 0 {
                return start.into();
            }
            (u64::from(first + index) << size << power) * u64::from(scale)
        };
        let (width, height) = level.precinct;
        let places = (0..).zip(&level.precincts).map(|(index, _)| {
            let (x, y) = (index % level.columns, index / level.columns);
            let area = level.area;
            (
                start(y, level.first.1, height, area.y0, self.scale.1, tile.y0),
                start(x, level.first.0, width, area.x0, self.scale.0, tile.x0),
            )
        });
        places.collect()
    }

    /// Reads a packet.
    fn read_packet(
        &mut self,
        (level_number, precinct_number, layer): (usize, usize, u32),
        stream: &mut Stream,
    ) -> Result<()> {
        let level = &mut self.levels[level_number];
        if layer < level.precincts[precinct_number].layers {
            return Ok(());
        }
        level.precincts[precinct_number].layers = layer + 1;
        stream.skip_marker(0x91, 6);
        if level.precincts[precinct_number].groups.is_empty() && stream.header()?[0] >> 7 != 0 {
            level.precincts[precinct_number].groups = level.groups(&self.coding, precinct_number);
        }
        let precinct = &mut level.precincts[precinct_number];
        let mut parts = Vec::new();
        let read = precinct.read_header(
            &level.bands,
            (self.coding.style, self.shift),
            layer,
            stream.header()?,
            &mut parts,
        );
        let mut result = read.map(|size| stream.skip_header(size));
        for part in &parts {
            let block = &mut precinct.groups[part.band].blocks[part.block];
            match stream.take(part.size) {
                Some(data) if result.is_ok() => block.data.extend_from_slice(data),
                _ => {
                    result = result.and(Err(Error::UnexpectedEnd));
                    block.drop_part(part);
                }
            }
        }
        result
    }

    /// Puts the samples together. Also tells whether all blocks were fine.
    fn finish(&self, blocks: &[(Vec<u32>, bool)]) -> (Samples, bool) {
        let size = self.area.width() * self.area.height();
        let is_fine = blocks.iter().all(|(_, is_fine)| *is_fine);
        let samples = if self.coding.is_whole {
            let mut samples = vec![0i32; size];
            self.place(blocks, &mut samples, |band| {
                let (shift, step) = (31 - band.bits, band.step);
                move |size, is_negative| {
                    let mut size = (size >> shift) as i32;
                    if step != 1.0 {
                        size = (size as f32 * step) as i32;
                    }
                    if is_negative { -size } else { size }
                }
            });
            wavelet::restore(&mut samples, &self.areas());
            Samples::Whole(samples)
        } else {
            let mut samples = vec![0f32; size];
            self.place(blocks, &mut samples, |band| {
                let step = band.step / (1u32 << (31 - band.bits)) as f32;
                move |size, is_negative| {
                    let size = size as f32;
                    (if is_negative { -size } else { size }) * step
                }
            });
            wavelet::restore(&mut samples, &self.areas());
            Samples::Real(samples)
        };
        (samples, is_fine)
    }

    fn areas(&self) -> Vec<Area> {
        self.levels.iter().map(|level| level.area).collect()
    }

    /// All blocks with their bands.
    fn blocks(&self) -> impl Iterator<Item = (&Band, &Block)> {
        self.levels.iter().flat_map(|level| {
            level.precincts.iter().flat_map(move |precinct| {
                let groups = level.bands.iter().zip(&precinct.groups);
                groups.flat_map(|(band, group)| group.blocks.iter().map(move |block| (band, block)))
            })
        })
    }

    /// Writes the blocks into the component. `convert` gives a function for each band that gets
    /// the size of a coefficient and whether it is negative.
    fn place<S, F: Fn(u32, bool) -> S>(
        &self,
        blocks: &[(Vec<u32>, bool)],
        samples: &mut [S],
        convert: impl Fn(&Band) -> F,
    ) {
        let stride = self.area.width();
        for ((band, block), (coefficients, _)) in self.blocks().zip(blocks) {
            let convert = convert(band);
            // Values without these bits are not important, and were not moved.
            let important = !(u32::MAX >> (band.bits + 1).min(31)) & !(1 << 31);
            let rows = samples[block.y * stride..].chunks_mut(stride);
            for (row, from) in rows.zip(coefficients.chunks_exact(block.width)) {
                for (sample, &value) in row[block.x..].iter_mut().zip(from) {
                    let mut size = value & !(1 << 31);
                    if self.shift > 0 && size & important == 0 {
                        size = size << self.shift & !(1 << 31);
                    }
                    *sample = convert(size, value >> 31 != 0);
                }
            }
        }
    }
}

/// The data of a tile.
pub(super) struct Stream<'a> {
    pub data: &'a [u8],
    /// The headers of the packets, if they are not in front of each packet.
    pub headers: Option<&'a [u8]>,
}

impl<'a> Stream<'a> {
    fn header(&self) -> Result<&'a [u8]> {
        let data = self.headers.unwrap_or(self.data);
        match data.is_empty() {
            true => Err(Error::UnexpectedEnd),
            false => Ok(data),
        }
    }

    fn skip_header(&mut self, size: usize) {
        let data = self.headers.as_mut().unwrap_or(&mut self.data);
        *data = data.get(size..).unwrap_or(&[]);
        if let [0xff, 0x92, rest @ ..] = data {
            *data = rest;
        }
    }

    /// Skips a marker in front of a packet.
    fn skip_marker(&mut self, marker: u8, size: usize) {
        if self.data.starts_with(&[0xff, marker]) {
            self.data = self.data.get(size..).unwrap_or(&[]);
        }
    }

    fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        let (part, rest) = self.data.split_at_checked(size)?;
        self.data = rest;
        Some(part)
    }
}

/// The precincts of a component, a level, and the number there.
pub(super) type Place = (usize, usize, usize);

/// The precincts in the order of their packets. All layers of a group come before the next group.
pub(super) fn groups(components: &[Component], tile: Area, order: &Order) -> Vec<Vec<Place>> {
    let mut packets = Vec::new();
    for number in order.first_component..order.last_component.min(components.len()) {
        let component = &components[number];
        let last_level = component.levels.len().min(order.last_level as usize);
        for level in order.first_level as usize..last_level {
            let starts = match order.kind {
                0 | 1 => vec![(0, 0); component.levels[level].precincts.len()],
                // The others go through the picture from top to bottom.
                _ => component.starts(tile, level),
            };
            for (index, start) in starts.into_iter().enumerate() {
                let key = match order.kind {
                    0..3 => (level, start, number, 0),
                    3 => (0, start, number, level),
                    _ => (number, start, 0, level),
                };
                packets.push((key, (number, level, index)));
            }
        }
    }
    packets.sort_unstable();
    let groups = packets.chunk_by(|(a, _), (b, _)| match order.kind {
        0 => true,
        1 => a.0 == b.0,
        _ => false,
    });
    let places = groups.map(|group| group.iter().map(|&(_, place)| place).collect());
    places.collect()
}

/// Reads all packets in their order.
pub(super) fn read_packets(
    components: &mut [Component],
    tile: Area,
    orders: &[Order],
    stream: &mut Stream,
) -> Result<()> {
    for order in orders {
        for group in groups(components, tile, order) {
            for layer in 0..order.layers {
                for &(number, level, index) in &group {
                    components[number].read_packet((level, index, layer), stream)?;
                }
            }
        }
    }
    Ok(())
}

/// Gives the samples of all components, and whether they are fine.
pub(super) fn decode(components: &[Component], threads: usize) -> (Vec<Samples>, bool) {
    let blocks = components.iter().map(|component| {
        let style = component.coding.style;
        component.blocks().map(move |block| (style, block))
    });
    let blocks: Vec<_> = blocks.flatten().collect();
    let mut results = vec![(Vec::new(), true); blocks.len()];
    let work = blocks.iter().zip(&mut results).collect();
    for_each(threads, work, |((style, (band, block)), result)| {
        *result = block.decode(*style, band.orientation);
    });
    let mut all = vec![(Samples::Whole(Vec::new()), true); components.len()];
    let mut rest = &results[..];
    let mut work = Vec::new();
    for (component, samples) in components.iter().zip(&mut all) {
        let (own, others) = rest.split_at(component.blocks().count());
        rest = others;
        work.push((component, own, samples));
    }
    for_each(threads, work, |(component, blocks, samples)| {
        *samples = component.finish(blocks);
    });
    let is_fine = all.iter().all(|(_, is_fine)| *is_fine);
    (
        all.into_iter().map(|(samples, _)| samples).collect(),
        is_fine,
    )
}
