//! Advanced Professional Video (RFC 9924), which phones and cameras record for editing.
//!
//! Every frame stands alone. It consists of large tiles, and in each of them every plane has
//! data of its own, so that all of these can be decoded at the same time.

#[cfg(test)]
mod random;

use std::sync::{Arc, Mutex};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::idct;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::ZIGZAG;

const SIGNATURE: &[u8] = b"aPv1";

/// The kind of unit with the main picture. There can also be others, such as a preview.
const PRIMARY_FRAME: u8 = 1;

/// Where each packet of a raw stream starts. Every one tells its own size.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(header) = stream.get(at..at + 8) {
        if &header[4..] != SIGNATURE {
            // After damage, look for the next one.
            at += 1;
            continue;
        }
        starts.push(at);
        at += 4 + u32::from_be_bytes(header[..4].try_into().unwrap()).max(4) as usize;
    }
    if starts.is_empty() && !stream.is_empty() {
        starts.push(0);
    }
    starts
}

/// Takes some bytes that come after their size.
fn take_sized<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (size, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
    let size = u32::from_be_bytes(*size) as usize;
    let (taken, rest) = rest.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
    *data = rest;
    Ok(taken)
}

/// Finds the main picture in a packet.
fn find_frame(packet: &[u8]) -> Result<&[u8]> {
    let mut data = match packet {
        // Raw streams have the size of the packet first.
        [_, _, _, _, rest @ ..] if rest.starts_with(SIGNATURE) => rest,
        _ => packet,
    };
    data = data
        .strip_prefix(SIGNATURE)
        .ok_or(Error::Invalid("this is no packet of APV"))?;
    while !data.is_empty() {
        let rest = data.get(4..).unwrap_or(&[]);
        let unit = match rest.first() {
            // If the end is missing, there are still some tiles.
            Some(&PRIMARY_FRAME) => take_sized(&mut data).unwrap_or(rest),
            _ => take_sized(&mut data)?,
        };
        // The kind, a number for the group, and a zero.
        let (header, unit) = unit.split_first_chunk::<4>().ok_or(Error::UnexpectedEnd)?;
        if header[0] == PRIMARY_FRAME {
            return Ok(unit);
        }
    }
    Err(Error::Missing("the main picture"))
}

/// The header of a frame.
struct Header {
    width: usize,
    height: usize,
    chroma: ChromaFormat,
    planes: usize,
    bit_depth: u8,
    color: Color,
    /// The weights of the coefficients by rows, for each plane.
    matrices: [[u8; 64]; 4],
    /// The size of a tile in macroblocks. Those at the right and at the bottom can be smaller.
    tile: (usize, usize),
}

impl Header {
    /// Reads the header. Gives the rest of the data too.
    fn parse(data: &[u8]) -> Result<(Header, &[u8])> {
        let mut bits = BitReader::new(data);
        // The profile, the level, the band, and five zeros.
        bits.skip(8 + 8 + 3 + 5);
        let width = bits.take(24) as usize;
        let height = bits.take(24) as usize;
        check_size(width, height)?;
        let (chroma, planes) = match bits.take(4) {
            0 => (ChromaFormat::Gray, 1),
            2 => (ChromaFormat::Yuv422, 3),
            3 => (ChromaFormat::Yuv444, 3),
            4 => (ChromaFormat::Yuv444, 4),
            _ => return Err(Error::Invalid("the format of the colors")),
        };
        let bit_depth = 8 + bits.take(4) as u8;
        if !(10..=16).contains(&bit_depth) {
            return Err(Error::Invalid("the number of bits per sample"));
        }
        // The time since the last frame, and two bytes with zeros.
        bits.skip(8 + 8 + 8);
        let mut color = Color::default();
        if bits.flag() {
            color = Color {
                primaries: bits.take(8) as u8,
                transfer: bits.take(8) as u8,
                matrix: bits.take(8) as u8,
                full_range: Some(bits.flag()),
            };
        }
        let mut matrices = [[16; 64]; 4];
        if bits.flag() {
            for weight in matrices[..planes].as_flattened_mut() {
                *weight = bits.take(8) as u8;
            }
        }
        let tile = (bits.take(20) as usize, bits.take(20) as usize);
        let columns = width.div_ceil(16);
        let rows = height.div_ceil(16);
        if tile.0 < columns.div_ceil(20).max(16) || tile.1 < rows.div_ceil(20).max(8) {
            return Err(Error::Invalid("the tiles are too small"));
        }
        let header = Header {
            width,
            height,
            chroma,
            planes,
            bit_depth,
            color,
            matrices,
            tile,
        };
        if bits.flag() {
            // The sizes of the tiles, which are in front of these too.
            bits.skip(32 * (columns.div_ceil(tile.0) * rows.div_ceil(tile.1)) as u32);
        }
        bits.skip(8);
        bits.align();
        bits.check()?;
        Ok((header, &data[bits.position() / 8..]))
    }

    /// Splits a tile into the data of its planes, each with its quantizer.
    fn split_tile<'a>(&self, tile: &'a [u8], number: usize) -> Result<Vec<(&'a [u8], u8)>> {
        let size = 4 + 5 * self.planes + 1;
        let (header, mut rest) = tile.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        let (own, header) = header.split_at(4);
        let values = [own[0], own[1], own[2], own[3]].map(usize::from);
        if [values[0] << 8 | values[1], values[2] << 8 | values[3]] != [size, number] {
            return Err(Error::Invalid("the header of a tile"));
        }
        let (sizes, quantizers) = header.split_at(4 * self.planes);
        let mut planes = Vec::new();
        for (size, &quantizer) in sizes.as_chunks::<4>().0.iter().zip(quantizers) {
            let size = u32::from_be_bytes(*size) as usize;
            let (data, after) = rest.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
            rest = after;
            if quantizer > 3 + 6 * self.bit_depth {
                return Err(Error::Invalid("the quantizer"));
            }
            planes.push((data, quantizer));
        }
        Ok(planes)
    }
}

/// One plane of a tile.
struct Part<'a> {
    tile: usize,
    plane: usize,
    /// The part of each row that belongs to the tile.
    rows: Vec<&'a mut [u16]>,
}

/// Splits the planes into the parts that belong to each tile.
fn split_picture<'a>(picture: &'a mut Picture<u16>, header: &Header) -> Vec<Part<'a>> {
    let chroma = picture.chroma;
    let across = header.width.div_ceil(16).div_ceil(header.tile.0);
    let mut parts = Vec::new();
    for (plane, samples) in picture.planes.iter_mut().enumerate() {
        let (x, y) = chroma.shifts(plane);
        let width = (16 * header.tile.0) >> x;
        let height = (16 * header.tile.1) >> y;
        let bands = samples.samples.chunks_mut(height * samples.width);
        for (band, samples_of_band) in bands.enumerate() {
            let first = parts.len();
            parts.extend((0..across).map(|column| Part {
                tile: band * across + column,
                plane,
                rows: Vec::new(),
            }));
            for row in samples_of_band.chunks_mut(samples.width) {
                for (part, row) in parts[first..].iter_mut().zip(row.chunks_mut(width)) {
                    part.rows.push(row);
                }
            }
        }
    }
    parts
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
    /// This only repeats what the frames say.
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (header, mut data) = Header::parse(find_frame(data)?)?;
        let (columns, rows) = (header.width.div_ceil(16), header.height.div_ceil(16));
        let (across, down) = (
            columns.div_ceil(header.tile.0),
            rows.div_ceil(header.tile.1),
        );
        let mut errors = Vec::new();
        let mut tiles = Vec::new();
        for number in 0..across * down {
            let planes = take_sized(&mut data).and_then(|tile| header.split_tile(tile, number));
            tiles.push(planes.unwrap_or_else(|error| {
                errors.push((number, error));
                Vec::new()
            }));
        }

        let gray = 1 << (header.bit_depth - 1);
        let size = (16 * columns, 16 * rows);
        let mut picture = Picture::new(size.0, size.1, header.chroma, header.planes, gray)?;
        let parts = split_picture(&mut picture, &header);
        let errors = Mutex::new(errors);
        parallel::for_each(self.threads, parts, |mut part| {
            let Some(&(data, quantizer)) = tiles[part.tile].get(part.plane) else {
                return;
            };
            if let Err(error) = decode_part(&header, data, quantizer, &mut part) {
                errors.lock().unwrap().push((part.tile, error));
            }
        });

        let mut errors = errors.into_inner().unwrap();
        errors.sort_by_key(|error| error.0);
        errors.dedup_by_key(|error| error.0);
        let missing = errors.iter().map(|&(tile, _)| {
            let size = |place: usize, tile: usize, all: usize| tile.min(all - place * tile);
            size(tile % across, header.tile.0, columns) * size(tile / across, header.tile.1, rows)
        });
        let mut info = FrameInfo::new(header.width, header.height, timestamp);
        info.bit_depth = header.bit_depth;
        info.alpha_depth = if header.planes == 4 {
            header.bit_depth
        } else {
            0
        };
        info.color = header.color;
        info.is_key = true;
        info.missing_macroblocks = missing.sum();
        info.is_damaged = !errors.is_empty();
        let samples = Samples::Words(Arc::new(picture));
        output.show(Frame { samples, info });
        errors.first().map_or(Ok(()), |error| Err(error.1))
    }

    fn reset(&mut self) {}
}

/// Decodes one plane of a tile.
fn decode_part(header: &Header, data: &[u8], quantizer: u8, part: &mut Part) -> Result<()> {
    let scale = [40, 45, 51, 57, 64, 71][usize::from(quantizer % 6)] << (quantizer / 6);
    let weights = header.matrices[part.plane].map(|weight| i64::from(weight) * scale);
    let mut blocks = BlockReader {
        bits: BitReader::new(data),
        weights,
        shift: u32::from(header.bit_depth) - 2,
        last_first: 0,
        first_code: 5,
        level_code: 0,
    };
    // The number of blocks next to each other in a macroblock.
    let across = 2 >> header.chroma.shifts(part.plane).0;
    let width = part.rows.first().map_or(0, |row| row.len());
    for rows in part.rows.as_chunks_mut::<16>().0 {
        for x in (0..width).step_by(8 * across) {
            for rows in rows.as_chunks_mut::<8>().0 {
                for x in (x..).step_by(8).take(across) {
                    let (mut block, has_details) = blocks.next()?;
                    idct::apv(&mut block, has_details);
                    put(&block, rows, x, header.bit_depth);
                }
            }
        }
    }
    blocks.bits.check()
}

/// Writes a transformed block as samples.
#[inline]
fn put(block: &[i32; 64], rows: &mut [&mut [u16]], x: usize, bit_depth: u8) {
    let shift = 20 - u32::from(bit_depth);
    let (gray, most) = (1 << (bit_depth - 1), (1 << bit_depth) - 1);
    for (row, values) in rows.iter_mut().zip(block.as_chunks::<8>().0) {
        for (sample, &value) in row[x..x + 8].iter_mut().zip(values) {
            *sample = (((value + (1 << (shift - 1))) >> shift) + gray).clamp(0, most) as u16;
        }
    }
}

struct BlockReader<'a> {
    bits: BitReader<'a>,
    /// What to multiply coefficients with, and how far to shift them after that.
    weights: [i64; 64],
    shift: u32,
    /// The first coefficient of the last block.
    last_first: i32,
    /// Which codes to use for the next first coefficient, and for the one after it that is not 0.
    first_code: u32,
    level_code: u32,
}

impl BlockReader<'_> {
    /// Reads the next block. Also tells whether it has more than its first coefficient.
    #[inline]
    fn next(&mut self) -> Result<([i32; 64], bool)> {
        let bits = &mut self.bits;
        let weights = &self.weights;
        let half = 1 << (self.shift - 1);
        let scale = |level: i32, place: usize| {
            let value = (i64::from(level) * weights[place] + half) >> self.shift;
            value.clamp(-32768, 32767) as i32
        };
        let mut block = [0; 64];
        let change = read_code(bits, self.first_code)? as i32;
        let is_negative = change != 0 && bits.flag();
        self.last_first += if is_negative { -change } else { change };
        if i16::try_from(self.last_first).is_err() {
            return Err(Error::Invalid("a coefficient is too large"));
        }
        self.first_code = (change as u32 >> 1).min(5);
        block[0] = scale(self.last_first, 0);

        let mut at = 1;
        let mut run_code = 0;
        let mut level_code = self.level_code;
        loop {
            let run = read_code(bits, run_code)?;
            at += run as usize;
            if at >= 64 {
                break;
            }
            run_code = (run >> 2).min(2);
            let level = read_code(bits, level_code)? as i32 + 1;
            let is_negative = bits.flag();
            level_code = (level as u32 >> 2).min(4);
            if at == run as usize + 1 {
                self.level_code = level_code;
            }
            let level = if is_negative { -level } else { level };
            if i16::try_from(level).is_err() {
                return Err(Error::Invalid("a coefficient is too large"));
            }
            let place = usize::from(ZIGZAG[at]);
            block[place] = scale(level, place);
            at += 1;
            if at == 64 {
                break;
            }
        }
        match at {
            64 => Ok((block, block[1..].iter().any(|&value| value != 0))),
            _ => Err(Error::Invalid("too many coefficients")),
        }
    }
}

/// Reads a number. There are two short codes, and a longer one that starts with 01.
#[inline(always)]
fn read_code(bits: &mut BitReader, size: u32) -> Result<u32> {
    let next = bits.peek(32);
    if next >> 31 != 0 {
        bits.skip(1 + size);
        return Ok(next << 1 >> 1 >> (31 - size));
    }
    if next >> 30 == 0 {
        bits.skip(2 + size);
        return Ok((1 << size) + (next >> (30 - size)));
    }
    let zeros = (next << 2).leading_zeros();
    if zeros > 15 {
        return Err(Error::Invalid("a code is too long"));
    }
    bits.skip(3 + zeros);
    let first = (2 << size) + (((1 << zeros) - 1) << size);
    Ok(first + bits.take(zeros + size))
}
