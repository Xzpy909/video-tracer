//! VC-3 (SMPTE ST 2019-1), which editing programs use as Avid DNxHD and DNxHR.
//!
//! Every frame stands alone. Each row of macroblocks starts at a known place, so that
//! they can be decoded at the same time.

#[cfg(test)]
mod random;
mod tables;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples, reduce};
use crate::idct;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

use tables::{Bytes, HAS_RUN, IS_LARGE, KINDS, Kind};

/// Where the first row of macroblocks is, unless there are many of them.
const DATA: usize = 0x280;
/// Where the list with the start of each row is.
const ROWS: usize = 0x170;
/// The most rows if they start at [`DATA`].
const FEW_ROWS: usize = 68;

/// Whether a header starts here. Gives the version of the format.
fn version(data: &[u8]) -> Option<u8> {
    let &[0, 0, high, low, version, ..] = data else {
        return None;
    };
    let size = usize::from(high) << 8 | usize::from(low);
    let is_valid = match version {
        1 | 2 => size == DATA,
        3 => (DATA..=0x2170).contains(&size) && size % 4 == 0,
        _ => false,
    };
    is_valid.then_some(version)
}

/// Where each frame of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let data = &stream[at..];
        if version(data).is_none() {
            // After damage, or a frame that is larger than usual, look for the next one.
            at += 1;
            continue;
        }
        starts.push(at);
        let size = Header::parse(data).map_or(DATA, |header| {
            let fields = 1 + usize::from(header.field.is_some());
            fields * header.bytes()
        });
        at += size;
    }
    if starts.is_empty() && !stream.is_empty() {
        starts.push(0);
    }
    starts
}

/// The header of a frame or a field.
struct Header {
    kind: &'static Kind,
    width: usize,
    /// The height of the whole frame.
    height: usize,
    pixel_aspect: Option<(u32, u32)>,
    /// Which lines it has, if it is only a field.
    field: Option<usize>,
    /// The number of rows of macroblocks, and where each one starts.
    rows: Vec<usize>,
    bit_depth: u8,
    is_444: bool,
    /// Whether the video is for another set of colors than usual, and which one.
    colors: u8,
    /// Whether the lines of a frame belong to two moments.
    is_interlaced: bool,
    /// Whether each macroblock has a bit for the order of its lines.
    has_line_orders: bool,
    /// Whether macroblocks have red, green and blue, unless they say otherwise.
    is_rgb: bool,
}

impl Header {
    fn parse(data: &[u8]) -> Result<Header> {
        let version = version(data).ok_or(Error::Invalid("this is no frame of DNxHD"))?;
        if data.len() < DATA {
            return Err(Error::UnexpectedEnd);
        }
        let number = |at: usize| usize::from(data[at]) << 8 | usize::from(data[at + 1]);
        let long = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        let kind = long(0x28);
        let kind = KINDS.iter().find(|known| known.number == kind);
        let kind = kind.ok_or(Error::Unsupported("this kind of DNxHD"))?;
        let bit_depth = match data[0x21] >> 5 {
            1 => 8,
            2 => 10,
            3 => 12,
            _ => return Err(Error::Invalid("the number of bits in samples")),
        };
        if kind.bit_depth.is_some_and(|depth| depth != bit_depth) {
            return Err(Error::Invalid("the number of bits in samples"));
        }
        let is_444 = data[0x2c] >> 6 & 1 != 0;
        // Older versions of the format do not have it.
        if version >= 3 && data[0x2c] >> 5 & 3 == 1 {
            return Err(Error::Unsupported("DNxHR 4:2:0"));
        }
        if bit_depth == 8 && (is_444 || kind.bit_depth.is_none()) {
            return Err(Error::Unsupported("DNxHD 4:4:4 with 8 bits"));
        }
        let (mut width, mut height) = (number(0x1a), number(0x18));
        check_size(width, height)?;
        let mut pixel_aspect = None;
        if let Some((stored, _)) = kind.size {
            // It can be less than the width that the video is made for.
            pixel_aspect = Some(reduce(width as u32, stored as u32));
            width = stored;
        }
        let count = number(0x16c);
        let field = (data[5] & 2 != 0).then_some(usize::from(data[5] & 1));
        if field.is_some() {
            if !kind.has_fields {
                return Err(Error::Unsupported("this kind of DNxHD with fields"));
            }
            // Some programs write the height of the field.
            if height.div_ceil(16) == count {
                height *= 2;
            }
        }
        let fields = 1 + usize::from(field.is_some());
        if height.div_ceil(16 * fields) != count {
            return Err(Error::Invalid("the number of rows"));
        }
        let start = match (count, version) {
            (..=FEW_ROWS, _) => DATA,
            (_, 3) => ROWS + 4 * count,
            _ => return Err(Error::Invalid("the number of rows")),
        };
        let list = data.get(ROWS..start).ok_or(Error::UnexpectedEnd)?;
        let rows = list.as_chunks().0.iter().take(count);
        let rows = rows.map(|&row| start.saturating_add(u32::from_be_bytes(row) as usize));
        Ok(Header {
            kind,
            width,
            height,
            pixel_aspect,
            field,
            rows: rows.collect(),
            bit_depth,
            is_444,
            colors: data[0x2c] >> 1 & 3,
            is_interlaced: data[0x22] >> 2 & 1 != 0,
            has_line_orders: data[6] >> 5 & 1 != 0,
            is_rgb: is_444 && data[0x2c] & 1 != 0,
        })
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    /// The size of this frame or field.
    fn bytes(&self) -> usize {
        match self.kind.bytes {
            Bytes::Fixed(bytes) => bytes,
            Bytes::PerMacroblock(bytes) => {
                let size = self.columns() * self.rows.len() * bytes / 255;
                ((size + 2048) / 4096 * 4096).max(8192)
            }
        }
    }

    fn chroma(&self) -> ChromaFormat {
        match self.is_444 {
            true => ChromaFormat::Yuv444,
            false => ChromaFormat::Yuv422,
        }
    }

    /// Whether another one can be the other field of the same frame.
    fn is_like(&self, other: &Header) -> bool {
        self.kind.number == other.kind.number
            && (self.width, self.height) == (other.width, other.height)
            && self.is_444 == other.is_444
    }
}

/// How coefficients become numbers for the transform.
struct Scale {
    /// How many more bits a large level has.
    large_bits: u32,
    half: i32,
    shift: u32,
    dc_shift: u32,
}

impl Scale {
    fn new(header: &Header) -> Scale {
        // The number for DNxHR HQX.
        let is_fine = header.is_444 || header.kind.number == 1271;
        let (large_bits, half, shift, dc_shift) = match header.bit_depth {
            8 => (4, 32, 6, 0),
            10 if is_fine => (6, 32, 6, 0),
            10 => (6, 8, 4, 0),
            _ if header.is_444 => (6, 32, 4, 2),
            _ => (6, 8, 4, 2),
        };
        Scale {
            large_bits,
            half,
            shift,
            dc_shift,
        }
    }
}

struct Codes {
    kind: &'static Kind,
    dc: Vlc,
    ac: Vlc,
    runs: Vlc,
}

/// Samples with 8 bits or more.
trait Sample: Copy + Send + Sync {
    fn from_value(value: i32) -> Self;
    fn wrap(picture: Arc<Picture<Self>>) -> Samples;
}

impl Sample for u8 {
    fn from_value(value: i32) -> u8 {
        value as u8
    }

    fn wrap(picture: Arc<Picture<u8>>) -> Samples {
        Samples::Bytes(picture)
    }
}

impl Sample for u16 {
    fn from_value(value: i32) -> u16 {
        value as u16
    }

    fn wrap(picture: Arc<Picture<u16>>) -> Samples {
        Samples::Words(picture)
    }
}

/// Part of a plane: one row of macroblocks, for both fields if there are two.
struct Area<'a, S> {
    samples: &'a mut [S],
    width: usize,
}

/// A frame or a field with its data.
struct Part<'a> {
    header: Header,
    data: &'a [u8],
}

pub(crate) struct Decoder {
    threads: usize,
    codes: Option<Codes>,
    /// The last frame, for what is lost in the next one.
    last: Option<Samples>,
}

/// What came out of all rows.
#[derive(Default)]
struct Outcome {
    missing: AtomicUsize,
    /// How many macroblocks have luma and chroma, although it need not be so.
    with_luma: AtomicUsize,
    error: Mutex<Option<Error>>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            codes: None,
            last: None,
        }
    }

    fn decode_frame(&mut self, data: &[u8], timestamp: Option<i64>) -> Result<(Frame, Result<()>)> {
        let header = Header::parse(data)?;
        if self.codes.as_ref().map(|codes| codes.kind.number) != Some(header.kind.number) {
            self.codes = Some(Codes {
                kind: header.kind,
                dc: header.kind.dc.table(),
                ac: header.kind.ac.table(),
                runs: header.kind.runs.table(),
            });
        }
        let mut result = Ok(());
        let mut parts = Vec::new();
        if let Some(field) = header.field {
            let rest = data.get(header.bytes()..).unwrap_or(&[]);
            match Header::parse(rest) {
                Ok(second) if second.is_like(&header) => parts.push(Part {
                    header: Header {
                        // This is the other one, whatever it says.
                        field: Some(1 - field),
                        ..second
                    },
                    data: rest,
                }),
                Ok(_) => result = Err(Error::Invalid("the fields of a frame are not alike")),
                Err(error) => result = Err(error),
            }
        }
        parts.insert(0, Part { header, data });
        match (parts[0].header.bit_depth, self.last.take()) {
            (8, Some(Samples::Bytes(last))) => self.decode_parts(&parts, Some(last), timestamp),
            (8, _) => self.decode_parts::<u8>(&parts, None, timestamp),
            (_, Some(Samples::Words(last))) => self.decode_parts(&parts, Some(last), timestamp),
            _ => self.decode_parts::<u16>(&parts, None, timestamp),
        }
        .map(|(frame, read)| (frame, result.and(read)))
    }

    fn decode_parts<S: Sample>(
        &mut self,
        parts: &[Part],
        last: Option<Arc<Picture<S>>>,
        timestamp: Option<i64>,
    ) -> Result<(Frame, Result<()>)> {
        let header = &parts[0].header;
        let fields = 1 + usize::from(header.field.is_some());
        let (columns, rows) = (header.columns(), header.rows.len());
        let size = (16 * columns, 16 * fields * rows);
        let last = last.filter(|last| {
            let luma = &last.planes[0];
            last.chroma == header.chroma() && (luma.width, luma.height) == size
        });
        let mut picture = match last {
            // Nobody else may have this frame any more, and then it need not be copied.
            Some(last) => Arc::unwrap_or_clone(last),
            None => {
                let gray = S::from_value(1 << (header.bit_depth - 1));
                Picture::new(size.0, size.1, header.chroma(), 3, gray)?
            }
        };

        let mut areas: Vec<(usize, Vec<Area<S>>)> =
            (0..rows).map(|row| (row, Vec::new())).collect();
        for plane in &mut picture.planes {
            let width = plane.width;
            let samples = plane.samples.chunks_mut(16 * fields * width);
            for (row, samples) in areas.iter_mut().zip(samples) {
                row.1.push(Area { samples, width });
            }
        }
        let outcome = Outcome {
            missing: ((fields - parts.len()) * columns * rows).into(),
            ..Outcome::default()
        };
        let codes = self.codes.as_ref().unwrap();
        parallel::for_each(self.threads, areas, |(row, mut areas)| {
            for part in parts {
                let decoder = RowDecoder::new(part, codes, &outcome);
                decoder.decode(row, &mut areas);
            }
        });

        let mut result = match outcome.error.into_inner().unwrap() {
            Some(error) => Err(error),
            None => Ok(()),
        };
        let missing = outcome.missing.into_inner();
        let is_large = matches!(header.colors, 1 | 2);
        let mut color = Color {
            primaries: if is_large { 9 } else { 2 },
            matrix: [1, 9, 10, 2][usize::from(header.colors)],
            ..Color::default()
        };
        if header.is_rgb {
            let all = columns * rows * fields - missing;
            match outcome.with_luma.into_inner() {
                0 => color.matrix = 0,
                count if count == all => color.matrix = 1,
                _ => result = Err(Error::Unsupported("DNxHD with a mix of color spaces")),
            }
        }
        let picture = Arc::new(picture);
        self.last = Some(S::wrap(picture.clone()));
        let mut info = FrameInfo::new(header.width, header.height, timestamp);
        info.bit_depth = header.bit_depth;
        info.pixel_aspect = header.pixel_aspect;
        info.color = color;
        info.interlaced = match header.field {
            Some(1) => Some(FieldOrder::BottomFirst),
            None if !header.is_interlaced => None,
            _ => Some(FieldOrder::TopFirst),
        };
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = missing > 0 || result.is_err();
        let samples = S::wrap(picture);
        Ok((Frame { samples, info }, result))
    }
}

/// Decodes one row of macroblocks.
struct RowDecoder<'a> {
    part: &'a Part<'a>,
    codes: &'a Codes,
    outcome: &'a Outcome,
    scale: Scale,
    /// The first coefficients of the last blocks.
    dc: [i32; 3],
    /// The weights of luma and chroma for the last macroblock.
    quantizer: u32,
    weights: [[i32; 64]; 2],
}

/// Which plane each block belongs to, and where it is in there.
const BLOCKS_422: [(usize, usize, usize); 8] = [
    (0, 0, 0),
    (0, 1, 0),
    (1, 0, 0),
    (2, 0, 0),
    (0, 0, 1),
    (0, 1, 1),
    (1, 0, 1),
    (2, 0, 1),
];
const BLOCKS_444: [(usize, usize, usize); 12] = [
    (0, 0, 0),
    (0, 1, 0),
    (1, 0, 0),
    (1, 1, 0),
    (2, 0, 0),
    (2, 1, 0),
    (0, 0, 1),
    (0, 1, 1),
    (1, 0, 1),
    (1, 1, 1),
    (2, 0, 1),
    (2, 1, 1),
];

impl<'a> RowDecoder<'a> {
    fn new(part: &'a Part<'a>, codes: &'a Codes, outcome: &'a Outcome) -> RowDecoder<'a> {
        RowDecoder {
            part,
            codes,
            outcome,
            scale: Scale::new(&part.header),
            // Gray.
            dc: [1 << (part.header.bit_depth + 2); 3],
            quantizer: 0,
            weights: [[0; 64]; 2],
        }
    }

    fn decode<S: Sample>(mut self, row: usize, areas: &mut [Area<S>]) {
        let columns = self.part.header.columns();
        let data = self.part.data.get(self.part.header.rows[row]..);
        let mut bits = BitReader::new(data.unwrap_or(&[]));
        for column in 0..columns {
            if let Err(error) = self.macroblock(&mut bits, column, areas) {
                let missing = columns - column;
                self.outcome.missing.fetch_add(missing, Ordering::Relaxed);
                self.outcome.error.lock().unwrap().get_or_insert(error);
                return;
            }
        }
    }

    fn macroblock<S: Sample>(
        &mut self,
        bits: &mut BitReader,
        column: usize,
        areas: &mut [Area<S>],
    ) -> Result<()> {
        let header = &self.part.header;
        let are_mixed = header.has_line_orders && bits.flag();
        let quantizer = bits.take(if header.has_line_orders { 10 } else { 11 });
        let has_luma = bits.flag();
        if quantizer != self.quantizer {
            self.quantizer = quantizer;
            self.weights = header
                .kind
                .weights
                .map(|weights| weights.map(|weight| quantizer as i32 * i32::from(weight)));
        }
        let mut blocks = [[0; 64]; 12];
        let places = match header.is_444 {
            true => &BLOCKS_444[..],
            false => &BLOCKS_422,
        };
        for (block, &(plane, ..)) in blocks.iter_mut().zip(places) {
            self.read_block(bits, plane, block)?;
        }
        bits.check()?;
        if has_luma {
            self.outcome.with_luma.fetch_add(1, Ordering::Relaxed);
        }
        // Red, green and blue come in this order, but green is first in frames.
        let order = match header.is_rgb && !has_luma {
            true => [2, 0, 1],
            false => [0, 1, 2],
        };

        let most = (1 << header.bit_depth) - 1;
        let transform = match header.bit_depth {
            8 => idct::simple,
            10 => idct::vc3_10,
            _ => idct::vc3_12,
        };
        let step = 1 + usize::from(header.field.is_some());
        for (block, &(plane, x, y)) in blocks.iter_mut().zip(places) {
            transform(block);
            let Area { samples, width } = &mut areas[order[plane]];
            let across = if plane > 0 && !header.is_444 { 8 } else { 16 };
            // The lower blocks have the lines between those of the upper ones, or come
            // after them.
            let (first, step) = match are_mixed {
                true => (y * step, 2 * step),
                false => (8 * y * step, step),
            };
            let first = first + header.field.unwrap_or(0);
            let start = first * *width + column * across + 8 * x;
            let lines = samples[start..].chunks_mut(step * *width);
            for (line, values) in lines.zip(block.as_chunks::<8>().0) {
                for (sample, &value) in line.iter_mut().zip(values) {
                    *sample = S::from_value(i32::from(value).clamp(0, most));
                }
            }
        }
        Ok(())
    }

    #[inline(always)]
    fn read_block(
        &mut self,
        bits: &mut BitReader,
        plane: usize,
        block: &mut idct::Block,
    ) -> Result<()> {
        let size = u32::from(self.codes.dc.read(bits)?);
        if size > 0 {
            let value = bits.take(size) as i32;
            // Those that start with 0 are negative.
            let change = match value >> (size - 1) {
                0 => value + 1 - (1 << size),
                _ => value,
            };
            let dc = &mut self.dc[plane];
            *dc = dc.wrapping_add(change << self.scale.dc_shift);
        }
        block[0] = self.dc[plane] as i16;
        let chroma = usize::from(plane > 0);
        let weights = &self.weights[chroma];
        let plain = &self.codes.kind.weights[chroma];
        let mut at = 0;
        loop {
            let code = self.codes.ac.read(bits)?;
            if code == 0 {
                return Ok(());
            }
            let is_negative = bits.flag();
            let mut level = i32::from(code & 0xff);
            if code & IS_LARGE != 0 {
                level += (bits.take(self.scale.large_bits) << 7) as i32;
            }
            if code & HAS_RUN != 0 {
                at += usize::from(self.codes.runs.read(bits)?);
            }
            at += 1;
            if at > 63 {
                return Err(Error::Invalid("too many coefficients"));
            }
            let mut value = level
                .wrapping_mul(weights[at])
                .wrapping_add(weights[at] >> 1);
            let half = self.scale.half;
            if half < 32 || i32::from(plain[at]) != half {
                value = value.wrapping_add(half);
            }
            let value = value >> self.scale.shift;
            let value = if is_negative { -value } else { value };
            block[usize::from(ZIGZAG[at])] = value as i16;
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        // Frames have it all.
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (frame, result) = self.decode_frame(data, timestamp)?;
        output.show(frame);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
