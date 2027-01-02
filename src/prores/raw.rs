//! ProRes RAW, which has what the sensor of a camera sees. Each tile of a picture has four
//! small ones, one for each place of the sensor's pattern, and no prediction.

use std::sync::{Arc, Mutex};

use super::tables::{Code, SCAN_INTERLACED, raw as tables};
use super::{places, read_code};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::idct;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::sensor::SensorPattern;

pub(super) const MAGIC: &[u8] = b"prrf";

/// The place of each small picture, in the order of the data.
const PARTS: [(usize, usize); 4] = [(0, 1), (1, 0), (1, 1), (0, 0)];

struct Header {
    size: (usize, usize),
    /// The most columns of 16 samples in a tile, as a power of two.
    widest: u32,
    weights: [u8; 64],
    curve: [u16; 8],
}

/// The curve of files that have none.
const CURVE: [u16; 8] = [0, 512, 1024, 2048, 4096, 8192, 16384, 32768];

impl Header {
    /// Reads the header. Gives the rest of the data too.
    fn parse(data: &[u8]) -> Result<(Header, &[u8])> {
        let magic = data.get(4..8).ok_or(Error::UnexpectedEnd)?;
        if magic != MAGIC {
            return Err(Error::Invalid("this is no frame of ProRes RAW"));
        }
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let data = data.get(8..size).ok_or(Error::UnexpectedEnd)?;
        let header_size = data
            .first_chunk()
            .map_or(0, |&size| u16::from_be_bytes(size));
        if header_size < 62 {
            return Err(Error::Invalid("the size of the header"));
        }
        let (header, rest) =
            (data.split_at_checked(header_size.into())).ok_or(Error::UnexpectedEnd)?;
        // What is not there is 0.
        let number = |at: usize| {
            let bytes = header.get(at..at + 2);
            bytes.map_or(0, |bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
        };
        let version = header[3];
        if version > 1 {
            return Err(Error::Unsupported("this version of ProRes RAW"));
        }
        let (width, height) = (number(8).into(), number(10).into());
        check_size(width, height)?;
        if width % 2 > 0 || height % 2 > 0 {
            return Err(Error::Invalid("the size of the picture"));
        }
        // It is not known what the others stand for.
        if number(16) & 3 != 0 {
            return Err(Error::Unsupported("this pattern of the sensor"));
        }
        let flags = number(70);
        let widest = u32::from(flags >> 1 & 7);
        if widest > 4 {
            return Err(Error::Invalid("the width of the tiles"));
        }
        let mut more = header.get(72..).unwrap_or_default();
        let mut weights = [1; 64];
        if flags & 1 > 0 {
            let split = more.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
            (weights, more) = (*split.0, split.1);
        }
        let mut curve = CURVE;
        if flags & 0x10 > 0 {
            let values: &[u8; 16] = more.first_chunk().ok_or(Error::UnexpectedEnd)?;
            curve = std::array::from_fn(|i| u16::from_be_bytes([values[2 * i], values[2 * i + 1]]));
        }
        let header = Header {
            size: (width, height),
            widest,
            weights,
            curve,
        };
        Ok((header, rest))
    }
}

/// Tiles next to each other, and the samples of their 16 rows.
struct Row<'a> {
    tiles: Vec<&'a [u8]>,
    samples: &'a mut [u16],
}

/// Gives a value with the camera's curve undone. That has eight points, and straight lines between
/// them.
fn straighten(value: i32, curve: &[u16; 8]) -> u16 {
    let value = (value + 0x8000).clamp(0, 0xffff) as u32;
    let (point, part) = ((value >> 13) as usize, value & 0x1fff);
    let start = curve[point];
    // The end of the last line is 65536.
    let end = curve.get(point + 1).copied().unwrap_or(0);
    let step = u32::from(end.wrapping_sub(start));
    let value = ((u32::from(start) << 13) + step * part + 0x1000) >> 13;
    value.min(0xffff) as u16
}

/// Decodes a tile, which is `columns` times 16 samples wide and starts at `samples`.
fn read_tile(
    data: &[u8],
    header: &Header,
    columns: usize,
    samples: &mut [u16],
    stride: usize,
) -> Result<()> {
    let &[first, scale, a, b, c, d, e, f, ..] = data else {
        return Err(Error::UnexpectedEnd);
    };
    let weights = (header.weights).map(|weight| i32::from(weight) * i32::from(scale));
    let mut left = data
        .get(usize::from(first >> 3)..)
        .ok_or(Error::UnexpectedEnd)?;
    let sizes = [[a, b], [c, d], [e, f]].map(|size| usize::from(u16::from_be_bytes(size)));
    for (number, (x, y)) in PARTS.into_iter().enumerate() {
        let size = sizes.get(number).copied().unwrap_or(left.len());
        let part = left.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        left = part.1;
        let mut blocks = [[0; 64]; 16];
        let blocks = &mut blocks[..columns];
        // What the data has no codes for is 0. Nothing but zeros may be left then.
        let mut bits = BitReader::new(part.0);
        let is_damaged = read_blocks(&mut bits, blocks).is_none() && bits.peek(32) != 0;
        for (number, block) in blocks.iter_mut().enumerate() {
            for (value, weight) in block.iter_mut().zip(weights) {
                *value = value.saturating_mul(weight).clamp(-0x8000, 0x7fff);
            }
            idct::prores_raw(block);
            let start = 16 * number + x;
            let rows = samples.chunks_mut(stride).skip(y).step_by(2);
            for (row, values) in rows.zip(block.as_chunks::<8>().0) {
                for (sample, &value) in row[start..].iter_mut().step_by(2).zip(values) {
                    *sample = straighten(value, &header.curve);
                }
            }
        }
        if is_damaged {
            return Err(Error::Invalid("a code is too long"));
        }
    }
    Ok(())
}

/// Reads a number. There is none left where the data ends, or where only zeros follow.
fn read_number(bits: &mut BitReader, code: Code) -> Option<u32> {
    match bits.left() == 0 || bits.peek(32) == 0 {
        true => None,
        false => read_code(bits, code).ok(),
    }
}

/// Reads the coefficients up to the last one, or to where the data ends.
fn read_blocks(bits: &mut BitReader, blocks: &mut [[i32; 64]]) -> Option<()> {
    let first = read_number(bits, tables::FIRST_DC)?;
    let mut dc = (first >> 1) as i32 ^ -((first & 1) as i32);
    blocks[0][0] = dc;
    let mut last = 0;
    let mut is_down = false;
    for (number, block) in blocks.iter_mut().enumerate().skip(1) {
        let code = match number {
            1 => tables::SECOND_DC,
            _ => tables::dc(last),
        };
        last = read_number(bits, code)?;
        is_down = last > 0 && is_down != (last & 1 != 0);
        let size = last.div_ceil(2) as i32;
        dc = dc.wrapping_add(if is_down { -size } else { size });
        block[0] = dc;
    }

    let count = blocks.len();
    let mut level = |bits: &mut BitReader, code: Code, at: usize| {
        let size = read_number(bits, code)?;
        let value = (size as i32).wrapping_add(1);
        let value = if bits.flag() {
            value.wrapping_neg()
        } else {
            value
        };
        // Blocks take turns.
        let place = SCAN_INTERLACED[at / count];
        blocks[at % count][usize::from(place)] = value;
        Some(size)
    };
    let end = 64 * count;
    let mut at = count;
    let (mut level_code, mut run_code) = (tables::FIRST_LEVEL, tables::runs(2));
    let mut times_code = tables::FIRST_TIMES;
    while at < end {
        // How many there are without a zero between them, and then how many zeros.
        for _ in 0..read_number(bits, times_code)? {
            level_code = tables::levels(level(bits, level_code, at)?);
            at += 1;
            if at == end {
                return Some(());
            }
        }
        let run = read_number(bits, run_code)?;
        run_code = tables::runs(run);
        at += run as usize + 1;
        if at >= end {
            break;
        }
        let size = level(bits, level_code, at)?;
        level_code = tables::levels(size);
        times_code = tables::times(size);
        at += 1;
    }
    Some(())
}

pub(crate) struct Decoder {
    threads: usize,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder { threads }
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (header, data) = Header::parse(data)?;
        let (width, height) = header.size;
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        let places = places(columns, header.widest);
        // The sizes of all tiles come before them.
        let sizes = 2 * places.len() * rows;
        let (sizes, mut left) = data.split_at_checked(sizes).ok_or(Error::UnexpectedEnd)?;
        let mut tiles = sizes.as_chunks().0.iter().map(|&size| {
            let size = u16::from_be_bytes(size).into();
            let (tile, after) = left.split_at_checked(size).unwrap_or((left, &[]));
            left = after;
            tile
        });

        let gray = ChromaFormat::Gray;
        let mut picture = Picture::new(16 * columns, 16 * rows, gray, 1, 1 << 15)?;
        let plane = &mut picture.planes[0];
        let stride = plane.width;
        let work = plane.samples.chunks_mut(16 * stride).map(|samples| Row {
            tiles: tiles.by_ref().take(places.len()).collect(),
            samples,
        });
        let work: Vec<_> = work.collect();
        let result = Mutex::new(Ok(()));
        parallel::for_each(self.threads, work, |row| {
            for (tile, &(column, columns)) in row.tiles.into_iter().zip(&places) {
                let samples = &mut row.samples[16 * column..];
                let new = read_tile(tile, &header, columns, samples, stride);
                if new.is_err() {
                    *result.lock().unwrap() = new;
                }
            }
        });
        let result = result.into_inner().unwrap();

        let mut info = FrameInfo::new(width, height, timestamp);
        info.bit_depth = 16;
        info.color = Color {
            // Light as it is, without a curve.
            transfer: 8,
            full_range: Some(true),
            ..Color::default()
        };
        info.sensor = Some(SensorPattern::Rggb);
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Words(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
