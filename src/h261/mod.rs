//! H.261 video (ITU-T H.261), which the first video calls used.
//!
//! Pictures have only two sizes. They consist of groups of 33 macroblocks, which are 11
//! macroblocks wide and 3 high.

#[cfg(test)]
mod random;
mod tables;

use std::ops::ControlFlow;
use std::sync::{Arc, LazyLock};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::idct;
use crate::motion::{self, Mode, Target};
use crate::output::Output;
use crate::picture::{ChromaFormat, Lines, Picture};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

use tables::{ADDRESSES, COEFFICIENTS, END, ESCAPE, PATTERNS, STUFFING, VECTORS};

/// How many macroblocks a group has, and how many next to each other.
const GROUP: usize = 33;
const GROUP_COLUMNS: usize = 11;

/// Where each packet of a raw stream starts. Pictures can start within a byte. The zeros at
/// their start may be cut off then.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut last = 0u32;
    for (index, &byte) in stream.iter().enumerate() {
        last = last << 8 | u32::from(byte);
        // 15 zeros, a one and four zeros.
        if index >= 2 && (4..12).any(|shift| last >> shift & 0xf_ffff == 0x10) {
            starts.push(index - 2);
        }
    }
    starts
}

struct Codes {
    addresses: Vlc,
    vectors: Vlc,
    patterns: Vlc,
    coefficients: Vlc,
}

static CODES: LazyLock<Codes> = LazyLock::new(|| Codes {
    addresses: Vlc::new(ADDRESSES),
    vectors: Vlc::new(VECTORS),
    patterns: Vlc::new(PATTERNS),
    coefficients: Vlc::new(COEFFICIENTS),
});

/// What is in the header of a macroblock.
#[derive(Debug, Clone, Copy)]
struct Kind {
    is_intra: bool,
    has_quant: bool,
    has_vector: bool,
    /// Whether the prediction is smoothed.
    is_smooth: bool,
    has_pattern: bool,
}

impl Kind {
    /// The code is so many zeros and then a one.
    fn new(zeros: u32) -> Option<Kind> {
        (zeros < 10).then_some(Kind {
            is_intra: matches!(zeros, 3 | 6),
            has_quant: matches!(zeros, 4 | 5 | 6 | 9),
            has_vector: matches!(zeros, 1 | 2 | 5 | 7 | 8 | 9),
            is_smooth: matches!(zeros, 1 | 2 | 5),
            has_pattern: matches!(zeros, 0 | 1 | 4 | 5 | 7 | 9),
        })
    }
}

/// Goes behind the start of the next group. Returns the number of the group, which is 0 for a
/// picture.
fn find_group(bits: &mut BitReader) -> Option<u32> {
    // There have to be 15 zeros and then a one.
    let mut zeros = 0;
    while bits.left() > 0 {
        let is_start = zeros >= 15;
        if !bits.flag() {
            zeros += 1;
        } else if is_start {
            return Some(bits.take(4));
        } else {
            zeros = 0;
        }
    }
    None
}

/// Skips bytes that have no meaning yet.
fn skip_extra(bits: &mut BitReader) -> Result<()> {
    while bits.flag() {
        bits.skip(8);
        bits.check()?;
    }
    Ok(())
}

/// Reads the groups of a picture, and draws on top of the last one.
struct PictureReader<'a> {
    bits: BitReader<'a>,
    last: &'a Picture<u8>,
    picture: Picture<u8>,
    quant: i32,
    /// The vector of the macroblock before.
    vector: [i32; 2],
    intra: usize,
}

impl PictureReader<'_> {
    /// Reads a group after its number. Returns how many macroblocks are missing if there is an
    /// error.
    fn read_group(&mut self, number: usize) -> std::result::Result<(), (usize, Error)> {
        self.quant = self.bits.take(5).max(1) as i32;
        skip_extra(&mut self.bits).map_err(|error| (GROUP, error))?;
        let mut next = 0;
        loop {
            match self.read_macroblock(number, &mut next) {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => return Ok(()),
                Err(error) => return Err((GROUP - next, error)),
            }
        }
    }

    /// Reads the next macroblock, unless the group is over. `next` is the number of the one after
    /// the last.
    fn read_macroblock(&mut self, group: usize, next: &mut usize) -> Result<ControlFlow<()>> {
        let bits = &mut self.bits;
        let skipped = loop {
            // The next group starts with 15 zeros. At the end, some bits are left.
            if bits.peek(15) == 0 || (bits.left() < 8 && bits.peek(7) == 0) {
                return Ok(ControlFlow::Break(()));
            }
            match CODES.addresses.read(bits)? {
                STUFFING => bits.check()?,
                more => break usize::from(more) - 1,
            }
        };
        let index = *next + skipped;
        if index >= GROUP {
            return Err(Error::Invalid("there are too many macroblocks"));
        }
        let kind = Kind::new(bits.peek(16).leading_zeros() - 16);
        let kind = kind.ok_or(Error::Invalid("the type of a macroblock"))?;
        bits.skip(bits.peek(16).leading_zeros() - 15);
        if kind.has_quant {
            self.quant = bits.take(5).max(1) as i32;
        }
        if !kind.has_vector || skipped > 0 || index.is_multiple_of(GROUP_COLUMNS) {
            self.vector = [0; 2];
        }
        if kind.has_vector {
            for part in &mut self.vector {
                let mut change = i32::from(CODES.vectors.read(bits)?);
                if change > 0 && bits.flag() {
                    change = -change;
                }
                // It is from -15 to 15, so there are two ways to read most changes.
                *part += change;
                if *part <= -16 {
                    *part += 32;
                } else if *part >= 16 {
                    *part -= 32;
                }
            }
        }
        let pattern = match kind {
            _ if kind.has_pattern => CODES.patterns.read(bits)?,
            _ if kind.is_intra => 63,
            _ => 0,
        };
        let mut blocks = [None; 6];
        for (number, block) in blocks.iter_mut().enumerate() {
            if pattern >> (5 - number) & 1 == 1 {
                *block = Some(self.read_block(kind.is_intra)?);
            }
        }
        self.bits.check()?;
        *next = index + 1;
        self.intra += usize::from(kind.is_intra);
        let column = group % 2 * GROUP_COLUMNS + index % GROUP_COLUMNS;
        let row = group / 2 * (GROUP / GROUP_COLUMNS) + index / GROUP_COLUMNS;
        self.draw((column, row), kind, blocks);
        Ok(ControlFlow::Continue(()))
    }

    fn read_block(&mut self, is_intra: bool) -> Result<idct::Block> {
        let bits = &mut self.bits;
        let mut block = [0; 64];
        let quant = self.quant;
        let scale = |level: i32| {
            let size = level.abs() * 2 * quant + ((quant - 1) | 1);
            (size * level.signum()).clamp(-2048, 2047) as i16
        };
        let mut place = 0;
        if is_intra {
            block[0] = match bits.take(8) {
                0 | 128 => return Err(Error::Invalid("the mean of a block")),
                255 => 1024,
                mean => 8 * mean as i16,
            };
            place = 1;
        } else if bits.peek(1) == 1 {
            // A block cannot be empty, so this is not its end.
            block[0] = match bits.take(2) {
                0b11 => scale(-1),
                _ => scale(1),
            };
            place = 1;
        }
        loop {
            let (run, level) = match CODES.coefficients.read(bits)? {
                END => return Ok(block),
                ESCAPE => (bits.take(6) as usize, bits.take_signed(8)),
                code => {
                    let level = i32::from(code & 0xff);
                    let level = if bits.flag() { -level } else { level };
                    (usize::from(code >> 8) - 1, level)
                }
            };
            place += run;
            let target = ZIGZAG.get(place).ok_or(Error::Invalid("a run"))?;
            block[usize::from(*target)] = scale(level);
            place += 1;
        }
    }

    /// Predicts a macroblock and adds its coefficients.
    fn draw(
        &mut self,
        (column, row): (usize, usize),
        kind: Kind,
        blocks: [Option<idct::Block>; 6],
    ) {
        for (number, plane) in self.picture.planes.iter_mut().enumerate() {
            let size = if number == 0 { 16 } else { 8 };
            let stride = plane.width;
            let samples = &mut plane.samples[size * (row * stride + column)..];
            if kind.has_vector {
                let target = Target {
                    samples,
                    stride,
                    width: size,
                    height: size,
                };
                // Without a vector, everything is there already.
                let vector = match number {
                    0 => self.vector,
                    _ => self.vector.map(|part| part / 2),
                };
                let x = 2 * ((size * column) as i32 + vector[0]);
                let y = 2 * ((size * row) as i32 + vector[1]);
                let source = self.last.planes[number].view(Lines::All);
                motion::predict(target, source, x, y, Mode::Put);
            }
            let blocks = match number {
                0 => &blocks[..4],
                _ => &blocks[number + 3..][..1],
            };
            for (index, block) in blocks.iter().enumerate() {
                let samples = &mut samples[index / 2 * 8 * stride + index % 2 * 8..];
                if kind.is_smooth {
                    smooth(samples, stride);
                }
                let Some(mut block) = *block else {
                    continue;
                };
                idct::simple(&mut block);
                match kind.is_intra {
                    true => idct::put(&block, samples, stride),
                    false => idct::add(&block, samples, stride),
                }
            }
        }
    }
}

/// Smooths 8x8 samples both ways, but not across their edges.
fn smooth(samples: &mut [u8], stride: usize) {
    let mut sums = [[0; 8]; 8];
    let at = |x: usize, y: usize| u16::from(samples[y * stride + x]);
    for (y, sums) in sums.iter_mut().enumerate() {
        for (x, sum) in sums.iter_mut().enumerate() {
            *sum = match y {
                0 | 7 => 4 * at(x, y),
                _ => at(x, y - 1) + 2 * at(x, y) + at(x, y + 1),
            };
        }
    }
    for (row, sums) in samples.chunks_mut(stride).zip(sums) {
        for x in 0..8 {
            let sum = match x {
                0 | 7 => 4 * sums[x],
                _ => sums[x - 1] + 2 * sums[x] + sums[x + 1],
            };
            row[x] = ((sum + 8) >> 4) as u8;
        }
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

impl Decoder {
    fn decode_picture(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let mut bits = BitReader::new(data);
        // Some of the zeros at the start may be missing.
        while bits.peek(1) == 0 && bits.left() > 0 {
            bits.skip(1);
        }
        if bits.take(5) != 0x10 {
            return Err(Error::Invalid("there is no picture"));
        }
        // The time, and three flags about how to show the picture.
        bits.skip(8);
        let (width, height) = match bits.flag() {
            true => (352, 288),
            false => (176, 144),
        };
        bits.skip(2);
        skip_extra(&mut bits)?;
        bits.check()?;

        self.last.take_if(|last| last.planes[0].width != width);
        let last = match &self.last {
            Some(last) => last.clone(),
            None => {
                let chroma = ChromaFormat::Yuv420;
                Arc::new(Picture::new(width, height, chroma, 3, 128)?)
            }
        };
        let mut reader = PictureReader {
            bits,
            picture: (*last).clone(),
            last: &last,
            quant: 1,
            vector: [0; 2],
            intra: 0,
        };
        let groups = if width == 352 { 12 } else { 5 };
        let mut missing = 0;
        let mut result = Ok(());
        while let Some(number) = find_group(&mut reader.bits) {
            let group = match number as usize {
                // The next picture, which should be in another packet.
                0 => break,
                number if number <= groups && (groups == 12 || number % 2 == 1) => number - 1,
                _ => {
                    result = result.and(Err(Error::Invalid("the number of a group")));
                    continue;
                }
            };
            if let Err((count, error)) = reader.read_group(group) {
                missing += count;
                result = result.and(Err(error));
            }
        }
        let all = width * height / 256;
        let missing = missing.min(all);
        if result.is_err() && missing == all {
            return result;
        }
        let is_key = reader.intra == all;
        let has_last = self.last.is_some() || is_key;
        self.is_damaged = !is_key && (self.is_damaged || !has_last) || result.is_err();
        let picture = Arc::new(reader.picture);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.pixel_aspect = Some((12, 11));
        info.is_key = is_key;
        info.missing_macroblocks = missing;
        info.is_damaged = self.is_damaged;
        output.show(Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        });
        self.last = Some(picture);
        result
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut starts = packet_starts(data);
        if starts.is_empty() {
            return Err(Error::Invalid("there is no picture"));
        }
        // Some files have the start of the next picture at the end of a packet. This is less than
        // the headers of the smallest picture need.
        let first = starts[0];
        starts.retain(|&start| start == first || data.len() - start >= 14);
        starts.push(data.len());
        let mut result = Ok(());
        for (number, range) in starts.windows(2).enumerate() {
            let timestamp = timestamp.filter(|_| number == 0);
            let data = &data[range[0]..range[1]];
            result = result.and(self.decode_picture(data, timestamp, output));
        }
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
