//! TIFF 6.0, with what QuickTime can put into its files.

use super::{Contents, Image, Numbers, Palette, Rows, Store, check_found};
use crate::error::{Error, Result};
use crate::frame::reduce;
use crate::inflate;
use crate::picture::{ChromaFormat, Picture, check_size};

/// A list of facts about the image, each with a number as its name.
struct Facts<'a> {
    numbers: Numbers<'a>,
    /// Where the first one is.
    start: usize,
    count: usize,
}

impl Facts<'_> {
    /// The numbers of a fact. The two parts of a fraction are two numbers.
    fn get(&self, name: u16) -> Option<Vec<u32>> {
        let numbers = &self.numbers;
        let at = (0..self.count)
            .map(|index| self.start + 12 * index)
            .find(|&at| numbers.short(at) == name)?;
        let count = numbers.long(at + 4) as usize;
        let (size, count) = match numbers.short(at + 2) {
            1 => (1, count),
            3 => (2, count),
            4 => (4, count),
            5 => (4, count.checked_mul(2)?),
            _ => return None,
        };
        let total = count.checked_mul(size)?;
        let start = if total <= 4 {
            at + 8
        } else {
            numbers.long(at + 8) as usize
        };
        if count == 0 || start.checked_add(total)? > numbers.data.len() {
            return None;
        }
        let value = |index| match size {
            1 => u32::from(numbers.data[start + index]),
            2 => numbers.short(start + 2 * index).into(),
            _ => numbers.long(start + 4 * index),
        };
        Some((0..count).map(value).collect())
    }

    fn one(&self, name: u16) -> Option<u32> {
        self.get(name).map(|values| values[0])
    }
}

/// Unpacks what is repeated, and adds it until there are `most` bytes.
fn pack_bits(mut data: &[u8], output: &mut Vec<u8>, most: usize) {
    while let (true, Some((&code, rest))) = (output.len() < most, data.split_first()) {
        let found = match code {
            0..128 => usize::from(code) + 1,
            128 => 0,
            _ => 1,
        };
        let Some((bytes, rest)) = rest.split_at_checked(found) else {
            return;
        };
        match code {
            0..=128 => output.extend(bytes),
            _ => output.resize(output.len() + 257 - usize::from(code), bytes[0]),
        }
        data = rest;
    }
}

/// Unpacks codes that stand for bytes that came before, and adds them until there are `most`.
fn lzw(data: &[u8], output: &mut Vec<u8>, most: usize) {
    const CLEAR: usize = 256;
    const END: usize = 257;
    // Where the bytes of each code from 258 on are in the output, and how many there are.
    let mut known: Vec<(usize, usize)> = Vec::with_capacity(4096);
    let mut last: Option<(usize, usize)> = None;
    let (mut buffer, mut count, mut bits) = (0u32, 0, 9);
    for &byte in data {
        buffer = buffer << 8 | u32::from(byte);
        count += 8;
        if count < bits {
            continue;
        }
        count -= bits;
        let code = (buffer >> count) as usize & ((1 << bits) - 1);
        let start = output.len();
        match code {
            CLEAR => {
                known.clear();
                last = None;
                bits = 9;
                continue;
            }
            END => return,
            0..CLEAR => output.push(code as u8),
            _ => {
                // The code can be the one that this makes known.
                let (at, size) = match (known.get(code - 258), last) {
                    (Some(&found), _) => found,
                    (None, Some((at, size))) if code - 258 == known.len() => (at, size + 1),
                    _ => return,
                };
                match at + size <= start {
                    true => output.extend_from_within(at..at + size),
                    false => (at..at + size).for_each(|at| output.push(output[at])),
                }
            }
        }
        if let Some((at, size)) = last
            && known.len() < 4096 - 258
        {
            known.push((at, size + 1));
        }
        last = Some((start, output.len() - start));
        // The size changes one code earlier than it has to.
        bits = match known.len() + 258 {
            0..511 => 9,
            511..1023 => 10,
            1023..2047 => 11,
            _ => 12,
        };
        if output.len() >= most {
            return;
        }
    }
}

/// Undoes that each sample is stored as the difference from the one on its left.
fn add_left(data: &mut [u8], row_size: usize, distance: usize, store: Store) {
    for row in data.chunks_exact_mut(row_size) {
        match store {
            Store::Words { is_big, .. } => {
                for at in (distance..row.len() - 1).step_by(2) {
                    let pairs = [at, at - distance].map(|at| [row[at], row[at + 1]]);
                    let sum = match is_big {
                        true => {
                            let [value, left] = pairs.map(u16::from_be_bytes);
                            value.wrapping_add(left).to_be_bytes()
                        }
                        false => {
                            let [value, left] = pairs.map(u16::from_le_bytes);
                            value.wrapping_add(left).to_le_bytes()
                        }
                    };
                    row[at..at + 2].copy_from_slice(&sum);
                }
            }
            Store::Packed(_) => {
                for at in distance..row.len() {
                    row[at] = row[at].wrapping_add(row[at - distance]);
                }
            }
        }
    }
}

/// Turns cyan, magenta, yellow and black into red, green and blue. Anything after these stays.
fn mix(data: &[u8], channels: usize) -> Vec<u8> {
    let mut output = Vec::with_capacity(data.len());
    for pixel in data.chunks_exact(channels) {
        let black = u32::from(255 - pixel[3]);
        output.extend(pixel[..3].iter().map(|&ink| {
            let light = u32::from(255 - ink) * black;
            ((light * 257) >> 16) as u8
        }));
        output.extend(&pixel[4..]);
    }
    output
}

fn yuv(
    data: &[u8],
    (width, height): (usize, usize),
    (across, down): (usize, usize),
) -> Result<Picture<u8>> {
    let chroma = match (across.is_power_of_two(), down.is_power_of_two()) {
        (true, true) => ChromaFormat::from_shifts(across.ilog2() as usize, down.ilog2() as usize),
        _ => None,
    };
    let chroma = chroma.ok_or(Error::Unsupported("this size of Cb and Cr"))?;
    let mut picture = Picture::tight(width, height, chroma, 3, 0)?;
    let columns = width.div_ceil(across);
    let size = across * down + 2;
    for (y, row) in data.chunks_exact(columns * size).enumerate() {
        for (x, block) in row.chunks_exact(size).enumerate() {
            let (luma, chroma) = block.split_at(across * down);
            for (line, samples) in luma.chunks_exact(across).enumerate() {
                let line = y * down + line;
                if line < height {
                    let at = line * width + x * across;
                    let count = across.min(width - x * across);
                    picture.planes[0].samples[at..at + count].copy_from_slice(&samples[..count]);
                }
            }
            for (plane, &sample) in picture.planes[1..].iter_mut().zip(chroma) {
                plane.samples[y * columns + x] = sample;
            }
        }
    }
    Ok(picture)
}

fn read_palette(values: &[u32]) -> Box<Palette> {
    let mut palette = Box::new([[0, 0, 0, 255]; 256]);
    let count = values.len() / 3;
    for (index, color) in palette.iter_mut().enumerate().take(count) {
        for channel in 0..3 {
            color[channel] = (values[channel * count + index] >> 8) as u8;
        }
    }
    palette
}

pub(super) fn read(data: &[u8]) -> Result<Image<'_>> {
    let is_big = match data.first_chunk() {
        Some(b"II\x2a\0") => false,
        Some(b"MM\0\x2a") => true,
        _ => return Err(Error::Invalid("the start of the image")),
    };
    let numbers = Numbers { data, is_big };
    let start = numbers.long(4) as usize;
    let count = numbers.short(start).into();
    if data.len() < start.saturating_add(2 + 12 * count) {
        return Err(Error::UnexpectedEnd);
    }
    let facts = Facts {
        numbers,
        start: start + 2,
        count,
    };
    let side = |name| facts.one(name).ok_or(Error::Missing("the size"));
    let size @ (width, height) = (side(256)? as usize, side(257)? as usize);
    check_size(width, height)?;
    let depths = facts.get(258).unwrap_or(vec![1]);
    let channels = facts.one(277).unwrap_or(depths.len() as u32) as usize;
    let depth = depths[0];
    if depths.iter().any(|&other| other != depth) || !matches!(depth, 1..=16) {
        return Err(Error::Unsupported("this number of bits per sample"));
    }
    if !matches!(facts.one(339), None | Some(1 | 4)) {
        return Err(Error::Unsupported("signed or floating point samples"));
    }
    let meaning = match facts.one(262) {
        Some(meaning) => meaning,
        None if channels > 2 => 2,
        None => 1,
    };
    let fits = match meaning {
        0 | 1 => matches!(channels, 1 | 2),
        2 => matches!(channels, 3 | 4),
        3 => channels == 1 && depth <= 8,
        5 => matches!(channels, 4 | 5) && depth == 8,
        6 => channels == 3 && depth == 8,
        _ => false,
    };
    if !fits {
        return Err(Error::Unsupported("this kind of TIFF image"));
    }
    if facts.one(322).is_some() {
        return Err(Error::Unsupported("TIFF with tiles"));
    }
    let offsets = facts.get(273).ok_or(Error::Missing("the strips"))?;
    let sizes = facts.get(279);
    let is_planar = facts.one(284) == Some(2) && channels > 1;
    if is_planar && (!depth.is_multiple_of(8) || meaning == 6) {
        return Err(Error::Unsupported("this layout of planes"));
    }
    let (across, down) = match facts.get(530).as_deref() {
        _ if meaning != 6 => (1, 1),
        Some(&[across @ 1..=4, down @ 1..=4]) => (across as usize, down as usize),
        // This is the usual one.
        None => (2, 2),
        _ => return Err(Error::Unsupported("this size of Cb and Cr")),
    };
    let per_row = if is_planar { 1 } else { channels };
    let row_size = match meaning {
        6 => width.div_ceil(across) * (across * down + 2),
        _ => (width * per_row * depth as usize).div_ceil(8),
    };
    let per_strip = facts.one(278).map_or(height, |rows| rows as usize);
    let per_strip = per_strip.clamp(1, height).next_multiple_of(down);
    let strips = height.div_ceil(per_strip);
    let planes = if is_planar { channels } else { 1 };
    let compression = facts.one(259).unwrap_or(1);
    let is_reversed = facts.one(266) == Some(2);
    let plane_size = row_size * height.div_ceil(down);
    let mut output = Vec::new();
    let mut found = 0;
    for (index, &offset) in offsets.iter().enumerate().take(strips * planes) {
        let strip = index % strips;
        let plane = index / strips * plane_size;
        let first = plane + strip * per_strip / down * row_size;
        let end = (first + per_strip / down * row_size).min(plane + plane_size);
        // A strip before this one can have less than it should.
        output.resize(first, 0);
        let rest = data.get(offset as usize..).unwrap_or_default();
        let given = match &sizes {
            Some(sizes) => sizes.get(index).map_or(0, |&size| size as usize),
            None => rest.len(),
        };
        let mut strip = &rest[..given.min(rest.len())];
        let reversed: Vec<u8>;
        if is_reversed {
            reversed = strip.iter().map(|byte| byte.reverse_bits()).collect();
            strip = &reversed;
        }
        match compression {
            1 => output.extend(&strip[..strip.len().min(end - first)]),
            5 if matches!(strip, [0, second, ..] if second & 1 == 1) => {
                return Err(Error::Unsupported("LZW codes of the old kind"));
            }
            5 => lzw(strip, &mut output, end),
            8 | 32946 => {
                let mut bytes = Vec::new();
                let _ = inflate::skip_header(strip)
                    .and_then(|strip| inflate::unpack(strip, &mut bytes, end - first));
                output.extend(bytes);
            }
            32773 => pack_bits(strip, &mut output, end),
            _ => return Err(Error::Unsupported("this compression of TIFF")),
        }
        output.truncate(end);
        found += output.len() - first;
    }
    check_found(found, plane_size * planes)?;
    let is_damaged = found < plane_size * planes;
    output.resize(plane_size * planes, 0);
    let store = match depth {
        16 => Store::Words { is_big, depth: 16 },
        _ => Store::Packed(depth as u8),
    };
    match facts.one(317) {
        None | Some(1) => {}
        Some(2) if depth.is_multiple_of(8) && meaning != 6 => {
            let distance = per_row * depth as usize / 8;
            add_left(&mut output, row_size, distance, store);
        }
        _ => return Err(Error::Unsupported("this prediction of TIFF")),
    }
    let mut stride = row_size;
    if is_planar {
        stride = row_size * planes;
        let bytes = depth as usize / 8;
        let mut together = vec![0; output.len()];
        for (plane, samples) in output.chunks_exact(plane_size).enumerate() {
            let places = together.chunks_exact_mut(bytes).skip(plane).step_by(planes);
            let samples = samples.chunks_exact(bytes);
            places
                .zip(samples)
                .for_each(|(place, sample)| place.copy_from_slice(sample));
        }
        output = together;
    }
    let mut image = match meaning {
        6 => {
            let rows = Rows::new((&[]).into(), 0, store, 1);
            let mut image = Image::new(size, rows);
            image.contents = Contents::Yuv(yuv(&output, size, (across, down))?);
            image.color.full_range = None;
            image
        }
        5 => {
            let output = mix(&output, channels);
            let channels = channels - 1;
            Image::new(
                size,
                Rows::new(output.into(), width * channels, store, channels),
            )
        }
        _ => {
            let mut rows = Rows::new(output.into(), stride, store, channels);
            rows.is_inverted = meaning == 0;
            if meaning == 3 {
                let colors = facts.get(320).ok_or(Error::Missing("the palette"))?;
                rows.palette = Some(read_palette(&colors));
            }
            Image::new(size, rows)
        }
    };
    if let (Some(&[a, b]), Some(&[c, d])) = (facts.get(282).as_deref(), facts.get(283).as_deref())
        && let (Some(x), Some(y)) = (c.checked_mul(b), a.checked_mul(d))
        && x > 0
        && y > 0
    {
        // These tell how many pixels there are in an inch.
        image.pixel_aspect = Some(reduce(x, y));
    }
    image.is_damaged = is_damaged;
    Ok(image)
}
