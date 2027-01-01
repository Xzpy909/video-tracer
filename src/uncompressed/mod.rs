//! Samples without any compression. There are very many ways to put them one after another.

mod layout;
#[cfg(test)]
mod random;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::old::{Palette, macintosh_palette, read_palette};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, Sample, check_size};
use layout::{CINE_WAVE, Groups, Kind, Layout, Rows, Values};

type Size = (usize, usize);

/// Where each row starts, and the same for the rows that tell how opaque the picture is. Without
/// the first ones, the values of a row come right after those of the last one.
type Starts = (Option<Vec<usize>>, Option<Vec<usize>>);

/// Whether this is the name of a layout.
pub(crate) fn is_name(fourcc: [u8; 4]) -> bool {
    matches!(&fourcc, b"M101" | b"M102") || layout::find(fourcc, 24, &[]).is_some()
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<Size>,
    /// Without one, video is like the bitmaps of Windows.
    fourcc: [u8; 4],
    bits: u16,
    config: Vec<u8>,
    variant: Variant,
}

/// Formats that do not have a name for each layout in the container.
#[derive(Default, PartialEq, Eq)]
enum Variant {
    #[default]
    Named,
    CineWave,
    /// Packets have a header with the name.
    Dnx,
}

impl Decoder {
    pub fn cine_wave() -> Decoder {
        Decoder {
            variant: Variant::CineWave,
            ..Decoder::default()
        }
    }

    pub fn dnx() -> Decoder {
        Decoder {
            variant: Variant::Dnx,
            ..Decoder::default()
        }
    }

    /// Whether the configuration is for Avid 1:1. Its name can also stand for Motion JPEG.
    pub fn is_avid(&self) -> bool {
        matches!(&self.fourcc, b"AVRn" | b"AVRN") && self.config.get(28..31) == Some(b"1:1")
    }

    /// The layout, and the samples without a header.
    fn layout<'a>(&self, data: &'a [u8]) -> Result<(Layout, &'a [u8])> {
        let (layout, data) = match self.variant {
            Variant::Named => (layout::find(self.fourcc, self.bits, &self.config), data),
            Variant::CineWave => (Some(CINE_WAVE), data),
            Variant::Dnx => {
                let (name, data) = dnx_contents(data)?;
                (layout::find_dnx(name), data)
            }
        };
        let layout = layout.ok_or(Error::Unsupported("this layout of samples"))?;
        Ok((layout, data))
    }

    fn starts(&self, data: &[u8], rows: Rows, row_size: usize, size: Size) -> Result<Starts> {
        let (width, height) = size;
        let every = |first: usize, stride: usize| (0..height).map(move |y| first + y * stride);
        let starts = match rows {
            Rows::Tight => every(0, row_size).collect(),
            Rows::Aligned => every(0, aligned(data.len(), row_size, height)).collect(),
            Rows::Multiple(count) => every(0, row_size.next_multiple_of(count)).collect(),
            Rows::AtEnd => {
                let first = data.len().checked_sub(row_size * height);
                every(first.ok_or(Error::UnexpectedEnd)?, row_size).collect()
            }
            Rows::V210 => {
                let strides = [48, 24, 12, 6].map(|count| width.next_multiple_of(count) * 8 / 3);
                let stride = match strides[1..].iter().find(|&s| data.len() == s * height) {
                    Some(&stride) if data.len() < strides[0] * height => stride,
                    _ => strides[0],
                };
                let needed = (width * height).next_multiple_of(6) * 8 / 3;
                let has_no_gaps = &self.fourcc == b"bxy2" && width.is_multiple_of(2);
                if data.len() < stride * height && has_no_gaps && data.len() >= needed {
                    return Ok((None, None));
                }
                let has_header = &self.fourcc == b"C210"
                    && data.starts_with(b"INFO")
                    && data.len() >= 64 + stride * height;
                every(64 * usize::from(has_header), stride).collect()
            }
            Rows::Zero12v => every(0, self.zero12v_stride(data, size)).collect(),
            Rows::AvidOneToOne => self.avid_starts(data, row_size, height)?,
            Rows::Meridien => return self.meridien_starts(data, size),
            Rows::Forward => forward_starts(data, row_size, height)?,
            Rows::Matrox => {
                let stride = self.config.get(20..24).ok_or(Error::UnexpectedEnd)?;
                let stride = stride.iter().rev().fold(0, |n, &b| n << 8 | usize::from(b));
                if stride < row_size || stride > data.len() {
                    return Err(Error::Invalid("the size of a row"));
                }
                match self.matrox_fields() {
                    None => every(0, stride).collect(),
                    Some(order) => {
                        let first = usize::from(order == FieldOrder::BottomFirst);
                        let row = |y: usize| match y % 2 == first {
                            true => y / 2,
                            false => y / 2 + height / 2,
                        };
                        (0..height).map(|y| row(y) * stride).collect()
                    }
                }
            }
        };
        Ok((Some(starts), None))
    }

    fn zero12v_stride(&self, data: &[u8], (width, height): Size) -> usize {
        let has_whole_rows = data.len().is_multiple_of(height);
        let given = data.len() / height;
        match &self.fourcc == b"012v" && has_whole_rows && given * 3 >= width * 8 {
            true => given,
            false => width * 8 / 3,
        }
    }

    fn matrox_fields(&self) -> Option<FieldOrder> {
        match self.config.get(12)? & 3 {
            3 => None,
            1 => Some(FieldOrder::TopFirst),
            _ => Some(FieldOrder::BottomFirst),
        }
    }

    fn avid_starts(&self, data: &[u8], row_size: usize, height: usize) -> Result<Vec<usize>> {
        let all_rows = data.len() / row_size;
        let hidden = all_rows.checked_sub(height).ok_or(Error::UnexpectedEnd)?;
        // Resolutions have a name, such as `1:1(`.
        let at = self.config.get(4).map_or(0, |&at| usize::from(at) + 4);
        let has_fields = self.config.get(at..at + 4) == Some(b"1:1(");
        let order = self.config.get(at + 24);
        let (true, Some(&order)) = (has_fields, order) else {
            return Ok((hidden..all_rows).map(|y| y * row_size).collect());
        };
        // The first field that is stored can be the lower one.
        let first = usize::from(order == 1);
        let row = |y: usize| {
            let second = row_size / 2 * all_rows + 4;
            let start = row_size / 2 * hidden + y / 2 * row_size;
            start + if y % 2 == first { 0 } else { second }
        };
        Ok((0..height).map(row).collect())
    }

    fn meridien_starts(&self, data: &[u8], (width, height): Size) -> Result<Starts> {
        let mut has_fields = true;
        let mut atoms = &self.config[..];
        while atoms.len() >= 24 {
            if atoms[4..].starts_with(b"APRGAPRG0001") {
                has_fields = atoms[19] != 1;
                break;
            }
            let size = atoms[..4].iter().fold(0, |n, &b| n << 8 | usize::from(b));
            if size == 0 {
                break;
            }
            atoms = atoms.get(size..).unwrap_or_default();
        }
        let hidden = if height == 486 { 10 } else { 16 };
        let row_size = 2 * width;
        let gap = 4 * usize::from(has_fields);
        let size = row_size * (height + hidden) + gap;
        let starts = |first: usize| {
            let row = |y: usize| {
                if !has_fields {
                    return first + (hidden + y) * row_size;
                }
                // American television has the lower field first.
                let field = if height == 486 { 1 - y % 2 } else { y % 2 };
                let field_size = row_size * (hidden / 2 + height / 2) + gap;
                first + field * field_size + (hidden / 2 + y / 2) * row_size
            };
            (0..height).map(row).collect::<Vec<_>>()
        };
        let has_alpha = self.bits == 32 && data.len() >= 2 * size + 4;
        Ok((Some(starts(0)), has_alpha.then(|| starts(size + 4))))
    }

    /// Reads rows that are given by where they start.
    fn groups<S: Value>(
        &self,
        data: &[u8],
        (groups, rows): (Groups, Rows),
        layout: &Layout,
        (width, height): Size,
    ) -> Result<Picture<S>> {
        let values = layout.values;
        let count = width.div_ceil(groups.pixels()) * groups.size;
        let row_size = values.bytes(count);
        let has_no_gaps = match rows {
            Rows::Tight => match values {
                Values::TensWithoutGaps => true,
                Values::Tens { .. } => groups.chroma == ChromaFormat::Yuv422,
                _ => false,
            },
            _ => false,
        };
        let (starts, alpha) = match has_no_gaps {
            true => (None, None),
            false => self.starts(data, rows, row_size, (width, height))?,
        };
        let planes = groups.places.len() + usize::from(alpha.is_some());
        let size = if rows == Rows::Zero12v {
            // The last values may be missing.
            row_size.min(self.zero12v_stride(data, (width, height)))
        } else {
            row_size
        };
        let in_row = |start: usize| data.get(start..start + size).ok_or(Error::UnexpectedEnd);
        // This also makes sure that there is enough for a large picture.
        match &starts {
            Some(starts) => starts
                .iter()
                .try_for_each(|&start| in_row(start).map(|_| ()))?,
            None if data.len() < values.bytes(count * height) => return Err(Error::UnexpectedEnd),
            None => {}
        }
        let mut picture = Picture::tight(width, height, groups.chroma, planes, S::from_word(0))?;
        let mut room = Vec::new();
        if starts.is_none() {
            S::read(data, values, count * height, &mut room);
        }
        for y in 0..height {
            let row = match &starts {
                Some(starts) => {
                    room.clear();
                    S::read(in_row(starts[y])?, values, count, &mut room);
                    &room[..]
                }
                None => &room[y * count..][..count],
            };
            let y = if layout.is_upside_down {
                height - 1 - y
            } else {
                y
            };
            for (plane, places) in picture.planes.iter_mut().zip(groups.places) {
                take(row, groups.size, places, plane_row(plane, y));
            }
            if let (Some(alpha), Some(plane)) = (&alpha, picture.planes.get_mut(3)) {
                // This is like luma of another picture, and 0 stands for opaque.
                let row = plane_row(plane, y);
                room.clear();
                S::read(in_row(alpha[y])?, values, count, &mut room);
                take(&room, groups.size, groups.places[0], row);
                row.iter_mut()
                    .for_each(|sample| *sample = S::from_word(255 - sample.to_word()));
            }
        }
        Ok(picture)
    }

    fn picture<S: Value>(
        &self,
        data: &[u8],
        layout: &Layout,
        size @ (width, height): Size,
    ) -> Result<Picture<S>> {
        let zero = S::from_word(0);
        let mut picture = match layout.kind {
            Kind::Groups(groups, rows) => {
                self.groups(data, (groups, rows), layout, (width, height))?
            }
            Kind::Planes {
                chroma,
                count,
                cr_first,
            } => {
                let sizes = (0..count).map(|plane| {
                    let (x, y) = chroma.shifts(plane);
                    width.div_ceil(1 << x) * height.div_ceil(1 << y)
                });
                let sizes: Vec<usize> = sizes.collect();
                if data.len() < layout.values.bytes(sizes.iter().sum()) {
                    return Err(Error::UnexpectedEnd);
                }
                let mut picture = Picture::tight(width, height, chroma, count, zero)?;
                // Some encoders have room for a whole number of blocks after odd sizes.
                let even = (width + 1) * (height + 1);
                let has_room = chroma == ChromaFormat::Yuv420
                    && layout.values == Values::Bytes
                    && data.len() == even * 3 / 2;
                let mut start = 0;
                for (plane, size) in sizes.iter().enumerate() {
                    let at = match (has_room, plane) {
                        (true, 1) => even,
                        (true, 2) => even / 4 * 5,
                        _ => start,
                    };
                    let index = match plane {
                        1 | 2 if cr_first => 3 - plane,
                        _ => plane,
                    };
                    let samples = &mut picture.planes[index].samples;
                    samples.clear();
                    let data = data.get(at..).ok_or(Error::UnexpectedEnd)?;
                    S::read(data, layout.values, *size, samples);
                    start += layout.values.bytes(*size);
                }
                picture
            }
            Kind::TwoPlanes {
                chroma,
                cr_first,
                can_align,
            } => {
                let (x, y) = chroma.shifts(1);
                let rows = height.div_ceil(1 << y);
                let pairs = 2 * width.div_ceil(1 << x);
                let mut strides = [width, pairs].map(|count| layout.values.bytes(count));
                let wide = strides.map(|size| size.next_multiple_of(4));
                if can_align && wide[0] * height + wide[1] * rows <= data.len() {
                    strides = wide;
                }
                let (luma, chroma_data) = data
                    .split_at_checked(strides[0] * height)
                    .ok_or(Error::UnexpectedEnd)?;
                if chroma_data.len() < strides[1] * rows {
                    return Err(Error::UnexpectedEnd);
                }
                let mut picture = Picture::tight(width, height, chroma, 3, zero)?;
                let mut room = Vec::new();
                for (y, data) in luma.chunks_exact(strides[0]).enumerate() {
                    room.clear();
                    S::read(data, layout.values, width, &mut room);
                    plane_row(&mut picture.planes[0], y).copy_from_slice(&room);
                }
                let rows = chroma_data.chunks_exact(strides[1]).take(rows);
                for (y, data) in rows.enumerate() {
                    room.clear();
                    S::read(data, layout.values, pairs, &mut room);
                    for (place, plane) in picture.planes[1..].iter_mut().enumerate() {
                        let place = place ^ usize::from(cr_first);
                        take(&room, 2, &[place], plane_row(plane, y));
                    }
                }
                picture
            }
            Kind::Numbers(bits) => self.colors(data, bits, layout.is_upside_down, size)?,
            Kind::PairsOfRows => {
                let count = width.div_ceil(2) * 6;
                if data.len() < count * height.div_ceil(2) {
                    return Err(Error::UnexpectedEnd);
                }
                let mut picture = Picture::tight(width, height, ChromaFormat::Yuv420, 3, zero)?;
                let mut room = Vec::new();
                for (y, data) in data
                    .chunks_exact(count)
                    .take(height.div_ceil(2))
                    .enumerate()
                {
                    room.clear();
                    S::read(data, layout.values, count, &mut room);
                    take(&room, 6, &[0], plane_row(&mut picture.planes[1], y));
                    take(&room, 6, &[1], plane_row(&mut picture.planes[2], y));
                    take(&room, 6, &[2, 3], plane_row(&mut picture.planes[0], 2 * y));
                    if 2 * y + 1 < height {
                        take(
                            &room,
                            6,
                            &[4, 5],
                            plane_row(&mut picture.planes[0], 2 * y + 1),
                        );
                    }
                }
                picture
            }
        };
        if layout.is_signed {
            for plane in &mut picture.planes[1..3] {
                let samples = plane.samples.iter_mut();
                samples.for_each(|sample| *sample = S::from_word(sample.to_word() ^ 0x80));
            }
        }
        Ok(picture)
    }

    /// Takes colors from the palette.
    fn colors<S: Value>(
        &self,
        data: &[u8],
        bits: u16,
        is_upside_down: bool,
        (width, height): Size,
    ) -> Result<Picture<S>> {
        // QuickTime adds 32 for shades of gray.
        let (bits, is_gray) = match bits {
            33.. => (bits - 32, true),
            _ => (bits, false),
        };
        let row_size = (width * usize::from(bits)).div_ceil(8);
        let has_palette = self.fourcc.starts_with(b"PAL");
        let stride = match has_palette {
            true => row_size,
            false => data.len() / height,
        };
        if stride < row_size || data.len() < stride * height {
            return Err(Error::UnexpectedEnd);
        }
        let own = match has_palette {
            true => read_palette(&data[stride * height..]),
            false => None,
        };
        let palette: Box<Palette> = match own.or_else(|| read_palette(&self.config)) {
            Some(palette) => palette,
            None if bits > 1 && &self.fourcc != b"raw " => {
                return Err(Error::Missing("the palette"));
            }
            None => Box::new(macintosh_palette(bits, is_gray)),
        };
        let zero = S::from_word(0);
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, zero)?;
        let per_byte = usize::from(8 / bits);
        for (y, row) in data.chunks_exact(stride).take(height).enumerate() {
            let y = if is_upside_down { height - 1 - y } else { y };
            for (plane, color) in picture.planes.iter_mut().zip([1, 2, 0]) {
                let samples = plane_row(plane, y).chunks_mut(per_byte);
                for (samples, &byte) in samples.zip(row) {
                    let mut rest = u16::from(byte);
                    for sample in samples {
                        rest <<= bits;
                        let number = usize::from(rest >> 8);
                        *sample = S::from_word(palette[number][color].into());
                        rest &= 0xff;
                    }
                }
            }
        }
        Ok(picture)
    }
}

/// The size of a row with a multiple of four bytes, if there is enough for that.
fn aligned(size: usize, row_size: usize, height: usize) -> usize {
    let wide = row_size.next_multiple_of(4);
    if wide * height <= size {
        wide
    } else {
        row_size
    }
}

/// Finds the name of the layout and the samples in a packet of DNxUncompressed. It is a box with
/// others in it, which have their size and their name first.
fn dnx_contents(data: &[u8]) -> Result<([u8; 4], &[u8])> {
    fn next<'a>(data: &mut &'a [u8]) -> Result<([u8; 4], &'a [u8])> {
        let (&size, _) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let size = u32::from_le_bytes(size) as usize;
        let (found, rest) = data.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        *data = rest;
        let (&[_, _, _, _, a, b, c, d], contents) = found
            .split_first_chunk()
            .ok_or(Error::Invalid("the size of a box"))?;
        Ok(([a, b, c, d], contents))
    }
    let (name, mut boxes) = next(&mut &*data)?;
    if &name != b"pack" {
        return Err(Error::Invalid("the start of a packet"));
    }
    let mut layout = None;
    loop {
        let (name, contents) = next(&mut boxes)?;
        match &name {
            // Two numbers come before the name, and a byte after it.
            b"sinf" => {
                layout = contents
                    .get(8..)
                    .and_then(|rest| rest.first_chunk().copied())
            }
            b"sdat" => {
                let layout = layout.ok_or(Error::Missing("the name of the layout"))?;
                return Ok((layout, contents));
            }
            _ => {}
        }
    }
}

fn forward_starts(data: &[u8], row_size: usize, height: usize) -> Result<Vec<usize>> {
    if !data.starts_with(b"FRW1") {
        return Err(Error::Invalid("the start of a packet"));
    }
    let mut at = 4;
    let mut fields = [0; 2];
    for (field, rows) in fields.iter_mut().zip([height.div_ceil(2), height / 2]) {
        let size = data.get(at + 4..at + 8).ok_or(Error::UnexpectedEnd)?;
        let size = size.iter().rev().fold(0, |n, &b| n << 8 | usize::from(b));
        if size < rows * row_size {
            return Err(Error::Invalid("the size of a field"));
        }
        *field = at + 8;
        at += 8 + size;
        if at > data.len() {
            return Err(Error::UnexpectedEnd);
        }
    }
    let row = |y: usize| fields[y % 2] + y / 2 * row_size;
    Ok((0..height).map(row).collect())
}

fn plane_row<S>(plane: &mut Plane<S>, y: usize) -> &mut [S] {
    &mut plane.samples[y * plane.width..][..plane.width]
}

/// Takes the values of a plane out of groups.
fn take<S: Copy>(row: &[S], size: usize, places: &[usize], samples: &mut [S]) {
    /// The same for a size that the compiler knows.
    fn known<S: Copy, const N: usize>(row: &[S], place: usize, step: usize, samples: &mut [S]) {
        let groups = row.as_chunks::<N>().0;
        match step {
            1 => {
                (samples.iter_mut().zip(groups)).for_each(|(sample, group)| *sample = group[place])
            }
            _ => (samples.iter_mut().step_by(step).zip(groups))
                .for_each(|(sample, group)| *sample = group[place]),
        }
    }
    for (first, &place) in places.iter().enumerate() {
        let samples = samples.get_mut(first..).unwrap_or_default();
        let step = places.len();
        match size {
            1 => known::<S, 1>(row, place, step, samples),
            2 => known::<S, 2>(row, place, step, samples),
            3 => known::<S, 3>(row, place, step, samples),
            4 => known::<S, 4>(row, place, step, samples),
            6 => known::<S, 6>(row, place, step, samples),
            _ => (samples.iter_mut().step_by(step).zip(row.chunks_exact(size)))
                .for_each(|(sample, group)| *sample = group[place]),
        }
    }
}

/// Spreads a few bits over a byte.
fn widen(value: u32, bits: u32) -> u8 {
    match bits {
        0 => 0,
        8.. => (value >> (bits - 8)) as u8,
        _ => {
            let value = value << (8 - bits);
            let filled = value | value >> bits;
            let filled = filled | filled >> (2 * bits);
            (filled | filled >> (4 * bits)) as u8
        }
    }
}

/// Samples of pictures, and how to get them from a packet.
trait Value: Sample {
    /// Adds this many values. The data has at least as many, except for `012v`.
    fn read(data: &[u8], values: Values, count: usize, out: &mut Vec<Self>);
}

impl Value for u8 {
    fn read(data: &[u8], values: Values, count: usize, out: &mut Vec<u8>) {
        let Values::Masks {
            is_big,
            bytes,
            masks,
        } = values
        else {
            out.extend(&data[..count]);
            return;
        };
        let fields = masks.map(|mask| (mask, mask.trailing_zeros() & 31, mask.count_ones()));
        let small = fields.iter().all(|field| field.2 <= 6);
        let tables = fields.map(|(_, _, bits)| {
            let width = if small { bits } else { 0 };
            std::array::from_fn::<u8, 64, _>(|value| {
                widen(value as u32 & ((1 << width) - 1), width)
            })
        });
        for pixel in data.chunks_exact(bytes).take(count / 3) {
            let pixel = match (pixel, is_big) {
                (&[a, b], false) => u16::from_le_bytes([a, b]).into(),
                (&[a, b], true) => u16::from_be_bytes([a, b]).into(),
                (&[a, b, c, d], _) => u32::from_le_bytes([a, b, c, d]),
                _ => u32::from(pixel[0]),
            };
            out.extend([0, 1, 2].map(|index| {
                let (mask, shift, bits) = fields[index];
                let value = (pixel & mask) >> shift;
                match small {
                    true => tables[index][value as usize & 63],
                    false => widen(value, bits),
                }
            }));
        }
    }
}

impl Value for u16 {
    fn read(data: &[u8], values: Values, count: usize, out: &mut Vec<u16>) {
        let end = out.len() + count;
        match values {
            Values::Words { is_big, drop, bits } => {
                let mask = u16::MAX >> (16 - bits);
                let pairs = data.as_chunks().0.iter().take(count);
                out.extend(pairs.map(|&pair| {
                    let word = match is_big {
                        true => u16::from_be_bytes(pair),
                        false => u16::from_le_bytes(pair),
                    };
                    word >> drop & mask
                }));
            }
            Values::Tens {
                is_big,
                from_top,
                skip,
            } => {
                let words = data.as_chunks().0.iter().take(count.div_ceil(3));
                out.extend(words.flat_map(|&word| {
                    let word = match is_big {
                        true => u32::from_be_bytes(word),
                        false => u32::from_le_bytes(word),
                    };
                    let shifts = match from_top {
                        true => [22, 12, 2].map(|shift| shift - skip),
                        false => [0, 10, 20].map(|shift| shift + skip),
                    };
                    shifts.map(|shift| (word >> shift & 0x3ff) as u16)
                }));
                // Nothing is known about the rest, and this is the middle.
                out.resize(end, 0x200);
            }
            Values::HighAndLow => {
                for block in data.as_chunks::<40>().0 {
                    let (high, low) = block.split_at(32);
                    let values = high.iter().enumerate().map(|(at, &high)| {
                        u16::from(high) << 2 | u16::from(low[at / 4] >> (2 * (at % 4)) & 3)
                    });
                    out.extend(values);
                }
                out.truncate(end);
            }
            Values::HighRow(bits) => {
                let bits = u32::from(bits) - 8;
                let (high, low) = data.split_at(count);
                let per_byte = 8 / bits as usize;
                out.extend(high.iter().enumerate().map(|(at, &high)| {
                    let low = low[at / per_byte] >> (bits as usize * (at % per_byte));
                    u16::from(high) << bits | u16::from(low) & ((1 << bits) - 1)
                }));
            }
            Values::TensWithoutGaps => {
                for at in 0..count {
                    let pair = [10 * at / 8, 10 * at / 8 + 1].map(|at| data[at]);
                    let shift = 6 - 10 * at % 8;
                    out.push(u16::from_be_bytes(pair) >> shift & 0x3ff);
                }
            }
            Values::Bytes | Values::Masks { .. } => unreachable!("these have 8 bits"),
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.fourcc = fourcc;
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = bits;
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.config = config.to_vec();
        if let (true, Some(&[a, b, c, d])) = (self.variant == Variant::CineWave, config.get(36..40))
        {
            // The header of the format knows better than the container.
            let size = [[c, d], [a, b]].map(|bytes| usize::from(u16::from_be_bytes(bytes)));
            self.size = Some(size.into());
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let (layout, data) = self.layout(data)?;
        let depth = layout.values.bits();
        let samples = match depth {
            8 => Samples::Bytes(Arc::new(self.picture(data, &layout, size)?)),
            _ => Samples::Words(Arc::new(self.picture(data, &layout, size)?)),
        };
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.bit_depth = depth;
        info.is_key = true;
        if matches!(layout.kind, Kind::Groups(_, Rows::Matrox)) {
            info.interlaced = self.matrox_fields();
        }
        let matrix = match (layout.is_rgb, layout.is_hd) {
            (true, _) => 0,
            (_, true) => 1,
            _ => 2,
        };
        info.color = Color {
            matrix,
            full_range: layout.is_full_range.then_some(true),
            ..Color::default()
        };
        let mut frame = Frame { samples, info };
        if matches!(frame.plane_count(), 2 | 4) {
            frame.info.alpha_depth = depth;
        }
        output.show(frame);
        Ok(())
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use crate::random::raw;
    use crate::{Codec, Decoder};

    fn packet(name: &[u8; 4], samples: &[u8]) -> Vec<u8> {
        let chunk = |name: &[u8; 4], contents: &[u8]| {
            let size = (contents.len() as u32 + 8).to_le_bytes();
            [&size, &name[..], contents].concat()
        };
        let facts = [&[0, 2, 0, 0, 0, 1, 0, 0], &name[..], &[0]].concat();
        let boxes = [chunk(b"sinf", &facts), chunk(b"sdat", samples)];
        chunk(b"pack", &boxes.concat())
    }

    /// FFmpeg cannot decode these.
    #[test]
    fn dnx_uncompressed() {
        let decode = |packet: &[u8]| {
            let mut decoder = Decoder::new(Codec::DnxUncompressed);
            decoder.set_size(2, 1);
            decoder.decode(packet, None)?;
            let frame = decoder.next_frame().unwrap();
            let samples = raw(&frame);
            Ok::<_, crate::Error>((frame, samples))
        };
        // Cb, Y, Cr, Y
        let (_, samples) = decode(&packet(b"y208", &[1, 2, 3, 4])).unwrap();
        assert_eq!(samples, [2, 4, 1, 3]);
        // The lowest bits are 0, 1, 2 and 3.
        let ten = packet(b"y210", &[1, 2, 3, 4, 0b1110_0100]);
        let (frame, samples) = decode(&ten).unwrap();
        assert_eq!(frame.bit_depth(0), 10);
        assert_eq!(samples, [9, 0, 19, 0, 4, 0, 14, 0]);
        // Red, green and blue
        let (frame, samples) =
            decode(&packet(b"rg12", &[1, 2, 3, 4, 5, 6, 0x21, 0x43, 0x65])).unwrap();
        assert_eq!(frame.color().matrix, 0);
        assert_eq!(
            samples,
            [0x22, 0, 0x55, 0, 0x33, 0, 0x66, 0, 0x11, 0, 0x44, 0]
        );
        assert!(decode(&packet(b" rgf", &[0; 24])).is_err());
        for end in 1..ten.len() {
            assert!(decode(&ten[..end]).is_err(), "{end}");
        }
    }

    /// FFmpeg does not know these names, or not in AVI files.
    #[test]
    fn rare_names() {
        let decode = |name: &[u8; 4], bits, config: &[u8], packet: &[u8]| {
            let mut decoder = Decoder::new(Codec::from_fourcc(*name).unwrap());
            decoder.set_size(2, 2);
            decoder.set_fourcc(*name);
            decoder.set_bits_per_pixel(bits);
            decoder.configure(config).unwrap();
            decoder.decode(packet, None).unwrap();
            let frame = decoder.next_frame().unwrap();
            (0..frame.plane_count())
                .map(|plane| match frame.bit_depth(plane) {
                    8 => frame
                        .rows(plane)
                        .unwrap()
                        .flatten()
                        .map(|&s| s.into())
                        .collect(),
                    _ => frame.rows_16(plane).unwrap().flatten().copied().collect(),
                })
                .collect::<Vec<Vec<u16>>>()
        };
        // Two bytes for each sample, with the meaning in the highest bits.
        let words: Vec<u8> = (1..7u16).flat_map(|n| (n << 6 | 1).to_le_bytes()).collect();
        let planes = decode(b"P010", 12, &[], &words);
        assert_eq!(planes, [vec![1, 2, 3, 4], vec![5], vec![6]]);
        let planes = decode(b"P016", 12, &[], &words);
        assert_eq!(planes[2], [6 << 6 | 1]);
        // Values with 10 bits: Cb, Y, Cr and Y are 1, 2, 3, 4 and then 1023, 0, 1023, 0.
        let bits = [0x00, 0x40, 0x20, 0x0c, 0x04, 0xff, 0xc0, 0x0f, 0xfc, 0x00];
        let planes = decode(b"UYVY", 20, &[], &bits);
        assert_eq!(planes, [vec![2, 4, 0, 0], vec![1, 1023], vec![3, 1023]]);
        // A bitmap that tells where its colors are, with the last row first.
        let masks = [0xff, 0, 0, 0, 0, 0xff, 0, 0, 0, 0, 0xff, 0];
        let pixels: Vec<u8> = (1..17).collect();
        let planes = decode(b"\x03\0\0\0", 32, &masks, &pixels);
        assert_eq!(planes, [[10, 14, 2, 6], [11, 15, 3, 7], [9, 13, 1, 5]]);
    }
}
