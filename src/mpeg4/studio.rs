//! The studio profile of MPEG-4, which tape machines for television and cinema used. It has
//! little in common with the others: there are only I pictures, with 10 bits and 4:2:2 or 4:4:4,
//! and macroblocks can be stored without loss.

use std::sync::{Arc, LazyLock, Mutex};

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::idct;
use crate::output::Output;
use crate::parallel::for_each;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::{VERTICAL, ZIGZAG};
use crate::startcode::{Section, sections};
use crate::vlc::Vlc;

use super::headers::{read_aspect, read_difference};
use super::tables::MATRIX_INTRA;
use super::{FIRST_LAYER, LAST_LAYER, PICTURE};

pub(super) const SLICE: u8 = 0xb7;
pub(super) const EXTENSION: u8 = 0xb8;
/// What an extension with matrices starts with.
pub(super) const MATRICES: u32 = 3;

pub(super) const BIT_DEPTH: u32 = 10;
const MOST_SAMPLE: i32 = (1 << BIT_DEPTH) - 1;
const MIDDLE: i32 = 1 << (BIT_DEPTH - 1);
/// Coefficients are limited to this and one more below zero.
const MOST_COEFFICIENT: i32 = (1 << (BIT_DEPTH + 6)) - 1;

/// The samples of a macroblock, with Cb and Cr as large as Y.
type Macroblock = [[u16; 256]; 3];

/// What applies to all pictures.
#[derive(Debug, Clone, PartialEq)]
struct Layer {
    width: usize,
    height: usize,
    chroma: ChromaFormat,
    is_rgb: bool,
    pixel_aspect: Option<(u32, u32)>,
}

/// Whether this is the header of a video with the studio profile.
fn is_studio(section: &Section) -> bool {
    let is_layer = (FIRST_LAYER..=LAST_LAYER).contains(&section.code);
    is_layer && matches!(BitReader::new(section.data).take(9) & 0xff, 14 | 15)
}

/// Whether there is such a header before the first picture. `None` if there is no header.
pub(super) fn find(data: &[u8]) -> Option<bool> {
    sections(data)
        .take_while(|section| section.code != PICTURE)
        .find(|section| (FIRST_LAYER..=LAST_LAYER).contains(&section.code))
        .map(|section| is_studio(&section))
}

impl Layer {
    fn parse(bits: &mut BitReader) -> Result<Layer> {
        // Whether any picture can be the first one, the type and the version.
        bits.skip(1 + 8 + 4);
        if bits.take(2) != 0 {
            return Err(Error::Unsupported("MPEG-4 objects with a shape"));
        }
        // More about the shape, and whether there are only progressive pictures.
        bits.skip(4 + 1);
        let is_rgb = bits.flag();
        let chroma = match (bits.take(2), is_rgb) {
            (2, false) => ChromaFormat::Yuv422,
            (3, _) => ChromaFormat::Yuv444,
            _ => return Err(Error::Invalid("the size of Cb and Cr")),
        };
        if bits.take(4) != BIT_DEPTH {
            return Err(Error::Unsupported(
                "the studio profile with other than 10 bits",
            ));
        }
        bits.skip(1);
        let width = bits.take(14) as usize;
        bits.skip(1);
        let height = bits.take(14) as usize;
        bits.skip(1);
        check_size(width, height)?;
        let pixel_aspect = read_aspect(bits);
        // The frame rate, the bit rate and how large buffers have to be.
        bits.skip(4 + 2 * 16 + 16 + 3 + 11 + 1 + 16 + 1);
        if bits.flag() {
            return Err(Error::Unsupported(
                "the studio profile with coefficients of MPEG-2",
            ));
        }
        bits.check()?;
        Ok(Layer {
            width,
            height,
            chroma,
            is_rgb,
            pixel_aspect,
        })
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    fn rows(&self) -> usize {
        self.height.div_ceil(16)
    }
}

struct Header {
    interlaced: Option<FieldOrder>,
    scan: &'static [u8; 64],
    /// How many bits more the coefficients have.
    precision: u32,
    /// The same for the first ones.
    first_precision: u32,
    has_uneven_quantizers: bool,
    /// For Y, and for Cb and Cr.
    matrices: [[u8; 64]; 2],
}

impl Header {
    fn parse(bits: &mut BitReader) -> Result<Header> {
        // The time, the number of the picture, and whether it has both fields.
        bits.skip(4 * 17 + 4 + 10 + 2);
        if bits.take(2) != 0 {
            return Err(Error::Unsupported(
                "the studio profile with predicted pictures",
            ));
        }
        let mut interlaced = None;
        if bits.flag() {
            let order = match bits.flag() {
                true => FieldOrder::TopFirst,
                false => FieldOrder::BottomFirst,
            };
            bits.skip(1); // Whether to show the first field again.
            interlaced = (!bits.flag()).then_some(order);
        }
        bits.skip(1); // Whether slices reset what first coefficients are predicted from.
        let scan = match bits.flag() {
            true => &VERTICAL,
            false => &ZIGZAG,
        };
        bits.skip(1); // Whether all blocks are for frames.
        let header = Header {
            interlaced,
            scan,
            precision: bits.take(2),
            first_precision: bits.take(2),
            has_uneven_quantizers: bits.flag(),
            matrices: [MATRIX_INTRA; 2],
        };
        bits.check()?;
        Ok(header)
    }

    fn read_matrices(&mut self, bits: &mut BitReader) -> Result<()> {
        if bits.take(4) != MATRICES {
            return Ok(());
        }
        // The second and the last one are for predicted pictures.
        for planes in [0..2, 0..0, 1..2, 0..0] {
            if bits.flag() {
                let mut matrix = [0; 64];
                for &place in &ZIGZAG {
                    matrix[usize::from(place)] = bits.take(8) as u8;
                }
                self.matrices[planes].fill(matrix);
            }
        }
        bits.check()
    }

    fn read_quantizer(&self, bits: &mut BitReader) -> i32 {
        let quantizer = bits.take(5);
        match self.has_uneven_quantizers {
            true => UNEVEN_QUANTIZERS[quantizer as usize].into(),
            false => 2 * quantizer as i32,
        }
    }
}

struct Slice<'a> {
    layer: &'a Layer,
    header: &'a Header,
    bits: BitReader<'a>,
    quantizer: i32,
    /// The last first coefficient of each plane.
    last: [i32; 3],
}

impl Slice<'_> {
    /// Reads the header. Gives the number of the first macroblock too.
    fn new<'a>(layer: &'a Layer, header: &'a Header, data: &'a [u8]) -> Result<(usize, Slice<'a>)> {
        let mut bits = BitReader::new(data);
        let count = layer.columns() * layer.rows();
        let first = bits.take(count.ilog2() + 1) as usize;
        if first >= count {
            return Err(Error::Invalid("a slice starts outside of the picture"));
        }
        let quantizer = header.read_quantizer(&mut bits);
        if bits.flag() {
            bits.skip(8);
            while bits.flag() {
                bits.skip(8);
            }
        }
        bits.check()?;
        let precision = BIT_DEPTH + header.precision + header.first_precision;
        let slice = Slice {
            layer,
            header,
            bits,
            quantizer,
            last: [1 << (precision - 1); 3],
        };
        Ok((first, slice))
    }

    /// Whether only the zeros before the next start code are left. No macroblock starts with two
    /// of them.
    fn is_at_end(&self) -> bool {
        self.bits.peek(2) == 0
    }

    fn macroblock(&mut self) -> Result<Macroblock> {
        let mut macroblock = [[0; 256]; 3];
        let chroma_width = 16 >> self.layer.chroma.shifts(1).0;
        if self.bits.flag() {
            if !self.bits.flag() {
                self.bits.skip(1);
                self.quantizer = self.header.read_quantizer(&mut self.bits);
            }
            for i in 0..4 {
                self.block(&mut macroblock[0], 0, (i % 2, i / 2))?;
            }
            for i in 0..chroma_width / 2 {
                let plane = 1 + i % 2;
                self.block(&mut macroblock[plane], plane, (i / 4, i / 2 % 2))?;
            }
        } else {
            self.bits.skip(1);
            let is_backwards = self.bits.flag();
            for (plane, samples) in macroblock.iter_mut().enumerate() {
                let width = if plane == 0 { 16 } else { chroma_width };
                self.exact(samples, plane, width, is_backwards)?;
            }
        }
        self.bits.check()?;
        Ok(macroblock)
    }

    /// Reads the block at a place, counted in blocks.
    fn block(
        &mut self,
        target: &mut [u16; 256],
        plane: usize,
        (column, row): (usize, usize),
    ) -> Result<()> {
        let bits = &mut self.bits;
        let header = self.header;
        let first = match plane == 0 || self.layer.is_rgb {
            true => &CODES.first,
            false => &CODES.first_chroma,
        };
        let size = first.read(bits)?.into();
        let difference = read_difference(bits, size);
        if size > 8 {
            bits.marker()?;
        }
        let last = &mut self.last[plane];
        *last = last.wrapping_add(difference);
        let scale = (8 >> header.first_precision) * (8 >> header.precision);
        let mut block = [0; 64];
        let first = last.wrapping_mul(scale);
        block[0] = first.clamp(-MOST_COEFFICIENT - 1, MOST_COEFFICIENT);
        let mut sum = block[0] ^ 1;

        let matrix = &header.matrices[usize::from(plane > 0)];
        let mut next = 1;
        let mut codes = &CODES.groups[0];
        loop {
            let group = codes.read(bits)?;
            let (more, table) = match group {
                0 => break,
                1 => (0, 1),
                2..=6 => (group - 1, 1),
                7..=12 => (group - 6, 2),
                13..=20 => (group - 12, group - 10),
                _ => (BIT_DEPTH as u16 + header.precision as u16 + 4, 11),
            };
            codes = &CODES.groups[usize::from(table)];
            let more = u32::from(more);
            let level = match group {
                1..=6 => {
                    next += (1 << more) + bits.take(more) as usize;
                    continue;
                }
                7..=12 => {
                    next += (1 << (more - 1)) + bits.take(more - 1) as usize;
                    if bits.flag() { 1 } else { -1 }
                }
                13..=20 => read_difference(bits, more),
                _ => bits.take_signed(more),
            };
            let Some(&place) = header.scan.get(next) else {
                return Err(Error::Invalid("too many coefficients"));
            };
            next += 1;
            let place = usize::from(place);
            let factor = i32::from(matrix[place]) * self.quantizer * (8 >> header.precision);
            let level = i64::from(level) * i64::from(factor) / 16;
            let most = i64::from(MOST_COEFFICIENT);
            let level = level.clamp(-most - 1, most) as i32;
            block[place] = level;
            sum ^= level;
        }
        // So that different transforms round in the same way.
        block[63] ^= sum & 1;
        idct::studio_10(&mut block);
        let rows = target[16 * 8 * row + 8 * column..].chunks_mut(16);
        for (row, values) in rows.zip(block.as_chunks::<8>().0) {
            for (sample, &value) in row.iter_mut().zip(values) {
                *sample = value.clamp(0, MOST_SAMPLE) as u16;
            }
        }
        Ok(())
    }

    /// Reads samples that are stored without loss.
    fn exact(
        &mut self,
        target: &mut [u16; 256],
        plane: usize,
        width: usize,
        is_backwards: bool,
    ) -> Result<()> {
        let bits = &mut self.bits;
        let mean = bits.take(BIT_DEPTH) as i32;
        let parameter = match bits.take(4) {
            size @ 1..=11 => size,
            15 => 0,
            _ => return Err(Error::Invalid("the size of the samples")),
        };
        if mean == 0 {
            return Err(Error::Invalid("the mean of the samples"));
        }
        self.last[plane] = mean << (self.header.precision + self.header.first_precision);
        let mut above = [MIDDLE; 16];
        for y in 0..16 {
            let (mut left, mut corner) = (MIDDLE, MIDDLE);
            for (x, above) in above[..width].iter_mut().enumerate() {
                let zeros = (bits.peek(12) << 20).leading_zeros();
                let number = match zeros {
                    0..=10 => {
                        bits.skip(zeros + 1);
                        (zeros << parameter) + bits.take(parameter)
                    }
                    11 => {
                        bits.skip(12);
                        bits.take(BIT_DEPTH)
                    }
                    _ => return Err(Error::Invalid("there is no such code")),
                } as i32;
                let difference = (number >> 1) ^ -(number & 1);
                let (low, high) = (left.min(*above), left.max(*above));
                let expected = (left + *above - corner).clamp(low, high);
                // The sign depends on which side is more likely.
                let middle = match (low.min(corner) + high.max(corner)) >> 1 {
                    middle if middle == expected => mean,
                    middle => middle,
                };
                let difference = match middle > expected {
                    true => -difference,
                    false => difference,
                };
                corner = *above;
                left = (expected + difference) & MOST_SAMPLE;
                *above = left;
                let place = match is_backwards {
                    true => 16 * (15 - y) + width - 1 - x,
                    false => 16 * y + x,
                };
                target[place] = left as u16;
            }
        }
        Ok(())
    }
}

// Codes are given by what they stand for and how many bits they have. Each one is the last one
// plus 1. `NONE` is for those that are not used.
const NONE: u8 = 255;

/// The size of the first coefficient, in Y and in RGB.
#[rustfmt::skip]
pub(super) const FIRST: [(u8, u8); 19] = [
    (2, 4), (10, 4), (3, 4), (1, 5), (0, 6), (11, 7), (12, 8), (13, 9), (14, 10), (15, 11),
    (16, 12), (17, 13), (18, 13), (7, 3), (6, 3), (8, 3), (5, 3), (9, 3), (4, 3),
];

/// The same in Cb and Cr.
#[rustfmt::skip]
pub(super) const FIRST_CHROMA: [(u8, u8); 19] = [
    (0, 4), (8, 4), (1, 4), (9, 5), (10, 6), (11, 7), (12, 8), (13, 9), (14, 10), (15, 11),
    (16, 12), (17, 13), (18, 13), (5, 3), (4, 3), (6, 3), (3, 3), (7, 3), (2, 3),
];

/// What kind of coefficient follows, which also chooses the table for the next one.
#[rustfmt::skip]
pub(super) const GROUPS: [&[(u8, u8)]; 12] = [
    &[
        (NONE, 6), (21, 13), (6, 13), (5, 12), (4, 11), (20, 10), (3, 9), (12, 8), (11, 7),
        (10, 7), (2, 7), (19, 6), (18, 6), (9, 6), (8, 5), (17, 4), (7, 4), (1, 4), (0, 4),
        (16, 3), (15, 3), (14, 3), (13, 2),
    ],
    &[
        (NONE, 6), (21, 8), (20, 8), (19, 7), (18, 5), (17, 4), (16, 3), (15, 2), (14, 1),
    ],
    &[
        (NONE, 6), (NONE, 15), (20, 15), (19, 14), (6, 14), (5, 14), (21, 13), (18, 13), (17, 11),
        (12, 10), (4, 9), (16, 8), (3, 7), (15, 6), (11, 6), (2, 5), (1, 5), (10, 4), (9, 4),
        (14, 3), (8, 3), (7, 3), (0, 3), (13, 2),
    ],
    &[
        (NONE, 6), (20, 13), (12, 13), (6, 13), (5, 13), (21, 12), (19, 12), (18, 10), (4, 9),
        (11, 8), (17, 7), (16, 6), (3, 6), (15, 5), (10, 5), (2, 5), (0, 5), (9, 4), (8, 4),
        (1, 4), (7, 3), (14, 2), (13, 2),
    ],
    &[
        (NONE, 6), (NONE, 15), (12, 15), (6, 14), (21, 13), (20, 13), (5, 13), (19, 11), (11, 10),
        (4, 9), (18, 8), (10, 7), (3, 7), (0, 7), (17, 6), (16, 6), (9, 6), (2, 5), (8, 4),
        (1, 4), (15, 3), (7, 3), (14, 2), (13, 2),
    ],
    &[
        (NONE, 6), (NONE, 15), (20, 15), (12, 14), (11, 13), (6, 13), (5, 13), (21, 12), (4, 12),
        (19, 11), (10, 11), (3, 10), (0, 10), (9, 8), (18, 7), (8, 7), (2, 7), (17, 6), (7, 5),
        (1, 5), (16, 3), (15, 2), (14, 2), (13, 2),
    ],
    &[
        (NONE, 6), (NONE, 15), (12, 15), (11, 14), (6, 14), (5, 14), (21, 12), (20, 12), (10, 12),
        (4, 11), (0, 11), (9, 10), (3, 10), (19, 8), (8, 8), (2, 8), (18, 6), (7, 6), (1, 4),
        (17, 3), (14, 3), (13, 3), (16, 2), (15, 2),
    ],
    &[
        (NONE, 6), (12, 12), (6, 12), (21, 11), (11, 11), (5, 11), (20, 10), (10, 10), (9, 9),
        (0, 9), (8, 8), (2, 8), (19, 7), (7, 7), (4, 7), (3, 7), (18, 5), (1, 5), (14, 4),
        (13, 4), (17, 2), (16, 2), (15, 2),
    ],
    &[
        (NONE, 6), (12, 13), (6, 13), (21, 12), (11, 12), (5, 12), (20, 11), (3, 11), (10, 10),
        (9, 10), (2, 10), (0, 10), (8, 9), (7, 8), (4, 8), (19, 6), (1, 6), (13, 4), (18, 3),
        (15, 3), (14, 3), (17, 2), (16, 2),
    ],
    &[
        (NONE, 6), (12, 12), (11, 12), (6, 12), (0, 12), (21, 10), (10, 10), (5, 10), (20, 8),
        (9, 8), (2, 8), (8, 7), (7, 7), (4, 6), (3, 6), (1, 6), (13, 5), (19, 4), (14, 4),
        (16, 3), (15, 3), (18, 2), (17, 2),
    ],
    &[
        (NONE, 6), (12, 13), (6, 13), (5, 13), (0, 13), (4, 11), (11, 10), (21, 9), (10, 9),
        (9, 9), (8, 8), (2, 8), (7, 7), (1, 7), (20, 6), (14, 5), (13, 5), (15, 4), (3, 4),
        (17, 3), (16, 3), (19, 2), (18, 2),
    ],
    &[
        (NONE, 6), (6, 11), (5, 11), (12, 10), (11, 10), (0, 10), (21, 9), (10, 9), (4, 9),
        (3, 9), (9, 8), (8, 6), (2, 6), (7, 5), (1, 5), (18, 4), (17, 4), (16, 4), (15, 4),
        (19, 3), (14, 3), (13, 3), (20, 2),
    ],
];

const UNEVEN_QUANTIZERS: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64,
    72, 80, 88, 96, 104, 112,
];

struct Codes {
    first: Vlc,
    first_chroma: Vlc,
    groups: [Vlc; 12],
}

static CODES: LazyLock<Codes> = LazyLock::new(|| Codes {
    first: Vlc::new(codes(&FIRST)),
    first_chroma: Vlc::new(codes(&FIRST_CHROMA)),
    groups: GROUPS.map(|group| Vlc::new(codes(group))),
});

/// The bits of each code, its length and what it stands for.
pub(super) fn codes(lengths: &[(u8, u8)]) -> Vec<(u32, u8, u16)> {
    let mut next = 0u32;
    let mut codes = Vec::new();
    for &(value, length) in lengths {
        if value != NONE {
            codes.push((next >> (16 - length), length, value.into()));
        }
        next += 1 << (16 - length);
    }
    codes
}

/// Decodes the pictures. They do not depend on each other.
pub(super) struct Decoder {
    threads: usize,
    layer: Option<Layer>,
    /// The last picture, which shows where a damaged one has nothing.
    last: Option<Arc<Picture<u16>>>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            layer: None,
            last: None,
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
    }

    /// Reads the header of the video, if it is there.
    pub fn configure(&mut self, data: &[u8]) -> Result<()> {
        if let Some(section) = sections(data).find(is_studio) {
            self.layer = Some(Layer::parse(&mut BitReader::new(section.data))?);
        }
        Ok(())
    }

    pub fn decode(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        self.configure(data)?;
        let Some(layer) = &self.layer else {
            return Err(Error::Missing("a header of MPEG-4 video"));
        };
        let mut sections = sections(data).skip_while(|section| section.code != PICTURE);
        let Some(section) = sections.next() else {
            return Ok(());
        };
        let mut header = Header::parse(&mut BitReader::new(section.data))?;
        let mut slices = Vec::new();
        let mut result = Ok(());
        for section in sections {
            match section.code {
                EXTENSION => {
                    result = result.and(header.read_matrices(&mut BitReader::new(section.data)));
                }
                SLICE => slices.push(section.data),
                _ => {}
            }
        }
        if slices.is_empty() {
            return Err(Error::Missing("the slices of a picture"));
        }

        let (columns, rows) = (layer.columns(), layer.rows());
        let last = self.last.take().filter(|last| {
            let plane = &last.planes[0];
            (plane.width, plane.height) == (16 * columns, 16 * rows) && last.chroma == layer.chroma
        });
        let picture = match last {
            Some(last) => Arc::unwrap_or_clone(last),
            None => Picture::new(16 * columns, 16 * rows, layer.chroma, 3, MIDDLE as u16)?,
        };
        let state = Mutex::new((picture, vec![false; columns * rows], result));
        for_each(self.threads, slices, |data| {
            let mut macroblocks = Vec::new();
            let mut first = 0;
            let result = Slice::new(layer, &header, data).and_then(|(start, mut slice)| {
                first = start;
                while start + macroblocks.len() < columns * rows && !slice.is_at_end() {
                    macroblocks.push(slice.macroblock()?);
                }
                Ok(())
            });
            let mut state = state.lock().unwrap();
            let (picture, is_there, all) = &mut *state;
            for (index, macroblock) in (first..).zip(&macroblocks) {
                is_there[index] = true;
                copy(picture, (index % columns, index / columns), macroblock);
            }
            if all.is_ok() {
                *all = result;
            }
        });
        let (picture, is_there, result) = state.into_inner().unwrap();
        let missing = is_there.iter().filter(|&&is_there| !is_there).count();
        let picture = Arc::new(picture);
        self.last = Some(picture.clone());
        if missing == is_there.len() {
            return result.and(Err(Error::Missing("the slices of a picture")));
        }
        let mut info = FrameInfo::new(layer.width, layer.height, timestamp);
        info.bit_depth = BIT_DEPTH as u8;
        info.pixel_aspect = layer.pixel_aspect;
        if layer.is_rgb {
            info.color = Color {
                matrix: 0,
                ..Color::default()
            };
        }
        info.is_key = true;
        info.interlaced = header.interlaced;
        info.missing_macroblocks = missing;
        info.is_damaged = result.is_err() || missing > 0;
        output.show(Frame {
            samples: Samples::Words(picture),
            info,
        });
        result
    }
}

fn copy(picture: &mut Picture<u16>, (column, row): (usize, usize), macroblock: &Macroblock) {
    let shift = picture.chroma.shifts(1).0;
    for (index, (plane, samples)) in picture.planes.iter_mut().zip(macroblock).enumerate() {
        let width = if index == 0 { 16 } else { 16 >> shift };
        let start = 16 * row * plane.width + width * column;
        let rows = plane.samples[start..].chunks_mut(plane.width);
        for (row, samples) in rows.zip(samples.as_chunks::<16>().0) {
            row[..width].copy_from_slice(&samples[..width]);
        }
    }
}
