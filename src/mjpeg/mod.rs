//! Motion JPEG (ITU-T T.81), where every frame is a JPEG image. Many cameras and
//! capture cards write it.
//!
//! Interlaced video has two images in each packet, one for each field.

mod arithmetic;
pub(crate) mod bare;
pub(crate) mod format_b;
mod four;
mod huffman;
mod lossless;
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
use crate::picture::{ChromaFormat, Picture, Sample, check_size};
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
    /// The number of blocks that can be seen in each direction, or of samples in lossless images.
    visible_columns: usize,
    visible_rows: usize,
    /// Which blocks have not been decoded, or which rows of lossless images.
    lost: Vec<bool>,
    /// The coefficients, if they come in several scans.
    blocks: Vec<idct::Block>,
}

/// Avid's files have 10 rows more in American television, and 16 in European.
const MOST_HIDDEN_ROWS: usize = 16;

/// How an image is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Each block comes as a whole.
    Sequential,
    /// The coefficients of a block come in several scans.
    Progressive,
    /// There are no blocks, only the differences to samples before.
    Lossless,
}

/// What the marker before the header of an image says.
#[derive(Debug, Clone, Copy)]
struct Process {
    kind: Kind,
    is_arithmetic: bool,
}

impl Process {
    /// The usual one.
    const BASELINE: Process = Process {
        kind: Kind::Sequential,
        is_arithmetic: false,
    };

    fn new(marker: u8) -> Result<Process> {
        let kind = match marker {
            0xc0..=0xc2 | 0xc9 | 0xca if marker & 3 == 2 => Kind::Progressive,
            0xc0..=0xc2 | 0xc9 | 0xca => Kind::Sequential,
            0xc3 => Kind::Lossless,
            0xcb => return Err(Error::Unsupported("lossless JPEG with arithmetic coding")),
            0xf7 => return Err(Error::Unsupported("JPEG-LS in an image of this kind")),
            _ => return Err(Error::Unsupported("hierarchical JPEG")),
        };
        Ok(Process {
            kind,
            is_arithmetic: marker > 0xc8,
        })
    }
}

/// An image that is being decoded: a frame or a field.
struct Image<S = u8> {
    width: usize,
    height: usize,
    process: Process,
    /// The number of bits of each sample.
    depth: u8,
    chroma: ChromaFormat,
    components: Vec<Component>,
    /// The number of units, which have some blocks of every component.
    columns: usize,
    rows: usize,
    /// The whole frame. What is lost keeps the samples of the last one.
    picture: Picture<S>,
    first_line: usize,
    step: usize,
}

/// What an image says about itself.
#[derive(Debug, Clone, Default)]
struct Facts {
    color: Color,
    pixel_aspect: Option<(u32, u32)>,
    /// What Adobe's marker says about the components: 0 for red, green and blue, or for ink, 1
    /// for Y, Cb and Cr, and 2 for the same with black.
    transform: Option<u8>,
    /// Whether lossless images by Pegasus have differences between colors.
    has_differences: bool,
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
enum Target<S = u8> {
    /// It is the whole frame. It gets the picture of the last one if there is one.
    Frame(Option<Picture<S>>),
    /// It is the first field of one.
    First(Option<Picture<S>>),
    /// It is the other field, which has these lines. It gets the picture that has the
    /// first one.
    Second(usize, Picture<S>),
}

/// A sample of an image with 8 bits, or with more. Lossless images always have the larger ones
/// while they are decoded.
trait Pixel: Sample {
    /// Turns coefficients into samples.
    fn put(block: &mut idct::Block, samples: &mut [Self], stride: usize);
    fn wrap(picture: Arc<Picture<Self>>) -> Samples;
    /// Remembers a frame, for what is lost in the next one.
    fn keep(decoder: &mut Decoder, picture: &Arc<Picture<Self>>);
}

impl Pixel for u8 {
    #[inline(always)]
    fn put(block: &mut idct::Block, samples: &mut [u8], stride: usize) {
        idct::simple(block);
        idct::put(block, samples, stride);
    }

    fn wrap(picture: Arc<Picture<u8>>) -> Samples {
        Samples::Bytes(picture)
    }

    fn keep(decoder: &mut Decoder, picture: &Arc<Picture<u8>>) {
        decoder.last = Some(picture.clone());
    }
}

impl Pixel for u16 {
    #[inline(always)]
    fn put(block: &mut idct::Block, samples: &mut [u16], stride: usize) {
        idct::vc3_12(block);
        for (row, values) in samples.chunks_mut(stride).zip(block.as_chunks::<8>().0) {
            for (sample, &value) in row[..8].iter_mut().zip(values) {
                *sample = value.clamp(0, 4095) as u16;
            }
        }
    }

    fn wrap(picture: Arc<Picture<u16>>) -> Samples {
        Samples::Words(picture)
    }

    fn keep(_: &mut Decoder, _: &Arc<Picture<u16>>) {}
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
                conditions: arithmetic::Conditions::default(),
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
    fn read_image<S: Pixel>(
        &mut self,
        rest: &mut &[u8],
        target: Target<S>,
        facts: &mut Facts,
    ) -> Result<(Image<S>, Result<()>)> {
        let data = *rest;
        let mut target = Some(target);
        self.tables.conditions = arithmetic::Conditions::default();
        let mut image: Option<Image<S>> = None;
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
                0xc4 => self.read_codes(segment),
                0xcc => self.tables.conditions.read(segment),
                0xc0..=0xcf | 0xf7 => {
                    let process = Process::new(marker)?;
                    match target.take() {
                        Some(target) => {
                            image = Some(self.new_image(segment, process, target, facts)?);
                            Ok(())
                        }
                        None => Err(Error::Invalid("an image has two headers")),
                    }
                }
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
    fn new_image<S: Pixel>(
        &self,
        data: &[u8],
        process: Process,
        target: Target<S>,
        facts: &mut Facts,
    ) -> Result<Image<S>> {
        let (head, list) = data.split_at_checked(6).ok_or(Error::UnexpectedEnd)?;
        let is_lossless = process.kind == Kind::Lossless;
        // Differences need one bit more.
        let depth = match is_lossless && facts.has_differences {
            true => 9,
            false => head[0],
        };
        let is_wide = size_of::<S>() > 1;
        match head[0] {
            2..=16 if is_lossless && is_wide => {}
            8 if !is_lossless && !is_wide => {}
            12 if !is_lossless && is_wide => {}
            _ => return Err(Error::Unsupported("JPEG with this number of bits")),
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
            [luma, cb, cr, black] if luma != black || cb != cr => {
                return Err(Error::Unsupported("this size of color planes in JPEG"));
            }
            [luma, cb, cr] | [luma, cb, cr, _]
                if cb == cr && luma.0 % cb.0 == 0 && luma.1 % cb.1 == 0 =>
            {
                let shift = |a: usize, b: usize| match a / b {
                    3 => usize::MAX,
                    ratio => ratio.ilog2() as usize,
                };
                ChromaFormat::from_shifts(shift(luma.0, cb.0), shift(luma.1, cb.1))
                    .ok_or(Error::Unsupported("this size of color planes in JPEG"))?
            }
            [_, _, _] | [_, _, _, _] => {
                return Err(Error::Unsupported("this size of color planes in JPEG"));
            }
            _ => return Err(Error::Unsupported("JPEG with 2 or more than 4 components")),
        };
        let names: Vec<_> = list.iter().map(|component| component[0]).collect();
        if names == b"CMYK" {
            facts.transform = Some(0);
        }
        // Ink is turned into red, green and blue at the end.
        let is_rgb = chroma == ChromaFormat::Yuv444
            && match sizes.len() {
                // Almost all images without losses are like this, and few of them say so.
                _ if is_lossless && sizes[0] == (1, 1) => facts.transform.is_none_or(|t| t == 0),
                3 => facts.transform == Some(0) || names == b"RGB",
                _ => false,
            };
        if is_rgb {
            facts.color.matrix = 0;
        }

        let (across, down) = sizes[0];
        let columns = width.div_ceil(8 * across);
        let rows = height.div_ceil(8 * down);
        let is_progressive = process.kind == Kind::Progressive;
        let unit = if is_lossless { 1 } else { 8 };
        let component = |index: usize| {
            let (own_across, own_down) = sizes[index];
            let visible = |size: usize, own: usize, all: usize| (size * own).div_ceil(unit * all);
            let blocks = columns * own_across * rows * own_down;
            Component {
                name: names[index],
                across: own_across,
                down: own_down,
                weight_table: (list[index][2] & 3).into(),
                weights: [0; 64],
                has_weights: false,
                // Green comes first in frames.
                plane: if is_rgb { [2, 0, 1, 3][index] } else { index },
                columns: columns * own_across,
                visible_columns: visible(width, own_across, across),
                visible_rows: visible(height, own_down, down),
                lost: vec![
                    true;
                    if is_lossless {
                        8 * rows * own_down
                    } else {
                        blocks
                    }
                ],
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
        let is_same = |picture: &Picture<S>| {
            let luma = &picture.planes[0];
            picture.chroma == chroma
                && picture.planes.len() == sizes.len()
                && (luma.width, luma.height) == size
        };
        let picture = match picture.filter(is_same) {
            Some(picture) => picture,
            None => {
                let gray = S::from_word(1 << (depth - 1));
                Picture::new(size.0, size.1, chroma, sizes.len(), gray)?
            }
        };
        Ok(Image {
            width,
            height,
            process,
            depth,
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
                facts.transform = Some(data[11]);
            }
            0xe0..=0xef if data.starts_with(b"LJIF") && data.len() >= 13 => {
                facts.has_differences = data[12] == 2;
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
        let facts = Facts::new();
        let headers = image_headers(data);
        let is_interlaced = match headers {
            [Some(first), Some(second)] => {
                // With an odd number of rows, the second field has one row less.
                let is_alike = first.height == second.height
                    || first.height == second.height + 1
                        && first.height.div_ceil(16) == second.height.div_ceil(16);
                first.width == second.width && is_alike && self.are_fields(first.height)
            }
            _ => false,
        };
        let last = self.take_last();
        match headers[0] {
            Some(header) if header.is_wide => {
                self.decode_images::<u16>(data, None, is_interlaced, facts, timestamp)
            }
            _ => self.decode_images::<u8>(data, last, is_interlaced, facts, timestamp),
        }
    }

    fn decode_images<S: Pixel>(
        &mut self,
        mut data: &[u8],
        last: Option<Picture<S>>,
        is_interlaced: bool,
        mut facts: Facts,
        timestamp: Option<i64>,
    ) -> Result<(Frame, Result<()>)> {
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
            let size = (image.columns, image.rows, image.depth, image.process.kind);
            let target = Target::Second(1 - image.first_line, image.picture);
            let (second, read) = self.read_image(&mut data, target, &mut facts)?;
            if (
                second.columns,
                second.rows,
                second.depth,
                second.process.kind,
            ) != size
            {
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
        S::keep(self, &picture);
        let mut info = facts.info((width, height), missing, result.is_err(), timestamp);
        info.interlaced = interlaced;
        info.bit_depth = image.depth;
        let mut samples = S::wrap(picture);
        if let (Kind::Lossless, Samples::Words(picture)) = (image.process.kind, &samples) {
            samples = lossless::finish(picture, &facts, &mut info);
        }
        if samples.planes() == 4 {
            match facts.transform {
                Some(transform @ (0 | 2)) if image.process.kind != Kind::Lossless => {
                    samples = four::mix(&samples, transform == 0, &mut info);
                }
                _ => info.alpha_depth = info.bit_depth,
            }
        }
        let shown = self.height.filter(|_| self.has_hidden_rows);
        if let Some(hidden) = shown.and_then(|shown| height.checked_sub(shown))
            && (1..=MOST_HIDDEN_ROWS).contains(&hidden)
        {
            info.height -= hidden;
            samples = match samples {
                Samples::Bytes(all) => Samples::Bytes(Arc::new(part(&all, hidden, info.height))),
                Samples::Words(all) => Samples::Words(Arc::new(part(&all, hidden, info.height))),
            };
        } else if facts.is_upside_down {
            samples = match samples {
                Samples::Bytes(picture) => Samples::Bytes(Arc::new(turn(&picture, height))),
                Samples::Words(picture) => Samples::Words(Arc::new(turn(&picture, height))),
            };
        }
        Ok((Frame { samples, info }, result))
    }
}

/// Takes some of the rows, and leaves out those before `first`.
fn part<S: Copy>(picture: &Picture<S>, first: usize, rows: usize) -> Picture<S> {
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
fn turn<S: Copy>(picture: &Picture<S>, height: usize) -> Picture<S> {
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

/// A part of the header of an image.
#[derive(Debug, Clone, Copy)]
struct Header {
    width: usize,
    height: usize,
    /// Whether the samples need more than a byte while they are decoded.
    is_wide: bool,
}

/// Finds the headers of the first two images, without decoding them.
fn image_headers(data: &[u8]) -> [Option<Header>; 2] {
    let mut headers = [None; 2];
    let mut at = 0;
    for header in &mut headers {
        let start = data[at..].windows(3).position(|w| w == START_OF_IMAGE);
        let Some(start) = start else { break };
        at += start + 2;
        let end = skip_headers(data, at);
        while at + 9 <= end {
            let marker = data[at + 1];
            if matches!(marker, 0xc0..=0xc3 | 0xc9 | 0xca) {
                *header = Some(Header {
                    width: number(data, at + 7),
                    height: number(data, at + 5),
                    is_wide: marker == 0xc3 || data[at + 4] > 8,
                });
            }
            at += 2 + number(data, at + 2);
        }
        at = end;
    }
    headers
}

impl<S: Pixel> Image<S> {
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
            if !component.has_weights && self.process.kind != Kind::Lossless {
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
            && match self.process.kind {
                Kind::Sequential => shift < 14,
                Kind::Progressive if first == 0 => last == 0 && shift < 14,
                Kind::Progressive => {
                    first <= last && last < 64 && shift < 14 && components.len() == 1
                }
                // This is the way to predict here, and how many bits are left out.
                Kind::Lossless => matches!(first, 1..=7) && shift < self.depth,
            };
        if !is_valid {
            return Err(Error::Invalid("the header of a scan"));
        }
        Ok(Scan {
            components,
            first: first.into(),
            last: last.into(),
            shift: shift.into(),
            is_progressive: self.process.kind == Kind::Progressive,
            is_refinement: before > 0,
            changed: Vec::new(),
        })
    }

    /// Turns coefficients into samples, if they had to wait for all scans.
    fn finish(&mut self) {
        if self.process.kind != Kind::Progressive {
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
                block[0] = block[0].saturating_add(1 << (self.depth + 2));
                let (x, y) = (number % component.columns, number / component.columns);
                let start = self.first_line * plane.width + 8 * (y * stride + x);
                S::put(block, &mut plane.samples[start..], stride);
            }
            component.blocks = Vec::new();
        }
    }

    /// How many macroblocks were not decoded.
    fn missing(&self) -> usize {
        let missing = |component: &Component| {
            let (x, y) = self.chroma.shifts(component.plane);
            if self.process.kind == Kind::Lossless {
                let rows = component.lost.iter().take(component.visible_rows);
                let lost = rows.filter(|lost| **lost).count() * component.visible_columns;
                return (lost << (x + y)).div_ceil(256);
            }
            let rows = component.lost.chunks_exact(component.columns);
            let lost = rows
                .take(component.visible_rows)
                .flat_map(|row| &row[..component.visible_columns])
                .filter(|lost| **lost);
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
