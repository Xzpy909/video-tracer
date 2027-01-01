//! NotchLC. Luma has 12 bits, and blocks of pixels choose between two values or what is in between.

use std::sync::Arc;

use super::{Numbers, unpack};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::inflate::Bits;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, check_size};

pub(crate) struct Decoder {
    threads: usize,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder { threads }
    }
}

/// Pictures consist of parts with this width and height.
const SIZE: usize = 16;

/// The size of the picture, and where everything is in the unpacked data.
struct Places {
    width: usize,
    height: usize,
    /// Where the bits of each row of blocks are, counted from `luma`.
    luma_rows: usize,
    /// Two values for each block, and how many bits its rows have.
    luma_blocks: usize,
    luma: usize,
    /// Where the colors of each part are, counted from `colors`.
    color_parts: usize,
    colors: usize,
    /// What each part has in terms of transparency, if there is any.
    alpha_parts: Option<usize>,
    alpha: usize,
}

/// Starts to read at some place.
fn from(data: &[u8], at: usize) -> Result<Numbers<'_>> {
    data.get(at..).map(Numbers).ok_or(Error::UnexpectedEnd)
}

/// Starts to read a number of a table with four bytes each.
fn entry(data: &[u8], table: usize, index: usize) -> Result<usize> {
    Ok(from(data, table + 4 * index)?.long()? as usize)
}

/// A part of the three or four planes.
type Part = [[u16; SIZE]; SIZE];

/// Reads luma of four rows of pixels. `stride` is from one of these to the next.
fn read_luma(
    data: &[u8],
    places: &Places,
    y: usize,
    rows: &mut [u16],
    stride: usize,
) -> Result<()> {
    let blocks = places.width.div_ceil(4);
    let start = places.luma + entry(data, places.luma_rows, y)?;
    let mut bits = Bits::new(from(data, start)?.0);
    let mut all = from(data, places.luma_blocks + 4 * blocks * y)?;
    for x in 0..blocks {
        let block = all.long()?;
        let least = block & 0xfff;
        let difference = (block >> 12 & 0xfff).wrapping_sub(least);
        for row in 0..4 {
            let count = 1 + (block >> (24 + 2 * row) & 3);
            let most = (1 << count) - 1;
            for sample in &mut rows[row * stride + 4 * x..][..4] {
                let product = difference.wrapping_mul(bits.number(count)? as u32);
                let value = least.wrapping_add(product.wrapping_add(most - 1) / most);
                *sample = (value as i32).clamp(0, 0xfff) as u16;
            }
        }
    }
    Ok(())
}

/// Reads two colors, and fills squares with this width and height with something in between.
fn read_square(
    data: &mut Numbers,
    planes: &mut [Part; 2],
    (x, y): (usize, usize),
    size: usize,
) -> Result<()> {
    let ends = data
        .array::<4>()?
        .map(|value| i32::from(value) << 4 | i32::from(value & 15));
    let choices = data.long()?;
    for (plane, (first, second)) in planes
        .iter_mut()
        .zip([(ends[0], ends[2]), (ends[1], ends[3])])
    {
        let values: [_; 4] = std::array::from_fn(|choice| {
            (first + ((second - first) * choice as i32 + 2) / 3) as u16
        });
        for index in 0..16 {
            let (left, top) = (x + size * (index % 4), y + size * (index / 4));
            for row in &mut plane[top..][..size] {
                row[left..][..size].fill(values[(choices >> (2 * index) & 3) as usize]);
            }
        }
    }
    Ok(())
}

fn read_colors(data: &[u8], places: &Places, index: usize) -> Result<[Part; 2]> {
    let at = entry(data, places.color_parts, index)?;
    let mut data = from(data, places.colors.saturating_add(at.saturating_mul(4)))?;
    let mut planes = [[[0; SIZE]; SIZE]; 2];
    let (are_whole, has_small) = (data.word()?, data.word()? > 0);
    if are_whole == 0 && !has_small {
        read_square(&mut data, &mut planes, (0, 0), 4)?;
        return Ok(planes);
    }
    for quarter in 0..4 {
        let (x, y) = (8 * (quarter % 2), 8 * (quarter / 2));
        if are_whole >> quarter & 1 > 0 {
            read_square(&mut data, &mut planes, (x, y), 2)?;
        } else if has_small {
            for small in 0..4 {
                let place = (x + 4 * (small % 2), y + 4 * (small / 2));
                read_square(&mut data, &mut planes, place, 1)?;
            }
        }
    }
    Ok(planes)
}

fn read_alpha(data: &[u8], places: &Places, parts: usize, index: usize) -> Result<Part> {
    let mut plane = [[0; SIZE]; SIZE];
    let mut kinds = entry(data, parts, 2 * index)?;
    let at = entry(data, parts, 2 * index + 1)?;
    let mut blocks = Numbers(&[]);
    if (0..16).any(|block| kinds >> (2 * block) & 2 > 0) {
        blocks = from(data, places.alpha.saturating_add(at.saturating_mul(4)))?;
    }
    for block in 0..16 {
        let values = match kinds & 3 {
            0 => [0; 16],
            1 => [0xfff; 16],
            2 => {
                // Each of these blocks has two values, and each pixel one of eight steps.
                let block = u64::from_le_bytes(blocks.array()?);
                let widen = |value: u64| ((value & 0xff) << 4 | (value & 0xff) >> 4) as i32;
                let (first, second) = (widen(block), widen(block >> 8));
                std::array::from_fn(|index| {
                    let step = (block >> (16 + 3 * index) & 7) as i32;
                    ((first * (7 - step) + second * step + 3) / 7) as u16
                })
            }
            _ => return Err(Error::Invalid("the kind of transparency")),
        };
        kinds >>= 2;
        for (row, values) in values.as_chunks::<4>().0.iter().enumerate() {
            plane[4 * (block / 4) + row][4 * (block % 4)..][..4].copy_from_slice(values);
        }
    }
    Ok(plane)
}

/// 16 rows of the picture.
struct Rows<'a> {
    planes: Vec<&'a mut [u16]>,
    error: Option<Error>,
}

fn read_rows(data: &[u8], places: &Places, y: usize, planes: &mut [&mut [u16]]) -> Result<()> {
    let across = places.width.div_ceil(SIZE);
    let stride = SIZE * across;
    let (luma, others) = planes.split_first_mut().unwrap();
    for (row, samples) in luma.chunks_mut(4 * stride).enumerate() {
        let y = SIZE / 4 * y + row;
        if 4 * y < places.height {
            read_luma(data, places, y, samples, stride)?;
        }
    }
    for x in 0..across {
        let index = across * y + x;
        let mut put = |plane: usize, part: &Part| {
            for (row, samples) in others[plane].chunks_mut(stride).zip(part) {
                row[SIZE * x..][..SIZE].copy_from_slice(samples);
            }
        };
        for (plane, part) in read_colors(data, places, index)?.iter().enumerate() {
            put(plane, part);
        }
        if let Some(parts) = places.alpha_parts {
            put(2, &read_alpha(data, places, parts, index)?);
        }
    }
    Ok(())
}

fn read_places(data: &[u8]) -> Result<Places> {
    let mut header = Numbers(data);
    let mut next = || Ok::<usize, Error>(header.long()? as usize);
    let (width, height) = (next()?, next()?);
    // Most numbers count in steps of four bytes.
    let mut place = || Ok::<usize, Error>(next()?.saturating_mul(4));
    let [color_parts, luma_blocks, alpha_parts, colors] = [place()?, place()?, place()?, place()?];
    let luma_size = next()?;
    let colors_size = next()?.saturating_mul(4);
    // This is the size of the transparency. Without any it can have a wrong value.
    next()?;
    let end = next()?;
    Ok(Places {
        width,
        height,
        luma_rows: data.len() - header.0.len(),
        luma_blocks,
        luma: end
            .checked_sub(luma_size)
            .ok_or(Error::Invalid("the places in the data"))?,
        color_parts,
        colors,
        alpha_parts: (alpha_parts != colors).then_some(alpha_parts),
        alpha: colors.saturating_add(colors_size),
    })
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut data = Numbers(data);
        if data.array()? != *b"1CLN" {
            return Err(Error::Invalid("this is not NotchLC"));
        }
        let size = data.long()? as usize;
        data.long()?;
        let packed = data.long()?;
        // No way to pack data makes it more than 255 times smaller.
        if size / 256 > data.0.len() {
            return Err(Error::UnexpectedEnd);
        }
        let (unpacked, result) = match packed {
            0 => unpack::lzf(data.0, size),
            1 => unpack::lz4(data.0, size),
            2 => (data.0.to_vec(), Ok(())),
            _ => return Err(Error::Unsupported("another way to pack the data")),
        };
        let places = read_places(&unpacked)?;
        let (width, height) = (places.width, places.height);
        check_size(width, height)?;
        let (across, down) = (width.div_ceil(SIZE), height.div_ceil(SIZE));
        // Each part has at least four bytes that tell where its colors are.
        if across * down > unpacked.len() / 4 {
            return Err(Error::UnexpectedEnd);
        }
        let count = if places.alpha_parts.is_some() { 4 } else { 3 };
        let chroma = ChromaFormat::Yuv444;
        let mut picture = Picture::new(SIZE * across, SIZE * down, chroma, count, 0)?;
        let planes = picture.planes.iter_mut();
        let mut planes: Vec<_> = planes
            .map(|plane| plane.samples.chunks_mut(SIZE * plane.width))
            .collect();
        let mut rows: Vec<_> = (0..down)
            .map(|_| Rows {
                planes: planes.iter_mut().map(|rows| rows.next().unwrap()).collect(),
                error: None,
            })
            .collect();
        let work = rows.iter_mut().enumerate().collect();
        parallel::for_each(self.threads, work, |(y, rows)| {
            rows.error = read_rows(&unpacked, &places, y, &mut rows.planes).err();
        });
        let result = result.and(rows.iter().find_map(|rows| rows.error).map_or(Ok(()), Err));
        drop(rows);

        let mut info = FrameInfo::new(width, height, timestamp);
        info.bit_depth = 12;
        if count == 4 {
            info.alpha_depth = 12;
        }
        info.color = Color {
            primaries: 1,
            transfer: 13,
            matrix: 1,
            full_range: Some(true),
        };
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Words(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
