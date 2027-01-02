//! Apple ProRes (SMPTE RDD 36), which cameras and editing programs use.
//!
//! Every frame stands alone. It consists of slices with up to 8 macroblocks in a
//! row, and each slice has the coefficients of all its blocks mixed, so that
//! those with the same frequency are next to each other.

#[cfg(test)]
mod random;
pub(crate) mod raw;
mod tables;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples, reduce};
use crate::idct;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};

use tables::*;

const MAGIC: &[u8] = b"icpf";

/// The first column and the width of each slice in a row. They get smaller at the right edge, so
/// that they fit.
fn places(columns: usize, widest: u32) -> Vec<(usize, usize)> {
    let mut places = Vec::new();
    let mut column = 0;
    while column < columns {
        let mut size = 1 << widest;
        while size > columns - column {
            size /= 2;
        }
        places.push((column, size));
        column += size;
    }
    places
}

/// Where each frame of a raw stream starts. Every one tells its own size.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    find_frames(stream, MAGIC)
}

/// The same for ProRes RAW.
pub(crate) fn raw_packet_starts(stream: &[u8]) -> Vec<usize> {
    find_frames(stream, raw::MAGIC)
}

fn find_frames(stream: &[u8], magic: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(header) = stream.get(at..at + 8) {
        if &header[4..] != magic {
            // After damage, look for the next one.
            at += 1;
            continue;
        }
        starts.push(at);
        at += u32::from_be_bytes(header[..4].try_into().unwrap()).max(8) as usize;
    }
    if starts.is_empty() && !stream.is_empty() {
        starts.push(0);
    }
    starts
}

/// How opaque each pixel is, as it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alpha {
    None,
    Bits8,
    Bits16,
}

/// The header of a frame.
#[derive(Debug, Clone)]
struct Header {
    width: usize,
    height: usize,
    chroma: ChromaFormat,
    interlaced: Option<FieldOrder>,
    pixel_aspect: Option<(u32, u32)>,
    color: Color,
    alpha: Alpha,
    /// The weights of the coefficients by rows, for luma and for chroma.
    matrices: [[u8; 64]; 2],
}

impl Header {
    /// Reads the header. Gives the rest of the data too.
    fn parse(data: &[u8]) -> Result<(Header, &[u8])> {
        let number = |at: usize| usize::from(data[at]) << 8 | usize::from(data[at + 1]);
        if data.len() < 20 {
            return Err(Error::UnexpectedEnd);
        }
        let size = number(0);
        let rest = data.get(size..).ok_or(Error::UnexpectedEnd)?;
        if number(2) > 1 {
            return Err(Error::Unsupported("this version of ProRes"));
        }
        let (width, height) = (number(8), number(10));
        check_size(width, height)?;
        let value = |value: u8| if value == 0 { 2 } else { value };
        let color = Color {
            primaries: value(data[14]),
            transfer: value(data[15]),
            matrix: value(data[16]),
            full_range: None,
        };
        let (width_32, height_32) = (width as u32, height as u32);
        let mut matrices = [[4; 64]; 2];
        let mut at = 20;
        for index in 0..2 {
            if data[19] >> (1 - index) & 1 != 0 {
                let matrix = data.get(at..at + 64).ok_or(Error::UnexpectedEnd)?;
                matrices[index] = matrix.try_into().unwrap();
                at += 64;
            } else if index == 1 {
                matrices[1] = matrices[0];
            }
        }
        let header = Header {
            width,
            height,
            chroma: match data[12] >> 6 {
                3 => ChromaFormat::Yuv444,
                _ => ChromaFormat::Yuv422,
            },
            interlaced: match data[12] >> 2 & 3 {
                0 => None,
                1 => Some(FieldOrder::TopFirst),
                _ => Some(FieldOrder::BottomFirst),
            },
            // The aspect ratio of a pixel, or of the whole picture.
            pixel_aspect: match data[13] >> 4 {
                1 => Some((1, 1)),
                2 => Some(reduce(4 * height_32, 3 * width_32)),
                3 => Some(reduce(16 * height_32, 9 * width_32)),
                _ => None,
            },
            color,
            alpha: match data[17] & 15 {
                0 => Alpha::None,
                1 => Alpha::Bits8,
                2 => Alpha::Bits16,
                _ => return Err(Error::Invalid("the kind of alpha channel")),
            },
            matrices,
        };
        Ok((header, rest))
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    /// The number of fields that are stored one after the other, or 1.
    fn fields(&self) -> usize {
        1 + usize::from(self.interlaced.is_some())
    }

    /// The number of rows of macroblocks, in a field if there are any.
    fn rows(&self) -> usize {
        self.height.div_ceil(16 * self.fields())
    }
}

struct Slice<'a> {
    data: &'a [u8],
    /// Its first macroblock, and how many there are.
    column: usize,
    columns: usize,
}

/// A frame, or a field of it.
struct Part<'a> {
    /// The slices of each row of macroblocks.
    rows: Vec<Vec<Slice<'a>>>,
    /// Data after the end.
    rest: &'a [u8],
}

impl<'a> Part<'a> {
    fn parse(data: &'a [u8], header: &Header) -> Result<Part<'a>> {
        let first = data.get(..8).ok_or(Error::UnexpectedEnd)?;
        let header_size = usize::from(first[0] >> 3);
        let size = u32::from_be_bytes(first[1..5].try_into().unwrap()) as usize;
        if header_size < 8 || header_size > size {
            return Err(Error::Invalid("the size of a picture"));
        }
        if size > data.len() {
            return Err(Error::UnexpectedEnd);
        }
        let (data, rest) = data.split_at(size);
        let widest = first[7] >> 4;
        if widest > 3 || first[7] & 15 != 0 {
            return Err(Error::Invalid("the size of slices"));
        }
        let places = places(header.columns(), widest.into());
        // Before the slices there are the sizes of all of them.
        let count = header.rows() * places.len();
        let sizes = data[header_size..].get(..2 * count);
        let sizes = sizes.ok_or(Error::UnexpectedEnd)?;
        let mut left = &data[header_size + 2 * count..];
        let slices = sizes
            .as_chunks()
            .0
            .iter()
            .enumerate()
            .map(|(number, &size)| {
                let size = u16::from_be_bytes(size).into();
                let (data, after) = left.split_at_checked(size).unwrap_or((left, &[]));
                left = after;
                let (column, columns) = places[number % places.len()];
                Slice {
                    data,
                    column,
                    columns,
                }
            });
        let mut slices = slices.fuse();
        let rows = (0..header.rows())
            .map(|_| slices.by_ref().take(places.len()).collect())
            .collect();
        Ok(Part { rows, rest })
    }
}

/// Part of a plane: one row of macroblocks, for both fields if there are two.
struct Area<'a> {
    samples: &'a mut [u16],
    width: usize,
}

struct Row<'a> {
    planes: Vec<Area<'a>>,
    /// The slices, for each field.
    slices: Vec<Vec<Slice<'a>>>,
}

pub(crate) struct Decoder {
    threads: usize,
    /// Bits per sample, if the container tells what kind of ProRes it is.
    bit_depth: Option<u8>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            bit_depth: None,
        }
    }

    fn decode_frame(&self, data: &[u8], timestamp: Option<i64>) -> Result<(Frame, Result<()>)> {
        let data = match data {
            _ if data.get(4..8) == Some(MAGIC) => &data[8..],
            // MKV files leave out the size and the magic number.
            [0, 20..=148, 0, 0 | 1, ..] => data,
            _ => return Err(Error::Invalid("this is no frame of ProRes")),
        };
        let (header, mut data) = Header::parse(data)?;
        let is_444 = header.chroma == ChromaFormat::Yuv444;
        let bit_depth = self.bit_depth.unwrap_or(if is_444 { 12 } else { 10 });
        let fields = header.fields();
        let mut result = Ok(());
        let mut parts = Vec::new();
        for _ in 0..fields {
            match Part::parse(data, &header) {
                Ok(part) => {
                    data = part.rest;
                    parts.push(part);
                }
                Err(error) if parts.is_empty() => return Err(error),
                Err(error) => result = Err(error),
            }
        }

        let (columns, rows) = (header.columns(), header.rows());
        let planes = if header.alpha == Alpha::None { 3 } else { 4 };
        let height = 16 * fields;
        let gray = 1 << (bit_depth - 1);
        let mut picture = Picture::new(16 * columns, height * rows, header.chroma, planes, gray)?;
        let mut all: Vec<Row> = Vec::new();
        all.resize_with(rows, || Row {
            planes: Vec::new(),
            slices: Vec::new(),
        });
        for plane in &mut picture.planes {
            let width = plane.width;
            for (row, samples) in all.iter_mut().zip(plane.samples.chunks_mut(height * width)) {
                row.planes.push(Area { samples, width });
            }
        }
        let missing = columns * rows * (fields - parts.len());
        for part in parts {
            for (row, slices) in all.iter_mut().zip(part.rows) {
                row.slices.push(slices);
            }
        }
        let missing = AtomicUsize::new(missing);
        let first_damage = std::sync::Mutex::new(None);
        let context = Context {
            header: &header,
            bit_depth,
        };
        parallel::for_each(self.threads, all, |mut row| {
            for (number, slices) in row.slices.iter().enumerate() {
                let is_second = usize::from(header.interlaced == Some(FieldOrder::BottomFirst));
                let first_line = number ^ is_second;
                for slice in slices {
                    if let Err(error) = context.slice(slice, &mut row.planes, first_line) {
                        missing.fetch_add(slice.columns, Ordering::Relaxed);
                        first_damage.lock().unwrap().get_or_insert(error);
                    }
                }
            }
        });

        let mut info = FrameInfo::new(header.width, header.height, timestamp);
        info.bit_depth = bit_depth;
        info.alpha_depth = if planes == 4 { bit_depth } else { 0 };
        info.pixel_aspect = header.pixel_aspect;
        info.color = header.color;
        info.interlaced = header.interlaced;
        info.is_key = true;
        info.missing_macroblocks = missing.into_inner();
        if let Some(error) = first_damage.into_inner().unwrap() {
            result = result.and(Err(error));
        }
        info.is_damaged = result.is_err();
        let samples = Samples::Words(Arc::new(picture));
        Ok((Frame { samples, info }, result))
    }
}

impl Format for Decoder {
    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.bit_depth = match &fourcc.map(|c| c.to_ascii_uppercase()) {
            b"AP4H" | b"AP4X" => Some(12),
            b"APCO" | b"APCS" | b"APCN" | b"APCH" => Some(10),
            _ => None,
        };
    }

    /// In MKV files these are the same four characters.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if let Ok(fourcc) = config.try_into() {
            self.set_fourcc(fourcc);
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (frame, result) = self.decode_frame(data, timestamp)?;
        output.show(frame);
        result
    }

    fn reset(&mut self) {}
}

/// What all slices of a frame need.
struct Context<'a> {
    header: &'a Header,
    bit_depth: u8,
}

/// The coefficients of a plane in a slice, of up to 32 blocks.
type Blocks = [idct::Block; 32];

impl Context<'_> {
    /// Decodes a slice. `first_line` is 1 for the bottom field.
    fn slice(&self, slice: &Slice, planes: &mut [Area], first_line: usize) -> Result<()> {
        let data = slice.data;
        if data.len() < 6 {
            return Err(Error::UnexpectedEnd);
        }
        let number = |at: usize| usize::from(data[at]) << 8 | usize::from(data[at + 1]);
        let header_size = usize::from(data[0] >> 3);
        // Large scales have larger steps.
        let scale = match i32::from(data[1]) {
            scale @ 129.. => (scale.min(224) - 96) * 4,
            scale => scale.max(1),
        };
        let mut left = data.get(header_size..).ok_or(Error::UnexpectedEnd)?;
        let mut sizes = [number(2), number(4), 0];
        sizes[2] = match header_size {
            8.. => number(6),
            _ => left.len().saturating_sub(sizes[0] + sizes[1]),
        };

        let step = self.header.fields();
        let is_444 = self.header.chroma == ChromaFormat::Yuv444;
        for index in 0..3 {
            let (data, after) = left
                .split_at_checked(sizes[index])
                .ok_or(Error::UnexpectedEnd)?;
            left = after;
            let area = &mut planes[index];
            // The number of blocks next to each other in a macroblock.
            let across = if index == 0 || is_444 { 2 } else { 1 };
            let first = first_line * area.width + 8 * across * slice.column;
            let samples = &mut area.samples[first..];
            let stride = step * area.width;
            let mut blocks: Blocks = [[0; 64]; 32];
            let blocks = &mut blocks[..2 * across * slice.columns];
            // Some encoders leave out the colors of gray video.
            if index == 0 || !data.is_empty() {
                self.read_blocks(data, blocks)?;
            }
            let matrix = &self.header.matrices[usize::from(index > 0)];
            let matrix = matrix.map(|weight| (i32::from(weight) * scale) as i16);
            for (number, block) in blocks.iter_mut().enumerate() {
                for (value, weight) in block.iter_mut().zip(matrix) {
                    *value = value.wrapping_mul(weight);
                }
                // Luma has them by rows inside of a macroblock, and chroma by
                // columns.
                let (macroblock, inside) = (number / (2 * across), number % (2 * across));
                let (x, y) = match index {
                    0 => (inside % 2, inside / 2),
                    _ => (inside / 2, inside % 2),
                };
                let x = 8 * (across * macroblock + x);
                self.put(block, &mut samples[8 * y * stride + x..], stride);
            }
        }
        if let Some(area) = planes.get_mut(3) {
            let first = first_line * area.width + 16 * slice.column;
            self.read_alpha(left, area, first, step, 16 * slice.columns);
        }
        Ok(())
    }

    fn put(&self, block: &mut idct::Block, samples: &mut [u16], stride: usize) {
        match self.bit_depth {
            10 => idct::prores_10(block),
            _ => idct::prores_12(block),
        }
        // Some values are reserved for cables between devices.
        let most = (1 << self.bit_depth) - 5;
        for (line, row) in samples.chunks_mut(stride).zip(block.as_chunks::<8>().0) {
            for (sample, &value) in line[..8].iter_mut().zip(row) {
                *sample = value.clamp(4, most) as u16;
            }
        }
    }

    /// Reads all coefficients of a plane in a slice.
    fn read_blocks(&self, data: &[u8], blocks: &mut [idct::Block]) -> Result<()> {
        let mut bits = BitReader::new(data);
        // The first coefficients, each as the difference to the one before. Its
        // sign tells whether the direction changes.
        let first = read_code(&mut bits, FIRST_DC)?;
        let mut dc = ((first >> 1) as i32 ^ -((first & 1) as i32)) as i16;
        blocks[0][0] = dc;
        let mut code = 5;
        let mut is_down = false;
        for block in &mut blocks[1..] {
            code = read_code(&mut bits, DC[code.min(6) as usize])?;
            is_down = code > 0 && is_down != (code & 1 != 0);
            let size = code.div_ceil(2) as i16;
            dc = dc.wrapping_add(if is_down { size.wrapping_neg() } else { size });
            block[0] = dc;
        }
        bits.check()?;

        let scan = match self.header.interlaced {
            None => &SCAN,
            Some(_) => &SCAN_INTERLACED,
        };
        let count = blocks.len();
        let mut at = count - 1;
        let (mut run, mut level) = (4, 2);
        loop {
            let left = bits.left() as u32;
            if left == 0 || left < 32 && bits.peek(left) == 0 {
                return Ok(());
            }
            run = read_code(&mut bits, RUNS[run.min(15) as usize])?;
            at += run as usize + 1;
            level = 1 + read_code(&mut bits, LEVELS[level.min(9) as usize])?;
            let value = level as i16;
            let value = if bits.flag() {
                value.wrapping_neg()
            } else {
                value
            };
            // Blocks take turns.
            let place = scan.get(at / count);
            let place = place.ok_or(Error::Invalid("too many coefficients"))?;
            blocks[at % count][usize::from(*place)] = value;
        }
    }

    /// Reads how opaque each pixel is: differences, and how often the last value
    /// is repeated.
    fn read_alpha(&self, data: &[u8], area: &mut Area, first: usize, step: usize, width: usize) {
        let stride = step * area.width;
        let lines = area.samples[first..].chunks_mut(stride).take(16);
        let mut samples = lines.flat_map(|line| &mut line[..width]);
        if data.is_empty() {
            return samples.for_each(|sample| *sample = (1 << self.bit_depth) - 1);
        }
        let mut bits = BitReader::new(data);
        let is_16 = self.header.alpha == Alpha::Bits16;
        let (size, small) = if is_16 { (16, 7) } else { (8, 4) };
        let depth = u32::from(self.bit_depth);
        let mut value = (1u32 << size) - 1;
        loop {
            let change = if bits.flag() {
                bits.take(size) as i32
            } else {
                let change = bits.take(small) as i32;
                let size = (change + 2) >> 1;
                if change & 1 != 0 { -size } else { size }
            };
            value = value.wrapping_add_signed(change) & ((1 << size) - 1);
            let sample = match is_16 {
                true => value >> (16 - depth),
                false if depth == 12 => value << 4 | value >> 4,
                false => value << 2 | value >> 6,
            } as u16;
            let Some(first) = samples.next() else {
                return;
            };
            *first = sample;
            if bits.left() > 0 && bits.flag() {
                continue;
            }
            let count = match bits.take(4) {
                0 => bits.take(11),
                count => count,
            };
            for sample_again in samples.by_ref().take(count as usize) {
                *sample_again = sample;
            }
            if bits.left() == 0 {
                // The rest stays the same.
                return samples.for_each(|rest| *rest = sample);
            }
        }
    }
}

/// Reads a number. Small ones have a Rice code, and larger ones an exponential
/// Golomb code.
#[inline(always)]
fn read_code(bits: &mut BitReader, code: Code) -> Result<u32> {
    let next = bits.peek(32);
    let zeros = next.leading_zeros();
    if zeros > code.last_rice {
        let size = code.golomb + 2 * zeros - code.last_rice;
        if size > 31 {
            return Err(Error::Invalid("a code is too long"));
        }
        bits.skip(size);
        let value = next >> (32 - size);
        return Ok(value - (1 << code.golomb) + ((code.last_rice + 1) << code.rice));
    }
    bits.skip(zeros + 1);
    Ok(zeros << code.rice | bits.take(code.rice))
}
