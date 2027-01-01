//! Intel Indeo 3, which many films on CD-ROMs from the 90s have.
//!
//! Each plane is split into cells again and again. A cell is predicted from the row above it or
//! with a vector from the other one of two pictures, and bytes tell how pairs of samples change.
//! Samples have 7 bits.

#[cfg(test)]
mod random;
mod tables;

use std::sync::{Arc, LazyLock};

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};

use tables::*;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// How samples change.
struct Table {
    /// For two samples. The sum is one of 16 bits, so a sample that overflows changes the next.
    pairs: Vec<u16>,
    /// For four, where two neighbors change alike.
    quads: Vec<u32>,
    /// How many of them can come in twos.
    most: usize,
}

static TABLES: LazyLock<Vec<Table>> = LazyLock::new(|| {
    let simple = CHANGES.iter().map(|changes| {
        let all = changes.iter().flat_map(|&(a, b)| {
            let count = match (a, b) {
                (0, 0) => 1,
                _ if a.abs() == b.abs() => 2,
                _ => 4,
            };
            [(a, b), (-a, -b), (b, a), (-b, -a)].into_iter().take(count)
        });
        all.collect::<Vec<_>>()
    });
    let others = MORE_CHANGES.iter().map(|changes| changes.to_vec());
    let tables = simple.chain(others).zip(PAIRS).map(|(changes, most)| {
        let pairs = changes
            .iter()
            .map(|&(a, b)| (i16::from(b) * 256 + i16::from(a)) as u16);
        let quads = changes
            .iter()
            .map(|&(a, b)| (i32::from(b) * 0x0101_0000 + i32::from(a) * 0x0101) as u32);
        Table {
            pairs: pairs.collect(),
            quads: quads.collect(),
            most: most.into(),
        }
    });
    tables.collect()
});

/// Rounds a sample to the steps of a table, so that changes do not overflow.
fn round_sample(table: usize, sample: u8) -> u8 {
    let sample = sample & 127;
    match (table, sample) {
        (0, 127) => 126,
        (1, 119 | 120) => 118,
        (2, 126 | 127) => 124,
        (6, 124..) => 120,
        // These two are mistakes that Intel's decoder makes.
        (1, 7) | (4, 8) => 10,
        _ => {
            let (add, more) = [
                (1, 0),
                (1, 1),
                (2, 0),
                (-3, 4),
                (-3, 4),
                (3, 1),
                (4, 0),
                (4, 1),
            ][table];
            let step = table as i32 + 2;
            ((i32::from(sample) + add) / step * step + more) as u8
        }
    }
}

/// A plane of the two pictures.
struct Layer {
    /// Before the first row, there is another one to predict from.
    samples: [Vec<u8>; 2],
    width: usize,
    height: usize,
}

impl Layer {
    fn new(width: usize, height: usize) -> Layer {
        let mut samples = vec![0; width * (height + 1)];
        samples[..width].fill(64);
        Layer {
            samples: [samples.clone(), samples],
            width,
            height,
        }
    }
}

/// A part of a plane, in blocks of 4x4 samples.
#[derive(Debug, Clone, Copy)]
struct Cell {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    /// How it is predicted, once that is known.
    source: Option<Source>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Above,
    /// The vector down and to the right.
    Other(i8, i8),
}

const END: Error = Error::UnexpectedEnd;
const TREE: Error = Error::Invalid("the cells of a plane");
const CELL: Error = Error::Invalid("the contents of a cell");

/// Reads a plane. Two bits at a time tell how to split it, and bytes for the cells are in
/// between, each time from the start of the next byte.
struct PlaneReader<'a> {
    layer: &'a mut Layer,
    /// Which of the two pictures is being decoded.
    target: usize,
    vectors: &'a [[u8; 2]],
    data: &'a [u8],
    /// Counts pairs of bits.
    position: usize,
    /// Where the bytes go on, if there were any since the last whole byte.
    bytes: Option<usize>,
    /// The widest cells that are not split in a special way.
    strip: usize,
    /// Pairs of tables.
    pairs: &'a [u8],
    first_table: usize,
}

impl PlaneReader<'_> {
    fn code(&mut self) -> Result<u8> {
        if self.position.is_multiple_of(4)
            && let Some(bytes) = self.bytes.take()
        {
            self.position = 4 * bytes;
        }
        let byte = self.data.get(self.position / 4).ok_or(END)?;
        let code = byte >> (6 - 2 * (self.position % 4)) & 3;
        self.position += 1;
        Ok(code)
    }

    fn byte(&mut self) -> Result<u8> {
        let place = self.bytes.unwrap_or(self.position.div_ceil(4));
        self.bytes = Some(place + 1);
        self.data.get(place).copied().ok_or(END)
    }

    fn read_cell(&mut self, mut cell: Cell, depth: usize) -> Result<()> {
        if depth == 0 {
            return Err(TREE);
        }
        loop {
            match (self.code()?, cell.source) {
                (code @ (0 | 1), _) => {
                    let halve = |size: usize| if size > 2 { (size + 2) / 4 * 2 } else { 1 };
                    let mut first = cell;
                    if code == 0 {
                        first.height = halve(cell.height);
                        cell.y += first.height;
                        cell.height -= first.height;
                    } else {
                        first.width = match cell.width > self.strip {
                            true if cell.width <= 2 * self.strip => self.strip,
                            true => 2 * self.strip,
                            false => halve(cell.width),
                        };
                        cell.x += first.width;
                        cell.width -= first.width;
                    }
                    if cell.width == 0 || cell.height == 0 {
                        return Err(TREE);
                    }
                    self.read_cell(first, depth - 1)?;
                }
                (2, None) => cell.source = Some(Source::Above),
                (_, None) => {
                    let number = usize::from(self.byte()?);
                    let vector = self.vectors.get(number);
                    let &[down, right] = vector.ok_or(Error::Invalid("a vector"))?;
                    cell.source = Some(Source::Other(down as i8, right as i8));
                }
                (2, Some(source)) => {
                    // With 1 the cell should be left alone, but decoders do the same then.
                    if self.code()? > 1 || source == Source::Above {
                        return Err(TREE);
                    }
                    return self.copy_cell(&cell, source);
                }
                (_, Some(source)) => return self.decode_cell(&cell, source),
            }
        }
    }

    /// Where a cell starts in the picture, and where it is predicted from in the other.
    fn places(&self, cell: &Cell, source: Source) -> Result<(usize, usize)> {
        // There is one more row above.
        let first = (4 * cell.y + 1) * self.layer.width + 4 * cell.x;
        let Source::Other(down, right) = source else {
            return Ok((first, first - self.layer.width));
        };
        let x = 4 * cell.x as isize + isize::from(right);
        let y = 4 * cell.y as isize + isize::from(down);
        let is_inside = x >= 0
            && y >= -1
            && x + 4 * cell.width as isize <= self.layer.width as isize
            && y + 4 * cell.height as isize <= self.layer.height as isize;
        match is_inside {
            true => Ok((first, (y + 1) as usize * self.layer.width + x as usize)),
            false => Err(Error::Invalid("a vector leads out of the picture")),
        }
    }

    fn copy_cell(&mut self, cell: &Cell, source: Source) -> Result<()> {
        let (to, from) = self.places(cell, source)?;
        let [first, second] = &mut self.layer.samples;
        let (target, other) = match self.target {
            0 => (first, second),
            _ => (second, first),
        };
        let rows = (0..4 * cell.height).map(|y| y * self.layer.width);
        for gap in rows {
            let from = &other[from + gap..][..4 * cell.width];
            target[to + gap..][..4 * cell.width].copy_from_slice(from);
        }
        Ok(())
    }

    fn decode_cell(&mut self, cell: &Cell, source: Source) -> Result<()> {
        let code = self.byte()?;
        let (mode, mut number) = (code >> 4, usize::from(code & 15));
        let is_above = source == Source::Above;
        let (step_x, step_y) = match (mode, is_above) {
            (0 | 1, _) => (1, 1),
            (3 | 4, true) | (11, false) => (1, 2),
            (10, _) => (2, 2),
            _ => return Err(Error::Invalid("the mode of a cell")),
        };
        // For even rows, and for odd ones.
        let tables = match mode {
            1 | 4 => {
                let pair = self.pairs[number];
                [pair & 15, pair >> 4].map(|table| usize::from(table) + self.first_table)
            }
            _ => {
                number += self.first_table;
                [number; 2]
            }
        };
        if tables.iter().any(|&table| table >= 24) {
            return Err(Error::Invalid("the number of a table"));
        }
        let (first, mut from) = self.places(cell, source)?;
        // The other modes change what is there.
        let changes = !is_above && mode >= 10;
        let source_index = match is_above || changes {
            true => self.target,
            false => 1 - self.target,
        };
        if changes {
            self.copy_cell(cell, source)?;
            from = first;
        } else if number >= 8 {
            let row = &mut self.layer.samples[source_index][from..][..4 * cell.width];
            row.iter_mut()
                .for_each(|sample| *sample = round_sample(number & 7, *sample));
        }
        if !cell.width.is_multiple_of(step_x) || !cell.height.is_multiple_of(step_y) {
            return Err(CELL);
        }
        let (data, mut place) = (self.data, self.bytes.unwrap_or(0));
        let mut byte = || {
            place += 1;
            data.get(place - 1).copied().ok_or(END)
        };
        let mut blocks = Blocks {
            samples: &mut self.layer.samples,
            stride: self.layer.width,
            target: self.target,
            source: source_index,
            mode: match (mode, is_above) {
                (0 | 1, _) => Mode::Small,
                (3 | 4, _) => Mode::Tall,
                (10, true) => Mode::Large,
                (10, false) => Mode::LargeChange,
                _ => Mode::TallChange,
            },
            is_at_top: cell.y == 0,
        };
        // How many blocks to repeat, and whether to leave them alone.
        let (mut repeats, mut skips) = (0, false);
        for y in (0..cell.height).step_by(step_y) {
            for x in (0..cell.width).step_by(step_x) {
                let gap = 4 * (y * self.layer.width + x);
                let (to, from) = (first + gap, from + gap);
                let is_first = y == 0;
                if repeats > 0 {
                    if !(is_above && skips) || mode == 10 {
                        blocks.repeat(to, from, 4, is_first);
                    }
                    repeats -= 1;
                    continue;
                }
                let mut line = 0;
                while line < 4 {
                    let gap = line * step_y * self.layer.width;
                    let (to, from) = (to + gap, from + gap);
                    let is_first = is_first && line == 0;
                    let code = byte()?;
                    if code < 248 {
                        let table = tables[line % 2];
                        let swaps = table >= 16;
                        let table = &TABLES[table.min(20)];
                        let count = table.pairs.len();
                        let code = usize::from(code);
                        let changes = if code < count {
                            [byte()?.into(), code]
                        } else {
                            let code = code - count;
                            let (left, right) = (code / table.most, code % table.most);
                            if swaps { [right, left] } else { [left, right] }
                        };
                        if changes.iter().any(|&change| change >= count) {
                            return Err(CELL);
                        }
                        blocks.change(to, from, table, changes, is_first);
                        line += 1;
                        continue;
                    }
                    let mut copies = true;
                    let end = match code {
                        252 => {
                            (repeats, skips) = (1, false);
                            4
                        }
                        253 => 4,
                        254 => 3,
                        255 => 2,
                        251 => {
                            let code = byte()?;
                            if code >= 64 || code & 31 == 0 {
                                return Err(CELL);
                            }
                            (repeats, skips) = (code & 31, code & 32 != 0);
                            // This counts the block that it is in.
                            repeats -= 1;
                            copies = mode == 10 || !(is_above && skips);
                            4
                        }
                        249 | 250 if line == 0 => {
                            if code == 249 {
                                (repeats, skips) = (1, true);
                            }
                            copies = !is_above;
                            4
                        }
                        _ => return Err(CELL),
                    };
                    if end <= line {
                        return Err(CELL);
                    }
                    if copies {
                        blocks.repeat(to, from, end - line, is_first);
                    }
                    line = end;
                }
            }
        }
        self.bytes = Some(place);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 4x4 samples from others.
    Small,
    /// 4x8 samples. Only every second row is coded, and the others are means.
    Tall,
    /// 8x8 samples, where one change is for two of them.
    Large,
    /// The same, but for samples that were copied before. Both rows change alike.
    LargeChange,
    /// The same with 4x8 samples.
    TallChange,
}

/// Writes blocks of a cell. Places are those of the next row of the block, and of the row
/// that it is predicted from.
struct Blocks<'a> {
    samples: &'a mut [Vec<u8>; 2],
    stride: usize,
    target: usize,
    source: usize,
    mode: Mode,
    /// The cell is at the top of the picture.
    is_at_top: bool,
}

impl Blocks<'_> {
    fn four(&self, at: usize) -> u32 {
        let samples = self.samples[self.source][at..][..4].try_into();
        u32::from_le_bytes(samples.unwrap())
    }

    fn put_four(&mut self, at: usize, samples: u32) {
        let samples = samples & 0x7f7f_7f7f;
        self.samples[self.target][at..][..4].copy_from_slice(&samples.to_le_bytes());
    }

    /// Makes a row out of the mean of two others.
    fn put_mean(&mut self, at: usize, from: [usize; 2], width: usize) {
        for x in (0..width).step_by(4) {
            let sum = self.four(from[0] + x).wrapping_add(self.four(from[1] + x));
            self.put_four(at + x, sum >> 1);
        }
    }

    /// Changes four samples in two pairs.
    fn change_pairs(samples: u32, table: &Table, [left, right]: [usize; 2]) -> u32 {
        let left = (samples as u16).wrapping_add(table.pairs[left]);
        let right = ((samples >> 16) as u16).wrapping_add(table.pairs[right]);
        u32::from(right) << 16 | u32::from(left)
    }

    /// Decodes a row of a block. `is_first` tells whether it is the first one of the cell.
    fn change(
        &mut self,
        to: usize,
        from: usize,
        table: &Table,
        changes: [usize; 2],
        is_first: bool,
    ) {
        let next = to + self.stride;
        match self.mode {
            Mode::Small => {
                let samples = Self::change_pairs(self.four(from), table, changes);
                self.put_four(to, samples);
            }
            Mode::Tall => {
                let samples = Self::change_pairs(self.four(from), table, changes);
                self.put_four(next, samples);
                let from = if is_first && self.is_at_top {
                    next
                } else {
                    from
                };
                self.put_mean(to, [from, next], 4);
            }
            Mode::Large => {
                for (i, change) in changes.into_iter().enumerate() {
                    let mut samples = self.four(from + 4 * i);
                    if is_first {
                        samples = twice(samples);
                    }
                    let samples = samples.wrapping_add(table.quads[change]);
                    self.put_four(next + 4 * i, samples);
                }
                let from = if is_first && self.is_at_top {
                    next
                } else {
                    from
                };
                self.put_mean(to, [from, next], 8);
            }
            Mode::LargeChange => {
                for row in [to, next] {
                    for (i, change) in changes.into_iter().enumerate() {
                        let at = row + 4 * i;
                        let samples = self.four(at).wrapping_add(table.quads[change]);
                        self.put_four(at, samples);
                    }
                }
            }
            Mode::TallChange => {
                for at in [to, next] {
                    let samples = Self::change_pairs(self.four(at), table, changes);
                    self.put_four(at, samples);
                }
            }
        }
    }

    /// Leaves out the changes for some rows.
    fn repeat(&mut self, to: usize, from: usize, rows: usize, is_first: bool) {
        let (width, rows) = match self.mode {
            Mode::Small => (4, rows),
            Mode::Tall => (4, 2 * rows),
            Mode::Large => (8, 2 * rows),
            Mode::LargeChange | Mode::TallChange => return,
        };
        let is_smooth = is_first && self.mode == Mode::Large;
        for x in (0..width).step_by(4) {
            for y in 0..rows {
                // In the same picture, this is the row that was just written.
                let gap = y * self.stride + x;
                let samples = self.samples[self.source][from + gap..][..4].try_into();
                let mut samples = u32::from_le_bytes(samples.unwrap());
                if is_smooth && y == 0 {
                    samples = twice(samples);
                }
                self.samples[self.target][to + gap..][..4].copy_from_slice(&samples.to_le_bytes());
            }
        }
        if is_smooth {
            self.put_mean(to, [from, to + self.stride], 8);
        }
    }
}

/// Puts every second sample in the place of the next one too.
fn twice(samples: u32) -> u32 {
    (samples & 0x00ff_00ff) * 0x101
}

struct Header {
    size: (usize, usize),
    target: usize,
    is_key: bool,
    first_table: u8,
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: (usize, usize),
    layers: Vec<Layer>,
    has_key: bool,
    is_damaged: bool,
}

/// The header of a frame after the one that was meant for the operating system.
const HEADER: usize = 48;

impl Decoder {
    fn read_planes(&mut self, header: &Header, data: &[u8], sizes: usize) -> Result<()> {
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        // Cr comes before Cb.
        let starts = [word(16), word(24), word(20)];
        for (layer, start) in self.layers.iter_mut().zip(starts) {
            if start < HEADER || start + 16 >= sizes {
                return Err(Error::Invalid("the place of a plane"));
            }
            let ends = starts.into_iter().filter(|&end| end > start);
            let plane = &data[start..ends.min().unwrap_or(sizes).min(sizes)];
            let (count, rest) = plane.split_first_chunk().ok_or(END)?;
            let count = u32::from_le_bytes(*count) as usize;
            if count > 256 || 2 * count > rest.len() {
                return Err(Error::Invalid("the number of vectors"));
            }
            let (vectors, rest) = rest.split_at(2 * count);
            let cell = Cell {
                x: 0,
                y: 0,
                width: layer.width / 4,
                height: layer.height / 4,
                source: None,
            };
            let mut reader = PlaneReader {
                strip: if layer.width < self.size.0 { 10 } else { 40 },
                layer,
                target: header.target,
                vectors: vectors.as_chunks().0,
                data: rest,
                position: 0,
                bytes: None,
                pairs: &data[32..HEADER],
                first_table: header.first_table.into(),
            };
            reader.read_cell(cell, 20)?;
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let word = |at: usize| match data.get(at..at + 4) {
            Some(bytes) => Ok(u32::from_le_bytes(bytes.try_into().unwrap())),
            None => Err(END),
        };
        if word(0)? ^ word(4)? ^ word(12)? ^ u32::from_be_bytes(*b"FRMH") != word(8)? {
            return Err(Error::Invalid("this is no picture of Indeo 3"));
        }
        let data = &data[16..];
        let word = |at: usize| match data.get(at..at + 2) {
            Some(bytes) => Ok(u16::from_le_bytes(bytes.try_into().unwrap())),
            None => Err(END),
        };
        if word(0)? != 32 {
            return Err(Error::Unsupported("another version of Indeo 3"));
        }
        let flags = word(2)?;
        let bits = u32::from(word(6)?) << 16 | u32::from(word(4)?);
        let size = bits.div_ceil(8) as usize;
        if size == 16 {
            // There is no picture, and the last one stays.
            return Ok(());
        }
        let size = size.min(data.len());
        if size < HEADER {
            return Err(END);
        }
        let header = Header {
            size: (word(14)?.into(), word(12)?.into()),
            target: usize::from(flags >> 9 & 1),
            is_key: flags & 4 != 0,
            first_table: data[8],
        };
        let (width, height) = header.size;
        let is_allowed =
            |size: usize, most: usize| (16..=most).contains(&size) && size.is_multiple_of(4);
        if !is_allowed(width, 640) || !is_allowed(height, 480) {
            return Err(Error::Invalid("the size of the picture"));
        }
        if flags & 2 != 0 {
            return Err(Error::Unsupported("Indeo 3 with 8 bits"));
        }
        if flags & 0x30 != 0 {
            return Err(Error::Unsupported("vectors in half samples"));
        }
        if self.size != header.size {
            let chroma = [width, height].map(|size| (size / 4).next_multiple_of(4));
            let sizes = [[width, height], chroma, chroma];
            self.layers = sizes
                .map(|[width, height]| Layer::new(width, height))
                .into();
            self.size = header.size;
            self.has_key = false;
        }
        if !header.is_key && !self.has_key {
            return Err(Error::Missing("the picture before"));
        }
        self.has_key = true;
        let result = self.read_planes(&header, data, size);
        self.is_damaged = result.is_err() || self.is_damaged && !header.is_key;
        let planes = self.layers.iter().map(|layer| Plane {
            samples: layer.samples[header.target][layer.width..]
                .iter()
                .map(|sample| sample << 1)
                .collect(),
            width: layer.width,
            height: layer.height,
        });
        let picture = Picture {
            chroma: ChromaFormat::Yuv410,
            planes: planes.collect(),
        };
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = header.is_key;
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        // A picture can use the one before the key frame too, so nothing may stay.
        self.layers.clear();
        self.size = (0, 0);
        self.has_key = false;
        self.is_damaged = false;
    }
}
