//! Motion JPEG (ITU-T T.81), where every frame is a JPEG image. Many cameras and
//! capture cards write it.
//!
//! Interlaced video has two images in each packet, one for each field.

pub(crate) mod bare;
pub(crate) mod format_b;
mod huffman;
pub(crate) mod media100;
pub(crate) mod mxpeg;
#[cfg(test)]
pub(crate) mod random;
mod scan;
pub(crate) mod stacked;
mod tables;

pub(crate) use tables::WEIGHTS;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples, reduce};
use crate::idct;
use crate::jpegls;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::ZIGZAG;
use crate::uncompressed;

use huffman::Codes;
pub(crate) use scan::BlockReader;
use scan::{Scan, ScanComponent, Tables};

/// The codes for all coefficients after the first one that images have without their own: for luma,
/// or for Cb and Cr.
pub(crate) fn usual_codes(is_chroma: bool) -> Result<Vec<(u32, u8, u16)>> {
    match is_chroma {
        true => tables::AC_CHROMA.list(),
        false => tables::AC_LUMA.list(),
    }
}

/// The same for the size of the first coefficient.
pub(crate) fn usual_first_codes(is_chroma: bool) -> Result<Vec<(u32, u8, u16)>> {
    match is_chroma {
        true => tables::DC_CHROMA.list(),
        false => tables::DC_LUMA.list(),
    }
}

/// Turns a pixel into red, green and blue, for formats that always did it this way.
pub(crate) fn color([y, cb, cr]: [i32; 3]) -> [u8; 3] {
    let (cb, cr) = (cb - 128, cr - 128);
    let sums = [91881 * cr, -22554 * cb - 46802 * cr, 116130 * cb];
    sums.map(|sum| (y + ((sum + 32768) >> 16)).clamp(0, 255) as u8)
}

/// Where each image of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(size) = stream[at..].windows(3).position(|w| w == START_OF_IMAGE) {
        starts.push(at + size);
        // There can be a small image inside of a segment.
        at = skip_headers(stream, at + size + 2);
    }
    if starts.is_empty() && !stream.is_empty() {
        starts.push(0);
    }
    starts
}

/// The marker, and the start of the next one.
const START_OF_IMAGE: [u8; 3] = [0xff, 0xd8, 0xff];

/// Finds the end of the segments at a place.
fn skip_headers(stream: &[u8], mut at: usize) -> usize {
    while let Some(&[0xff, 0xc0..=0xcf | 0xda..=0xfe, high, low]) = stream.get(at..at + 4) {
        at += 2 + usize::from(u16::from_be_bytes([high, low]));
    }
    at.min(stream.len())
}

/// One of the planes of an image.
struct Component {
    /// What scans call it.
    name: u8,
    /// The number of blocks in each unit of the image.
    across: usize,
    down: usize,
    weight_table: usize,
    /// The weights by the order in which coefficients are stored.
    weights: [u16; 64],
    has_weights: bool,
    /// The plane that it becomes.
    plane: usize,
    /// The number of blocks in each row.
    columns: usize,
    /// The number of blocks that can be seen in each direction.
    visible_columns: usize,
    visible_rows: usize,
    /// Which blocks have not been decoded.
    lost: Vec<bool>,
    /// The coefficients, if they come in several scans.
    blocks: Vec<idct::Block>,
}

/// Avid's files have 10 rows more in American television, and 16 in European.
const MOST_HIDDEN_ROWS: usize = 16;

/// An image that is being decoded: a frame or a field.
struct Image {
    width: usize,
    height: usize,
    is_progressive: bool,
    chroma: ChromaFormat,
    components: Vec<Component>,
    /// The number of units, which have some blocks of every component.
    columns: usize,
    rows: usize,
    /// The whole frame. What is lost keeps the samples of the last one.
    picture: Picture<u8>,
    first_line: usize,
    step: usize,
}

/// What an image says about itself.
#[derive(Debug, Clone, Default)]
struct Facts {
    color: Color,
    pixel_aspect: Option<(u32, u32)>,
    /// Whether Adobe's marker says that the components are red, green and blue.
    is_rgb: bool,
    /// Whether the last row comes first.
    is_upside_down: bool,
}

impl Facts {
    fn new() -> Facts {
        Facts {
            color: Color {
                // JFIF says that JPEG is like this.
                matrix: 5,
                full_range: Some(true),
                ..Color::default()
            },
            ..Facts::default()
        }
    }

    /// Describes a frame. `missing` is how many macroblocks were not decoded.
    fn info(
        &self,
        (width, height): (usize, usize),
        missing: usize,
        is_damaged: bool,
        timestamp: Option<i64>,
    ) -> FrameInfo {
        let mut info = FrameInfo::new(width, height, timestamp);
        info.pixel_aspect = self.pixel_aspect;
        info.color = self.color;
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = is_damaged;
        info
    }
}

/// Where an image goes.
enum Target {
    /// It is the whole frame. It gets the picture of the last one if there is one.
    Frame(Option<Picture<u8>>),
    /// It is the first field of one.
    First(Option<Picture<u8>>),
    /// It is the other field, which has these lines. It gets the picture that has the
    /// first one.
    Second(usize, Picture<u8>),
}

pub(crate) struct Decoder {
    /// The height in the container.
    height: Option<usize>,
    /// Which field comes first in interlaced video.
    order: FieldOrder,
    has_fourcc: bool,
    /// Whether the images can have more rows than the container says. The first ones are not
    /// part of the picture then, but hold what television sends between pictures.
    has_hidden_rows: bool,
    /// Whether the data of a scan goes on to the end, without extra bytes in it.
    is_plain: bool,
    weights: [Option<[u16; 64]>; 4],
    tables: Tables,
    /// For Avid's video without compression, which can have the same name.
    uncompressed: uncompressed::Decoder,
    /// The last frame, for what is lost in the next one.
    last: Option<Arc<Picture<u8>>>,
}

impl Decoder {
    pub fn new() -> Decoder {
        let table = |codes: Codes| codes.table().ok();
        Decoder {
            height: None,
            order: FieldOrder::TopFirst,
            has_fourcc: false,
            has_hidden_rows: false,
            is_plain: false,
            weights: [None; 4],
            tables: Tables {
                dc: [table(tables::DC_LUMA), table(tables::DC_CHROMA), None, None],
                ac: [table(tables::AC_LUMA), table(tables::AC_CHROMA), None, None],
            },
            uncompressed: uncompressed::Decoder::default(),
            last: None,
        }
    }

    /// THP, for games on GameCube and Wii.
    pub fn thp() -> Decoder {
        Decoder {
            is_plain: true,
            ..Decoder::new()
        }
    }

    /// Nobody else may have the last frame any more, and then it need not be copied.
    fn take_last(&mut self) -> Option<Picture<u8>> {
        self.last.take().map(Arc::unwrap_or_clone)
    }

    /// Reads the segments of an image up to its end, and takes them from the data. The
    /// image is still there after an error if some of it may be fine.
    fn read_image(
        &mut self,
        rest: &mut &[u8],
        target: Target,
        facts: &mut Facts,
    ) -> Result<(Image, Result<()>)> {
        let data = *rest;
        let mut target = Some(target);
        let mut image: Option<Image> = None;
        let mut result = Ok(());
        let mut restart_interval = 0;
        let mut at = 0;
        loop {
            // What is between markers does not matter.
            let next = data[at..]
                .windows(2)
                .position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff));
            let Some(next) = next else {
                at = data.len();
                break;
            };
            let marker = data[at + next + 1];
            at += next + 2;
            match marker {
                // The end, or a new start without it.
                0xd9 => break,
                0xd8 if image.is_some() => {
                    at -= 2;
                    break;
                }
                0x01 | 0xd0..=0xd8 => continue,
                _ => {}
            }
            let size = data.get(at..at + 2).map(|size| number(size, 0));
            let segment = size.and_then(|size| data.get(at + 2..at + size.max(2)));
            let Some(segment) = segment else {
                result = result.and(Err(Error::UnexpectedEnd));
                at = data.len();
                break;
            };
            at += 2 + segment.len();
            let read = match marker {
                0xc0..=0xc2 => match target.take() {
                    Some(target) => {
                        image = Some(self.new_image(segment, marker == 0xc2, target, facts)?);
                        Ok(())
                    }
                    None => Err(Error::Invalid("an image has two headers")),
                },
                0xc3 | 0xf7 => return Err(Error::Unsupported("lossless JPEG")),
                0xc9..=0xcb | 0xcd..=0xcf => {
                    return Err(Error::Unsupported("JPEG with arithmetic coding"));
                }
                0xc5..=0xc7 => return Err(Error::Unsupported("hierarchical JPEG")),
                0xc4 => self.read_codes(segment),
                0xdb => self.read_weights(segment),
                0xdd if segment.len() < 2 => Err(Error::UnexpectedEnd),
                0xdd => {
                    restart_interval = number(segment, 0);
                    Ok(())
                }
                0xda if self.is_plain => match &mut image {
                    Some(image) => {
                        let data = &data[at..];
                        at += data.len();
                        match restart_interval {
                            0 => image
                                .read_scan_header(segment, self)
                                .and_then(|scan| image.read_plain_scan(&scan, &self.tables, data)),
                            _ => Err(Error::Unsupported("THP with restarts")),
                        }
                    }
                    None => return Err(Error::Missing("the header of an image")),
                },
                0xda => match &mut image {
                    Some(image) => image.read_scan_header(segment, self).and_then(|scan| {
                        let (size, result) =
                            image.read_scan(&scan, &self.tables, restart_interval, &data[at..]);
                        at += size;
                        result
                    }),
                    None => return Err(Error::Missing("the header of an image")),
                },
                0xe0..=0xef | 0xfe => {
                    self.read_note(marker, segment, facts);
                    Ok(())
                }
                _ => Ok(()),
            };
            result = result.and(read);
        }
        let mut image = image.ok_or(Error::Invalid("there is no image"))?;
        image.finish();
        *rest = &data[at..];
        Ok((image, result))
    }

    /// Reads the header of an image.
    fn new_image(
        &self,
        data: &[u8],
        is_progressive: bool,
        target: Target,
        facts: &mut Facts,
    ) -> Result<Image> {
        let (head, list) = data.split_at_checked(6).ok_or(Error::UnexpectedEnd)?;
        if head[0] != 8 {
            return Err(Error::Unsupported("JPEG with more than 8 bits"));
        }
        let (width, height) = (number(head, 3), number(head, 1));
        check_size(width, height)?;
        let list = list.as_chunks::<3>().0;
        let list = list.get(..head[5].into()).ok_or(Error::UnexpectedEnd)?;
        let across = |index: usize| usize::from(list[index][1] >> 4);
        let down = |index: usize| usize::from(list[index][1] & 15);
        let mut sizes: Vec<_> = (0..list.len()).map(|i| (across(i), down(i))).collect();
        if sizes
            .iter()
            .any(|&(x, y)| x == 0 || y == 0 || x > 4 || y > 4)
        {
            return Err(Error::Invalid("the size of a component"));
        }
        let chroma = match sizes[..] {
            [_] => {
                // Then this has no meaning.
                sizes[0] = (1, 1);
                ChromaFormat::Gray
            }
            [luma, cb, cr] if cb == cr && luma.0 % cb.0 == 0 && luma.1 % cb.1 == 0 => {
                let shift = |a: usize, b: usize| match a / b {
                    3 => usize::MAX,
                    ratio => ratio.ilog2() as usize,
                };
                ChromaFormat::from_shifts(shift(luma.0, cb.0), shift(luma.1, cb.1))
                    .ok_or(Error::Unsupported("this size of color planes in JPEG"))?
            }
            [_, _, _] => return Err(Error::Unsupported("this size of color planes in JPEG")),
            _ => return Err(Error::Unsupported("JPEG with 2 or 4 components")),
        };
        let names: Vec<_> = list.iter().map(|component| component[0]).collect();
        let is_rgb = chroma == ChromaFormat::Yuv444 && (facts.is_rgb || names == b"RGB");
        if is_rgb {
            facts.color.matrix = 0;
        }

        let (across, down) = sizes[0];
        let columns = width.div_ceil(8 * across);
        let rows = height.div_ceil(8 * down);
        let component = |index: usize| {
            let (own_across, own_down) = sizes[index];
            let visible = |size: usize, own: usize, all: usize| (size * own).div_ceil(8 * all);
            let blocks = columns * own_across * rows * own_down;
            Component {
                name: names[index],
                across: own_across,
                down: own_down,
                weight_table: (list[index][2] & 3).into(),
                weights: [0; 64],
                has_weights: false,
                // Green comes first in frames.
                plane: if is_rgb { [2, 0, 1][index] } else { index },
                columns: columns * own_across,
                visible_columns: visible(width, own_across, across),
                visible_rows: visible(height, own_down, down),
                lost: vec![true; blocks],
                blocks: vec![[0; 64]; if is_progressive { blocks } else { 0 }],
            }
        };
        let components = (0..sizes.len()).map(component).collect();
        let (step, first_line) = match &target {
            Target::Frame(_) => (1, 0),
            Target::First(_) => (2, (self.order == FieldOrder::BottomFirst).into()),
            Target::Second(first_line, _) => (2, *first_line),
        };
        let size = (8 * across * columns, 8 * down * rows * step);
        let picture = match target {
            Target::Frame(picture) | Target::First(picture) => picture,
            Target::Second(_, picture) => Some(picture),
        };
        let is_same = |picture: &Picture<u8>| {
            let luma = &picture.planes[0];
            picture.chroma == chroma && (luma.width, luma.height) == size
        };
        let picture = match picture.filter(is_same) {
            Some(picture) => picture,
            None => Picture::new(size.0, size.1, chroma, sizes.len(), 128)?,
        };
        Ok(Image {
            width,
            height,
            is_progressive,
            chroma,
            components,
            columns,
            rows,
            picture,
            first_line,
            step,
        })
    }

    /// Reads tables of codes.
    fn read_codes(&mut self, mut data: &[u8]) -> Result<()> {
        while let Some((head, rest)) = data.split_first_chunk::<17>() {
            let (kind, index) = (head[0] >> 4, usize::from(head[0] & 15));
            if kind > 1 || index > 3 {
                return Err(Error::Invalid("the number of a table"));
            }
            let counts: [u8; 16] = head[1..].try_into().unwrap();
            let count = counts.iter().map(|&count| usize::from(count)).sum();
            let (values, rest) = rest.split_at_checked(count).ok_or(Error::UnexpectedEnd)?;
            let table = Codes { counts, values }.table()?;
            match kind {
                0 => self.tables.dc[index] = Some(table),
                _ => self.tables.ac[index] = Some(table),
            }
            data = rest;
        }
        Ok(())
    }

    /// Reads tables with the weights of coefficients.
    fn read_weights(&mut self, mut data: &[u8]) -> Result<()> {
        while let Some((&head, rest)) = data.split_first() {
            let (is_large, index) = (head >> 4, usize::from(head & 15));
            if is_large > 1 || index > 3 {
                return Err(Error::Invalid("the number of a table"));
            }
            let size = if is_large == 1 { 128 } else { 64 };
            let (values, rest) = rest.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
            self.weights[index] = Some(std::array::from_fn(|i| match is_large {
                1 => number(values, 2 * i) as u16,
                _ => values[i].into(),
            }));
            data = rest;
        }
        Ok(())
    }

    /// Reads what applications and people add.
    fn read_note(&mut self, marker: u8, data: &[u8], facts: &mut Facts) {
        match marker {
            0xe0 if data.starts_with(b"JFIF\0") && data.len() >= 12 => {
                let (x, y) = (number(data, 8) as u32, number(data, 10) as u32);
                facts.pixel_aspect = match data[7] {
                    _ if x == 0 || y == 0 => None,
                    0 => Some(reduce(x, y)),
                    // The number of pixels in an inch or a centimeter.
                    _ => Some(reduce(y, x)),
                };
            }
            0xee if data.starts_with(b"Adobe") && data.len() >= 12 => {
                facts.is_rgb = data[11] == 0;
            }
            0xfe if data.starts_with(b"CS=ITU601") => facts.color.full_range = Some(false),
            // This is how they are in AVI files from these programs.
            0xfe if data.starts_with(b"Metasoft MJPEG Codec") => facts.is_upside_down = true,
            0xfe if data.starts_with(b"Intel(R) JPEG Library, version 1") => {
                facts.is_upside_down = self.has_fourcc;
            }
            0xfe if data.starts_with(b"AVID") => self.read_avid(data),
            _ => {}
        }
    }

    /// Avid's programs tell what kind of television the video is for.
    fn read_avid(&mut self, data: &[u8]) {
        match data.get(12) {
            Some(1) => self.order = FieldOrder::BottomFirst,
            Some(2) => self.order = FieldOrder::TopFirst,
            _ => {}
        }
    }

    /// Whether two images of this height are the fields of a frame.
    fn are_fields(&self, height: usize) -> bool {
        self.height.is_none_or(|frame| height < 3 * frame / 4)
    }

    pub fn decode_frame(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
    ) -> Result<(Frame, Result<()>)> {
        let mut facts = Facts::new();
        let is_interlaced = match image_sizes(data) {
            [Some(first), Some(second)] => {
                // With an odd number of rows, the second field has one row less.
                let is_alike = first.1 == second.1
                    || first.1 == second.1 + 1 && first.1.div_ceil(16) == second.1.div_ceil(16);
                first.0 == second.0 && is_alike && self.are_fields(first.1)
            }
            _ => false,
        };
        let last = self.take_last();
        let mut data = data;
        let target = match is_interlaced {
            true => Target::First(last),
            false => Target::Frame(last),
        };
        let (mut image, mut result) = self.read_image(&mut data, target, &mut facts)?;
        let mut missing = image.missing();
        let (width, mut height) = (image.width, image.height);
        let mut interlaced = None;
        if is_interlaced {
            height *= 2;
            interlaced = Some(self.order);
            let size = (image.columns, image.rows);
            let target = Target::Second(1 - image.first_line, image.picture);
            let (second, read) = self.read_image(&mut data, target, &mut facts)?;
            if (second.columns, second.rows) != size {
                return Err(Error::Invalid("the fields of a frame are not alike"));
            }
            missing += second.missing();
            result = result.and(read);
            image = second;
        }
        if missing > 0 {
            result = result.and(Err(Error::Invalid("a part of the image is missing")));
        }
        let picture = Arc::new(image.picture);
        self.last = Some(picture.clone());
        let mut info = facts.info((width, height), missing, result.is_err(), timestamp);
        info.interlaced = interlaced;
        let shown = self.height.filter(|_| self.has_hidden_rows);
        if let Some(hidden) = shown.and_then(|shown| height.checked_sub(shown))
            && (1..=MOST_HIDDEN_ROWS).contains(&hidden)
        {
            info.height -= hidden;
            let samples = Samples::Bytes(Arc::new(part(&picture, hidden, info.height)));
            return Ok((Frame { samples, info }, result));
        }
        let samples = Samples::Bytes(match facts.is_upside_down {
            true => Arc::new(turn(&picture, height)),
            false => picture,
        });
        Ok((Frame { samples, info }, result))
    }
}

/// Takes some of the rows, and leaves out those before `first`.
fn part(picture: &Picture<u8>, first: usize, rows: usize) -> Picture<u8> {
    let mut picture = picture.clone();
    for (index, plane) in picture.planes.iter_mut().enumerate() {
        let shift = picture.chroma.shifts(index).1;
        let first = first >> shift;
        let rows = rows.div_ceil(1 << shift).min(plane.height - first);
        plane.samples.truncate((first + rows) * plane.width);
        plane.samples.drain(..first * plane.width);
        plane.height = rows;
    }
    picture
}

/// Puts the last row first.
fn turn(picture: &Picture<u8>, height: usize) -> Picture<u8> {
    let mut turned = picture.clone();
    for (index, (plane, source)) in turned.planes.iter_mut().zip(&picture.planes).enumerate() {
        let rows = height.div_ceil(1 << picture.chroma.shifts(index).1);
        let source = source.samples.chunks_exact(source.width).take(rows).rev();
        for (row, source) in plane.samples.chunks_exact_mut(plane.width).zip(source) {
            row.copy_from_slice(source);
        }
    }
    turned
}

/// A number with two bytes.
fn number(data: &[u8], at: usize) -> usize {
    usize::from(data[at]) << 8 | usize::from(data[at + 1])
}

/// The sizes of the first two images, without decoding them.
fn image_sizes(data: &[u8]) -> [Option<(usize, usize)>; 2] {
    let mut sizes = [None; 2];
    let mut at = 0;
    for size in &mut sizes {
        let start = data[at..].windows(3).position(|w| w == START_OF_IMAGE);
        let Some(start) = start else { break };
        at += start + 2;
        let end = skip_headers(data, at);
        while at + 9 <= end {
            if matches!(data[at + 1], 0xc0..=0xc2) {
                *size = Some((number(data, at + 7), number(data, at + 5)));
            }
            at += 2 + number(data, at + 2);
        }
        at = end;
    }
    sizes
}

impl Image {
    fn read_scan_header(&mut self, data: &[u8], decoder: &Decoder) -> Result<Scan> {
        let count = usize::from(*data.first().ok_or(Error::UnexpectedEnd)?);
        let (list, rest) = data[1..]
            .split_at_checked(2 * count)
            .ok_or(Error::UnexpectedEnd)?;
        let &[first, last, bits, ..] = rest else {
            return Err(Error::UnexpectedEnd);
        };
        let mut components: Vec<ScanComponent> = Vec::new();
        for &[name, tables] in list.as_chunks().0 {
            let index = self.components.iter().position(|c| c.name == name);
            let index = index.filter(|index| components.iter().all(|c| c.index != *index));
            let index = index.ok_or(Error::Invalid("a scan has an unknown component"))?;
            let component = &mut self.components[index];
            if !component.has_weights {
                // Later tables are for other images.
                let weights = decoder.weights[component.weight_table];
                component.weights = weights.ok_or(Error::Missing("the weights of an image"))?;
                component.has_weights = true;
            }
            components.push(ScanComponent {
                index,
                dc_table: usize::from(tables >> 4) & 3,
                ac_table: usize::from(tables & 3),
            });
        }
        let (before, shift) = (bits >> 4, bits & 15);
        let is_valid = !components.is_empty()
            && (!self.is_progressive
                || (first == 0 && last == 0)
                || (first > 0 && first <= last && last < 64 && components.len() == 1));
        if !is_valid || shift > 13 {
            return Err(Error::Invalid("the header of a scan"));
        }
        Ok(Scan {
            components,
            first: first.into(),
            last: last.into(),
            shift: shift.into(),
            is_refinement: before > 0,
            changed: Vec::new(),
        })
    }

    /// Turns coefficients into samples, if they had to wait for all scans.
    fn finish(&mut self) {
        if !self.is_progressive {
            return;
        }
        for component in &mut self.components {
            let plane = &mut self.picture.planes[component.plane];
            let stride = plane.width * self.step;
            for (number, block) in component.blocks.iter_mut().enumerate() {
                if component.lost[number] {
                    continue;
                }
                for (&place, &weight) in ZIGZAG.iter().zip(&component.weights) {
                    let value = &mut block[usize::from(place)];
                    *value = value.wrapping_mul(weight as i16);
                }
                block[0] = block[0].saturating_add(1024);
                idct::simple(block);
                let (x, y) = (number % component.columns, number / component.columns);
                let start = self.first_line * plane.width + 8 * (y * stride + x);
                idct::put(block, &mut plane.samples[start..], stride);
            }
            component.blocks = Vec::new();
        }
    }

    /// How many macroblocks were not decoded.
    fn missing(&self) -> usize {
        let missing = |component: &Component| {
            let rows = component.lost.chunks_exact(component.columns);
            let lost = rows
                .take(component.visible_rows)
                .flat_map(|row| &row[..component.visible_columns])
                .filter(|lost| **lost);
            let (x, y) = self.chroma.shifts(component.plane);
            (lost.count() << (x + y)).div_ceil(4)
        };
        self.components.iter().map(missing).max().unwrap_or(0)
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.height = Some(height);
        self.uncompressed.set_size(width, height);
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.uncompressed.set_fourcc(fourcc);
        // The capture cards that made this in AVI files mostly were for American
        // television, which has the bottom field first.
        self.has_fourcc = true;
        let fourcc = fourcc.map(|c| c.to_ascii_uppercase());
        self.has_hidden_rows = matches!(&fourcc, b"AVRN" | b"AVDJ");
        self.order = match &fourcc {
            b"MJPG" => FieldOrder::BottomFirst,
            _ => FieldOrder::TopFirst,
        };
    }

    /// Takes tables for all images.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if config.starts_with(&[0x2c, 0, 0, 0, 0x18, 0, 0, 0]) {
            self.read_avid(config);
        }
        self.uncompressed.configure(config)
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if self.uncompressed.is_avid() {
            return self.uncompressed.decode(data, timestamp, output);
        }
        if jpegls::is_image(data) {
            return jpegls::decode(data, timestamp, output);
        }
        let (frame, result) = self.decode_frame(data, timestamp)?;
        output.show(frame);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}
