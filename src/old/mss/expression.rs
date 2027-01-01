//! MTS2. Values have codes, mostly those of JPEG. The chroma of blocks with a transform has half of
//! the size in both directions, but other blocks have all of it.

use std::sync::Arc;

use super::super::Bytes;
use super::transform::{draw, matrix, predict};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::mjpeg;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::rv40::in_order;
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// The lengths of the codes for the sizes of first coefficients, for luma and for chroma.
pub(super) const FIRST: [&[u8]; 2] = [
    &[2, 3, 3, 3, 3, 3, 4, 5, 6, 7, 8, 8],
    &[2, 2, 2, 3, 4, 5, 6, 7, 8, 9, 10, 10],
];

/// The codes for the sizes of changes to an entry.
pub(super) const ENTRIES: [&[(u8, u16)]; 2] = [
    &[
        (2, 0),
        (2, 7),
        (3, 6),
        (3, 5),
        (4, 8),
        (4, 4),
        (4, 3),
        (5, 1),
        (5, 2),
    ],
    &[
        (2, 0),
        (3, 2),
        (3, 3),
        (3, 4),
        (3, 5),
        (3, 6),
        (4, 7),
        (5, 1),
        (5, 8),
    ],
];

/// How many entries each code stands for, for luma and for chroma.
pub(super) const COUNTS: [[usize; 4]; 2] = [[4, 2, 3, 1], [4, 1, 2, 3]];

pub(super) struct Codes {
    first: Vlc,
    runs: Vlc,
    entries: Vlc,
}

impl Codes {
    pub fn new(is_chroma: bool) -> Result<Codes> {
        let index = usize::from(is_chroma);
        Ok(Codes {
            first: in_order(FIRST[index].iter().copied().zip(0..)),
            runs: Vlc::new(mjpeg::usual_codes(is_chroma)?),
            entries: in_order(ENTRIES[index].iter().copied()),
        })
    }
}

/// Reads a number with this many bits. Those that start with 0 are negative.
fn read_number(bits: &mut BitReader, size: u32) -> i32 {
    if size == 0 {
        return 0;
    }
    let value = bits.take(size) as i32;
    match value >> (size - 1) {
        0 => value - (1 << size) + 1,
        _ => value,
    }
}

/// Which entry each of Y, Cb and Cr has. Those after the last one stand for any other value.
type Numbers = [u8; 3];

/// The entries of a block for one plane.
#[derive(Default, Clone, Copy)]
struct Entries {
    values: [u8; 4],
    count: u8,
    /// The last other value.
    other: u8,
}

impl Entries {
    fn read(&mut self, bits: &mut BitReader, number: u8, shift: u32) -> u8 {
        if number < self.count {
            return self.values[usize::from(number)];
        }
        if bits.flag() {
            self.other = (bits.take(8 - shift) << shift) as u8;
        }
        self.other
    }
}

/// Reads which entries come next.
fn read_numbers(bits: &mut BitReader, numbers: &mut Numbers, entries: &[Entries; 3]) {
    let mut has_changed = false;
    for index in (0..3).rev() {
        let count = entries[index].count;
        let number = &mut numbers[index];
        if count < 2 {
            *number = 0;
        } else if index == 0 && !has_changed || bits.flag() {
            has_changed = true;
            *number = match count {
                2 => u8::from(*number == 0),
                _ => {
                    let new = bits.take(u32::from(count) - 2) as u8;
                    new + u8::from(new >= *number)
                }
            };
        }
    }
}

/// What is known of the blocks with a transform around a place.
pub(super) struct First {
    /// The first coefficients of the last row of blocks.
    above: Vec<i32>,
    /// The one before, and the one above that. There are two rows for luma.
    before: [[i32; 2]; 2],
}

pub(super) struct State<'a> {
    codes: &'a [Codes; 2],
    matrices: [[i32; 64]; 2],
    first: [First; 3],
    /// The entries of the last block that had as many, for Y, Cb and Cr.
    last: [[u8; 4]; 3],
    /// How many bits other values do not have.
    shift: u32,
}

impl State<'_> {
    pub fn new(codes: &[Codes; 2], quality: u8, columns: usize) -> State<'_> {
        State {
            codes,
            matrices: [false, true].map(|is_chroma| matrix(quality, is_chroma)),
            first: [2, 1, 1].map(|count| First {
                above: vec![0; count * columns],
                before: [[0; 2]; 2],
            }),
            last: [[0; 4]; 3],
            shift: if quality == 100 { 0 } else { 2 },
        }
    }

    /// Reads a block with a transform. `place` counts such blocks.
    fn read_coefficients(
        &mut self,
        bits: &mut BitReader,
        index: usize,
        (x, y): (usize, usize),
    ) -> Result<[i32; 64]> {
        let kind = usize::from(index > 0);
        let (codes, matrix) = (&self.codes[kind], &self.matrices[kind]);
        let First { above, before } = &mut self.first[index];
        let before = &mut before[if index > 0 { 0 } else { y % 2 }];
        let near = [before[0], before[1], above[x]];
        let size = codes.first.read(bits)?;
        let first = read_number(bits, size.into());
        let first = first.wrapping_add(predict((x, y), near));
        *before = [first, above[x]];
        above[x] = first;
        let mut block = [0; 64];
        block[0] = first.wrapping_mul(matrix[0]);
        let mut place = 1;
        while place < 64 {
            let (zeros, size) = match codes.runs.read(bits)? {
                0 => return Ok(block),
                0xf0 => {
                    place += 16;
                    continue;
                }
                value => (usize::from(value >> 4), value & 15),
            };
            let value = read_number(bits, size.into());
            place += zeros;
            if place >= 64 {
                return Err(Error::Invalid("the coefficients"));
            }
            let to = usize::from(ZIGZAG[place]);
            block[to] = value * matrix[to];
            place += 1;
        }
        match place {
            64 => Ok(block),
            _ => Err(Error::Invalid("the coefficients")),
        }
    }

    /// Tells that a macroblock has no transform.
    fn skip(&mut self, x: usize) {
        for (index, First { above, before }) in self.first.iter_mut().enumerate() {
            let own = match index {
                0 => &mut above[2 * x..2 * x + 2],
                _ => &mut above[x..x + 1],
            };
            *before = [[0, own[own.len() - 1]], [0, 0]];
            own.fill(0);
        }
    }

    /// Reads a macroblock where most samples are one of a few entries.
    pub fn read_few(
        &mut self,
        bits: &mut BitReader,
        planes: &mut [Plane<u8>],
        at: usize,
    ) -> Result<()> {
        let mut all = [Entries::default(); 3];
        for (index, (entries, last)) in all.iter_mut().zip(&mut self.last).enumerate() {
            let kind = usize::from(index > 0);
            let ones = (0..3).take_while(|_| bits.flag()).count();
            let count = COUNTS[kind][ones];
            entries.count = count as u8;
            for (entry, last) in entries.values.iter_mut().zip(last).take(count) {
                let size = self.codes[kind].entries.read(bits)?;
                *last = last.wrapping_add(read_number(bits, size.into()) as u8);
                *entry = *last;
            }
        }
        let shift = self.shift;
        let mut above = [Numbers::default(); 16];
        // These are for rows with up to two parts.
        let (mut last_split, mut last_numbers) = (0, Numbers::default());
        let mut numbers = Numbers::default();
        for y in 0..16 {
            if !bits.flag() {
                if bits.flag() {
                    let split = bits.take(4) as usize;
                    last_split = split + usize::from(split >= last_split);
                }
                for part in [0..last_split, last_split..16] {
                    if part.is_empty() {
                        continue;
                    }
                    if part.end == 16 && part.start == last_split {
                        if bits.flag() {
                            read_numbers(bits, &mut last_numbers, &all);
                        }
                        numbers = last_numbers;
                    } else {
                        numbers = above[0];
                    }
                    for ((plane, entries), &number) in planes.iter_mut().zip(&mut all).zip(&numbers)
                    {
                        for sample in &mut plane.samples[at + y * plane.width..][part.clone()] {
                            *sample = entries.read(bits, number, shift);
                        }
                    }
                    above[part].fill(numbers);
                }
                continue;
            }
            let is_free = bits.flag();
            // Otherwise a single pixel can differ from the row before.
            let mut change = None;
            if is_free {
                numbers = Numbers::default();
            } else if bits.flag() {
                change = Some(bits.take(4) as usize);
            }
            for (x, above) in above.iter_mut().enumerate() {
                if !is_free {
                    numbers = *above;
                }
                if change == Some(x) || is_free && bits.flag() {
                    read_numbers(bits, &mut numbers, &all);
                }
                for ((plane, entries), &number) in planes.iter_mut().zip(&mut all).zip(&numbers) {
                    plane.samples[at + y * plane.width + x] = entries.read(bits, number, shift);
                }
                *above = numbers;
            }
        }
        Ok(())
    }

    /// Reads a macroblock with a transform.
    fn read_transform(
        &mut self,
        bits: &mut BitReader,
        planes: &mut [Plane<u8>],
        (x, y): (usize, usize),
    ) -> Result<()> {
        let stride = planes[0].width;
        for part in 0..4 {
            let place = (2 * x + part % 2, 2 * y + part / 2);
            let mut block = self.read_coefficients(bits, 0, place)?;
            draw(&mut block, &mut planes[0], 8 * (place.1 * stride + place.0));
        }
        let mut small = Plane {
            width: 8,
            height: 8,
            samples: vec![0; 64],
        };
        for (index, plane) in planes.iter_mut().enumerate().skip(1) {
            let mut block = self.read_coefficients(bits, index, (x, y))?;
            draw(&mut block, &mut small, 0);
            let rows = plane.samples[16 * (y * stride + x)..].chunks_mut(stride);
            for (row, samples) in rows.zip((0..16).map(|y| &small.samples[y / 2 * 8..][..8])) {
                let pairs = row[..16].as_chunks_mut::<2>().0;
                for (pair, &sample) in pairs.iter_mut().zip(samples) {
                    *pair = [sample; 2];
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    codes: Option<[Codes; 2]>,
    /// Empty after an error, until the next key frame.
    picture: Option<Arc<Picture<u8>>>,
}

/// Reads all macroblocks.
fn read(
    bits: &mut BitReader,
    state: &mut State,
    picture: &mut Picture<u8>,
    (columns, rows): (usize, usize),
    is_key: bool,
) -> Result<()> {
    let stride = picture.planes[0].width;
    for y in 0..rows {
        for first in &mut state.first {
            first.before = [[0; 2]; 2];
        }
        for x in 0..columns {
            let planes = &mut picture.planes;
            let kind = if bits.flag() { 1 + bits.take(1) } else { 0 };
            match kind {
                0 if is_key => return Err(Error::Invalid("the kind of a macroblock")),
                0 => {}
                1 => state.read_transform(bits, planes, (x, y))?,
                _ => state.read_few(bits, planes, 16 * (y * stride + x))?,
            }
            if kind != 1 {
                state.skip(x);
            }
            bits.check()?;
        }
    }
    Ok(())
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
        let mut data = Bytes(data);
        let own_width = usize::from(data.word()?);
        let own_height = usize::from(data.word()?);
        data.take(2)?;
        let [quality, kind] = data.array()?;
        if own_width == 0 || own_width > width || own_height != height {
            return Err(Error::Invalid("the size"));
        }
        if !(1..=100).contains(&quality) {
            return Err(Error::Invalid("the quality"));
        }
        if kind > 2 {
            return Err(Error::Invalid("the kind of picture"));
        }
        let is_key = kind == 0;
        let (columns, rows) = (own_width.div_ceil(16), height.div_ceil(16));
        let all_columns = width.div_ceil(16);
        // There is at least a bit for each macroblock.
        if kind != 2 && (data.0.is_empty() || 8 * data.0.len() < columns * rows) {
            return Err(Error::UnexpectedEnd);
        }
        let codes = match &mut self.codes {
            Some(codes) => codes,
            codes => codes.insert([Codes::new(false)?, Codes::new(true)?]),
        };
        let mut picture = match self.picture.take() {
            Some(picture) => picture,
            None if is_key => {
                let format = ChromaFormat::Yuv444;
                Arc::new(Picture::new(16 * all_columns, 16 * rows, format, 3, 128)?)
            }
            None => return Err(Error::Missing("a key frame")),
        };
        let mut result = Ok(());
        if kind != 2 {
            let mut state = State::new(codes, quality, columns);
            let bits = &mut BitReader::new(data.0);
            let picture = Arc::make_mut(&mut picture);
            result = read(bits, &mut state, picture, (columns, rows), is_key);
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
