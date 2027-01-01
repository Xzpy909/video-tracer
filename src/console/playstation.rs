//! The chips of PlayStation 1 and 2 that decode pictures. All blocks are like those of an intra
//! picture in MPEG-1 or MPEG-2, with the same codes.

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::idct::{self, Block};
use crate::mpeg2::tables::{END, ESCAPE, INTRA_MATRIX, NONLINEAR_SCALE};
use crate::mpeg2::{CODES, read_dc};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::{VERTICAL, ZIGZAG};
use crate::vlc::Vlc;

/// Reads coefficients up to the end of a block. `escape` reads one without a code of its own, and
/// `set` gets the place of each, its size, whether it is negative, and whether it had no code.
fn read_coefficients(
    bits: &mut BitReader,
    codes: &Vlc,
    scan: &[u8; 64],
    escape: impl Fn(&mut BitReader) -> i32,
    mut set: impl FnMut(usize, i32, bool, bool),
) -> Result<()> {
    let mut next = 1;
    loop {
        let code = codes.read(bits)?;
        let (run, level, is_negative) = match code {
            END => return bits.check(),
            ESCAPE => {
                let run = bits.take(6) as usize;
                let level = escape(bits);
                (run, level.abs(), level < 0)
            }
            _ => (usize::from(code >> 8), i32::from(code & 0xff), bits.flag()),
        };
        next += run;
        let Some(&at) = scan.get(next) else {
            return Err(Error::Invalid("a block has too many coefficients"));
        };
        set(at.into(), level, is_negative, code == ESCAPE);
        next += 1;
    }
}

/// A large enough picture for blocks of 16x16 samples.
fn new_picture((width, height): (usize, usize)) -> Result<Picture<u8>> {
    check_size(width, height)?;
    let (width, height) = (width.next_multiple_of(16), height.next_multiple_of(16));
    Picture::new(width, height, ChromaFormat::Yuv420, 3, 0)
}

/// Transforms a block and puts it into its plane. First there are four for luma.
fn put(picture: &mut Picture<u8>, (column, row): (usize, usize), index: usize, mut block: Block) {
    idct::simple(&mut block);
    let (plane, x, y) = match index {
        0..4 => (0, 16 * column + 8 * (index & 1), 16 * row + 8 * (index / 2)),
        _ => (index - 3, 8 * column, 8 * row),
    };
    let plane = &mut picture.planes[plane];
    idct::put(
        &block,
        &mut plane.samples[y * plane.width + x..],
        plane.width,
    );
}

fn show(
    picture: Picture<u8>,
    (width, height): (usize, usize),
    timestamp: Option<i64>,
    is_damaged: bool,
    full_range: bool,
    output: &mut Output,
) {
    let mut info = FrameInfo::new(width, height, timestamp);
    info.is_key = true;
    info.is_damaged = is_damaged;
    info.color.full_range = full_range.then_some(true);
    let samples = Samples::Bytes(Arc::new(picture));
    output.show(Frame { samples, info });
}

/// MDEC, the chip of the first PlayStation.
#[derive(Default)]
pub(crate) struct Mdec {
    size: Option<(usize, usize)>,
}

/// The blocks of a macroblock come with Cr and Cb first.
const MDEC_ORDER: [usize; 6] = [5, 4, 0, 1, 2, 3];

impl Mdec {
    fn read(bits: &mut BitReader, picture: &mut Picture<u8>) -> Result<()> {
        // First there are the number of codes and a command for the chip.
        bits.skip(32);
        let scale = bits.take(16) as i32;
        let version = bits.take(16);
        let (columns, rows) = (picture.planes[1].width / 8, picture.planes[1].height / 8);
        let mut dc = [128; 3];
        for unit in 0..columns * rows {
            // Down the columns.
            let place = (unit / rows, unit % rows);
            for index in MDEC_ORDER {
                let mut block = [0; 64];
                block[0] = if version <= 2 {
                    2 * bits.take_signed(10) as i16 + 1024
                } else {
                    let plane = index.saturating_sub(3);
                    dc[plane] += read_dc(bits, plane)?;
                    (8 * dc[plane]) as i16
                };
                let escape = |bits: &mut BitReader| bits.take_signed(10);
                let set = |at, level: i32, is_negative, is_escape| {
                    let weight = scale * i32::from(INTRA_MATRIX[at]);
                    let mut value = level.wrapping_mul(weight) >> 3;
                    if is_escape && level > 0 {
                        // Always odd.
                        value = (value - 1) | 1;
                    }
                    block[at] = if is_negative { -value } else { value } as i16;
                };
                read_coefficients(bits, &CODES.coefficients[0], &ZIGZAG, escape, set)?;
                put(picture, place, index, block);
            }
        }
        Ok(())
    }
}

impl Format for Mdec {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let mut picture = new_picture(size)?;
        let data = swap(data);
        if data.len() < 8 {
            return Err(Error::UnexpectedEnd);
        }
        let result = Mdec::read(&mut BitReader::new(&data), &mut picture);
        show(picture, size, timestamp, result.is_err(), true, output);
        result
    }

    fn reset(&mut self) {}
}

/// Each two bytes have the last one first here.
pub(super) fn swap(data: &[u8]) -> Vec<u8> {
    let (pairs, rest) = data.as_chunks();
    let mut swapped: Vec<u8> = pairs.iter().flat_map(|&[a, b]| [b, a]).collect();
    swapped.extend(rest.iter().flat_map(|&last| [0, last]));
    swapped
}

/// IPU, the chip of PlayStation 2.
#[derive(Default)]
pub(crate) struct Ipu {
    size: Option<(usize, usize)>,
}

/// How the pictures of [`Ipu`] are stored.
struct IpuHeader {
    dc_precision: u32,
    /// There is a bit in each macroblock for blocks of fields, which does nothing.
    has_field_flags: bool,
    scan: &'static [u8; 64],
    other_codes: bool,
    nonlinear_scale: bool,
    is_mpeg1: bool,
}

impl IpuHeader {
    fn read(bits: &mut BitReader) -> IpuHeader {
        let (is_mpeg1, nonlinear_scale, other_codes) = (bits.flag(), bits.flag(), bits.flag());
        let scan = if bits.flag() { &VERTICAL } else { &ZIGZAG };
        bits.skip(1);
        IpuHeader {
            has_field_flags: bits.flag(),
            dc_precision: bits.take(2),
            scan,
            other_codes,
            nonlinear_scale,
            is_mpeg1,
        }
    }

    fn read_block(
        &self,
        bits: &mut BitReader,
        plane: usize,
        scale: i32,
        dc: &mut i32,
    ) -> Result<Block> {
        let mut block = [0; 64];
        *dc += read_dc(bits, plane)?;
        block[0] = match self.is_mpeg1 {
            true => 8 * *dc,
            false => *dc << (3 - self.dc_precision),
        } as i16;
        let mut sum = i32::from(block[0]);
        let escape = |bits: &mut BitReader| match self.is_mpeg1 {
            false => bits.take_signed(12),
            true => match bits.take_signed(8) {
                0 => bits.take(8) as i32,
                -128 => bits.take(8) as i32 - 256,
                level => level,
            },
        };
        let set = |at, level: i32, is_negative, _| {
            let mut value = (level * scale * i32::from(INTRA_MATRIX[at])) >> 4;
            if self.is_mpeg1 && level > 0 {
                value = (value - 1) | 1;
            }
            block[at] = if is_negative { -value } else { value } as i16;
            sum += value;
        };
        let codes = &CODES.coefficients[usize::from(self.other_codes && !self.is_mpeg1)];
        read_coefficients(bits, codes, self.scan, escape, set)?;
        if !self.is_mpeg1 && sum & 1 == 0 {
            block[63] ^= 1;
        }
        Ok(block)
    }
}

impl Ipu {
    fn read(bits: &mut BitReader, picture: &mut Picture<u8>) -> Result<()> {
        let header = IpuHeader::read(bits);
        let (columns, rows) = (picture.planes[1].width / 8, picture.planes[1].height / 8);
        let mut dc = [128 << header.dc_precision; 3];
        let mut scale = 1;
        for unit in 0..columns * rows {
            if unit > 0 {
                // No macroblocks are left out.
                bits.marker()?;
            }
            // The type of the macroblock, as in intra pictures of MPEG.
            let has_scale = !bits.flag();
            if has_scale {
                bits.marker()?;
            }
            if header.has_field_flags {
                bits.skip(1);
            }
            if has_scale {
                let code = bits.take(5) as usize;
                scale = match header.nonlinear_scale {
                    true => NONLINEAR_SCALE[code].into(),
                    false => 2 * code as i32,
                };
            }
            for index in 0..6usize {
                let plane = index.saturating_sub(3);
                let block = header.read_block(bits, plane, scale, &mut dc[plane])?;
                put(picture, (unit % columns, unit / columns), index, block);
            }
        }
        Ok(())
    }
}

impl Format for Ipu {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let mut picture = new_picture(size)?;
        let result = Ipu::read(&mut BitReader::new(data), &mut picture);
        show(picture, size, timestamp, result.is_err(), false, output);
        result
    }

    fn reset(&mut self) {}
}
