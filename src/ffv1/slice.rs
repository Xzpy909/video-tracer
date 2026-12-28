//! The samples of a slice.
//!
//! Each one is predicted from its neighbors, and only the difference is stored. How
//! large it may be depends on the differences between the neighbors, and on what came
//! before with similar ones.

use crate::bits::BitReader;
use crate::error::{Error, Result};

use super::header::{Coding, Contexts, Header};
use super::range::{EVEN, RangeCoder, States};

/// What a slice knows about differences with Golomb codes.
#[derive(Debug, Clone, Copy)]
pub(super) struct GolombState {
    /// The sum of the sizes of the last ones.
    error_sum: u32,
    drift: i32,
    bias: i32,
    count: i32,
}

const FIRST: GolombState = GolombState {
    error_sum: 4,
    drift: 0,
    bias: 0,
    count: 1,
};

impl GolombState {
    /// Reads a difference.
    #[inline(always)]
    fn read(&mut self, bits: &mut BitReader, size: u32) -> i32 {
        let mut k = 0;
        // No code has more than 32 bits.
        while k < 20 && (self.count as u32) << k < self.error_sum {
            k += 1;
        }
        let word = bits.peek(32);
        let zeros = word.leading_zeros();
        let value = if zeros < 12 {
            let rest = word >> (31 - zeros - k);
            bits.skip(zeros + 1 + k);
            // The first bit of the rest is a 1.
            rest - (1 << k) + (zeros << k)
        } else {
            bits.skip(12);
            bits.take(size) + 11
        };
        let value = (value >> 1) as i32 ^ -((value & 1) as i32);
        let value = value ^ ((2 * self.drift + self.count) >> 31);
        let shift = 32 - size;
        let difference = value.wrapping_add(self.bias) << shift >> shift;
        self.update(value);
        difference
    }

    #[inline(always)]
    fn update(&mut self, value: i32) {
        self.error_sum += value.unsigned_abs();
        self.drift += value;
        if self.count == 128 {
            self.count >>= 1;
            self.drift >>= 1;
            self.error_sum >>= 1;
        }
        self.count += 1;
        if self.drift <= -self.count {
            self.bias = (self.bias - 1).max(-128);
            self.drift = (self.drift + self.count).max(1 - self.count);
        } else if self.drift > 0 {
            self.bias = (self.bias + 1).min(127);
            self.drift = (self.drift - self.count).min(0);
        }
    }
}

/// What a slice has learned about its samples since the last key frame, for luma, chroma
/// and how opaque they are.
pub(super) enum Memory {
    Golomb(Vec<Vec<GolombState>>),
    Range(Vec<Vec<States>>),
}

impl Memory {
    /// How it is at a key frame.
    pub fn new(header: &Header, tables: &[usize]) -> Memory {
        let contexts = tables.iter().map(|&table| &header.contexts[table]);
        match header.coding {
            Coding::Golomb => Memory::Golomb(contexts.map(|c| vec![FIRST; c.count]).collect()),
            Coding::Range(_) => {
                let states = contexts.map(|contexts| match &contexts.first_states {
                    Some(states) => states.clone(),
                    None => vec![[EVEN; 32]; contexts.count],
                });
                Memory::Range(states.collect())
            }
        }
    }
}

/// The samples of a plane.
pub(super) struct Samples {
    pub width: usize,
    pub height: usize,
    pub samples: Vec<u16>,
}

/// The last two rows, with two samples to the left and one to the right.
struct Rows {
    row: Vec<i32>,
    above: Vec<i32>,
    width: usize,
}

const LEFT: usize = 2;

impl Rows {
    fn new(width: usize) -> Rows {
        let row = vec![0; LEFT + width + 1];
        Rows {
            above: row.clone(),
            row,
            width,
        }
    }

    /// Prepares for the next row. It has the one from two rows ago until it is decoded.
    fn advance(&mut self) {
        std::mem::swap(&mut self.row, &mut self.above);
        self.row[LEFT - 1] = self.above[LEFT];
        self.above[LEFT + self.width] = self.above[LEFT + self.width - 1];
    }

    fn samples(&self) -> &[i32] {
        &self.row[LEFT..][..self.width]
    }
}

/// How samples stay in their range.
#[derive(Clone, Copy)]
struct Range {
    bits: u32,
    /// Whether the largest values stand for negative ones.
    is_signed: bool,
}

impl Range {
    #[inline(always)]
    fn wrap(self, value: i32) -> i32 {
        match self.is_signed {
            true => i32::from(value as i16),
            false => value & ((1 << self.bits) - 1),
        }
    }
}

/// The middle one of the sample to the left, that above, and what continues the slope of
/// both.
#[inline(always)]
fn predict(row: &[i32], above: &[i32], x: usize) -> i32 {
    let (left, top, corner) = (row[x - 1], above[x], above[x - 1]);
    let slope = left + top - corner;
    slope.clamp(left.min(top), left.max(top))
}

impl Contexts {
    /// The number for the neighbors of a sample, and whether to turn the sign of the
    /// difference around.
    #[inline(always)]
    fn find(&self, row: &[i32], above: &[i32], x: usize) -> (usize, bool) {
        let step = |pair: usize, a: i32, b: i32| {
            i32::from(self.steps[pair][usize::from(a.wrapping_sub(b) as u8)])
        };
        let (left, top, corner) = (row[x - 1], above[x], above[x - 1]);
        let mut context = step(0, left, corner) + step(1, corner, top) + step(2, top, above[x + 1]);
        if self.has_far_pairs {
            context += step(3, row[x - 2], left) + step(4, row[x], top);
        }
        (context.unsigned_abs() as usize, context < 0)
    }
}

/// The part of a slice that is not decoded yet.
struct Decoder<'a, 'b> {
    source: Source<'a, 'b>,
    contexts: Vec<&'a Contexts>,
    /// Tells how long runs without any difference are.
    run_index: usize,
}

enum Source<'a, 'b> {
    Golomb(BitReader<'a>, &'b mut Vec<Vec<GolombState>>),
    Range(RangeCoder<'a>, &'b mut Vec<Vec<States>>),
}

impl Decoder<'_, '_> {
    /// Decodes the next row with the table for luma, chroma, or how opaque it is.
    fn row(&mut self, rows: &mut Rows, table: usize, range: Range) -> Result<()> {
        rows.advance();
        let contexts = self.contexts[table];
        let is_at_end = match &mut self.source {
            Source::Range(coder, _) => coder.is_past_end(),
            Source::Golomb(bits, _) => bits.left() == 0,
        };
        if is_at_end {
            return Err(Error::UnexpectedEnd);
        }
        match &mut self.source {
            Source::Range(coder, states) => {
                range_row(coder, &mut states[table], contexts, rows, range);
            }
            Source::Golomb(bits, states) => {
                let index = &mut self.run_index;
                golomb_row(bits, &mut states[table], contexts, rows, range, index);
            }
        }
        Ok(())
    }

    fn plane(&mut self, out: &mut Samples, table: usize, range: Range) -> Result<()> {
        self.run_index = 0;
        let mut rows = Rows::new(out.width);
        for line in out.samples.chunks_exact_mut(out.width) {
            self.row(&mut rows, table, range)?;
            for (out, &sample) in line.iter_mut().zip(rows.samples()) {
                *out = sample as u16;
            }
        }
        Ok(())
    }

    /// Decodes green, blue and red, which are stored as green, and how the others differ
    /// from it.
    fn colors(&mut self, planes: &mut [Samples], bit_depth: u8) -> Result<()> {
        self.run_index = 0;
        let width = planes[0].width;
        let range = Range {
            bits: u32::from(bit_depth) + 1,
            is_signed: false,
        };
        let mut rows: Vec<_> = planes.iter().map(|_| Rows::new(width)).collect();
        // With 9 to 15 bits, and nothing about how opaque it is, FFmpeg has always had
        // green and blue the other way around, and so this is a part of the format.
        let is_swapped = (9..16).contains(&bit_depth) && planes.len() == 3;
        let half = 1 << bit_depth;
        let mask = half - 1;
        for y in 0..planes[0].height {
            for (plane, rows) in rows.iter_mut().enumerate() {
                self.row(rows, plane.div_ceil(2), range)?;
            }
            let mut lines = planes
                .iter_mut()
                .map(|plane| &mut plane.samples[y * width..][..width]);
            let (Some(green), Some(blue), Some(red)) = (lines.next(), lines.next(), lines.next())
            else {
                return Ok(());
            };
            if let Some(alpha) = lines.next() {
                for (out, &sample) in alpha.iter_mut().zip(rows[3].samples()) {
                    *out = (sample & mask) as u16;
                }
            }
            let (green, blue) = if is_swapped {
                (blue, green)
            } else {
                (green, blue)
            };
            let samples = [rows[0].samples(), rows[1].samples(), rows[2].samples()];
            for x in 0..width {
                let (b, r) = (samples[1][x] - half, samples[2][x] - half);
                let g = samples[0][x] - ((b + r) >> 2);
                green[x] = (g & mask) as u16;
                blue[x] = ((b + g) & mask) as u16;
                red[x] = ((r + g) & mask) as u16;
            }
        }
        Ok(())
    }
}

#[inline(never)]
fn range_row(
    coder: &mut RangeCoder,
    states: &mut [States],
    contexts: &Contexts,
    rows: &mut Rows,
    range: Range,
) {
    let end = LEFT + rows.width;
    let (row, above) = (&mut rows.row[..=end], &rows.above[..=end]);
    for x in LEFT..end {
        let (context, is_negative) = contexts.find(row, above, x);
        let difference = coder.signed(&mut states[context]);
        let difference = if is_negative {
            difference.wrapping_neg()
        } else {
            difference
        };
        row[x] = range.wrap(predict(row, above, x).wrapping_add(difference));
    }
}

#[inline(never)]
fn golomb_row(
    bits: &mut BitReader,
    states: &mut [GolombState],
    contexts: &Contexts,
    rows: &mut Rows,
    range: Range,
    run_index: &mut usize,
) {
    /// What comes next where all neighbors are alike.
    #[derive(PartialEq)]
    enum Run {
        None,
        /// Samples as expected, and then a new run.
        Whole,
        /// Samples as expected, and then another one.
        Last,
    }
    let end = LEFT + rows.width;
    let (row, above) = (&mut rows.row[..=end], &rows.above[..=end]);
    let mut run = Run::None;
    let mut run_left = 0;
    let mut x = LEFT;
    while x < end {
        let (context, is_negative) = contexts.find(row, above, x);
        if context == 0 && run == Run::None {
            run = Run::Whole;
        }
        let mut difference = 0;
        if run == Run::None {
            difference = states[context].read(bits, range.bits);
        } else {
            if run_left == 0 && run == Run::Whole {
                let size = RUN_BITS[(*run_index).min(RUN_BITS.len() - 1)];
                if bits.flag() {
                    run_left = 1 << size;
                    if x - LEFT + run_left <= rows.width {
                        *run_index += 1;
                    }
                } else {
                    run_left = bits.take(size.into()) as usize;
                    *run_index = run_index.saturating_sub(1);
                    run = Run::Last;
                }
            }
            while run_left > 1 && x + 1 < end {
                row[x] = predict(row, above, x);
                x += 1;
                run_left -= 1;
            }
            if run_left > 0 {
                run_left -= 1;
            } else {
                run = Run::None;
                difference = states[context].read(bits, range.bits);
                // It would be in the run if there was none.
                if difference >= 0 {
                    difference += 1;
                }
            }
        }
        let difference = if is_negative { -difference } else { difference };
        row[x] = range.wrap(predict(row, above, x) + difference);
        x += 1;
    }
}

/// The number of bits for the length of a run. Every whole run makes the next one longer.
const RUN_BITS: [u8; 41] = [
    0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10, 11, 12, 13,
    14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
];

/// Decodes the samples of a slice. The coder is after its header, and has all of its data.
/// Codes of Golomb start at the first byte if there is nothing before them.
/// After an error, the rest of the samples stay as they are.
pub(super) fn decode<'a>(
    header: &'a Header,
    tables: &[usize],
    mut coder: RangeCoder<'a>,
    has_start: bool,
    data: &'a [u8],
    memory: &mut Memory,
    planes: &mut [Samples],
) -> Result<()> {
    let is_new = header.version > 2;
    let source = match memory {
        Memory::Range(states) => Source::Range(coder, states),
        Memory::Golomb(states) => {
            // The end of the first part, except in versions from before it had one.
            if is_new && header.revision >= 2 {
                coder.bit(&mut 129);
            }
            let start = match has_start {
                true => (coder.position() - 1).min(data.len()),
                false => 0,
            };
            Source::Golomb(BitReader::new(&data[start..]), states)
        }
    };
    let mut decoder = Decoder {
        source,
        contexts: tables
            .iter()
            .map(|&table| &header.contexts[table])
            .collect(),
        run_index: 0,
    };
    let bit_depth = header.bit_depth;
    if header.is_rgb {
        decoder.colors(planes, bit_depth)?;
    } else {
        let range = Range {
            bits: bit_depth.into(),
            // This comes from FFmpeg too, which overlooked it at first.
            is_signed: bit_depth == 16,
        };
        let count = planes.len();
        for (number, plane) in planes.iter_mut().enumerate() {
            let table = match (number, count) {
                (0, _) => 0,
                (1, _) | (2, 3 | 4) => 1,
                _ => 2,
            };
            decoder.plane(plane, table, range)?;
        }
    }
    match decoder.source {
        Source::Golomb(bits, _) => bits.check(),
        Source::Range(coder, _) if coder.is_past_end() => Err(Error::UnexpectedEnd),
        Source::Range(mut coder, _) if is_new => {
            // There is nothing between the samples and the size of the slice.
            coder.bit(&mut 129);
            match coder.position() + 2 + if header.has_checksums { 5 } else { 0 } == data.len() {
                true => Ok(()),
                false => Err(Error::Invalid("a slice does not end where it should")),
            }
        }
        Source::Range(..) => Ok(()),
    }
}
