//! AVS2 (GB/T 33475.2), the second video format of the Chinese Audio Video Standard.

pub(crate) mod arithmetic;
pub(crate) mod block;
pub(crate) mod filter;
pub(crate) mod intra;
pub(crate) mod motion;
pub(crate) mod offsets;
#[cfg(test)]
mod random;
mod residue;
pub(crate) mod transform;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::avs::residue::{read_number, read_signed};
use crate::avs::unescape;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};
use crate::startcode::sections;
use arithmetic::{Arithmetic, Contexts};
use block::{Canvas, Reference, Room, Scene, Slice};
use filter::{Factors, Settings};
use motion::Distance;

// Start codes. Slices have the number of their row.
const LAST_SLICE: u8 = 0x8f;
const SEQUENCE: u8 = 0xb0;
const END: u8 = 0xb1;
const INTRA_PICTURE: u8 = 0xb3;
const EXTENSION: u8 = 0xb5;
const INTER_PICTURE: u8 = 0xb6;

/// Which pictures a picture needs, and which ones are not needed after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Needs {
    is_reference: bool,
    /// How many pictures before this one they are in the stream.
    references: Vec<u8>,
    removed: Vec<u8>,
}

impl Needs {
    fn parse(bits: &mut BitReader) -> Needs {
        let is_reference = bits.flag();
        let mut list = || (0..bits.take(3)).map(|_| bits.take(6) as u8).collect();
        let needs = Needs {
            is_reference,
            references: list(),
            removed: list(),
        };
        bits.skip(1);
        needs
    }
}

/// What applies to the whole video.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    width: usize,
    height: usize,
    /// For each sample.
    bits: u32,
    /// The logarithm of the size of the largest blocks.
    tree_size: u32,
    is_progressive: bool,
    /// Whether all pictures are shown in the order of the stream.
    low_delay: bool,
    /// How many pictures later than in the stream they are shown.
    delay: u32,
    aspect_code: u32,
    /// The part that should be shown, which only matters for the shape of the pixels.
    display_size: Option<(u32, u32)>,
    color: Color,
    has_layers: bool,
    has_matrices: bool,
    has_backgrounds: bool,
    /// Whether blocks in F pictures can take the motion of their neighbours.
    has_skip_modes: bool,
    /// Whether blocks in F pictures can mix two pictures with one vector.
    has_pairs: bool,
    /// The same for blocks that take the motion of another picture.
    has_weighted_skip: bool,
    has_uneven_parts: bool,
    /// Whether there are long and narrow transforms.
    has_inter_strips: bool,
    has_intra_strips: bool,
    has_second_transform: bool,
    has_offsets: bool,
    has_adaptive_filter: bool,
    /// Whether vectors are less exact if they are far from what was expected.
    has_growing_steps: bool,
    needs: Vec<Needs>,
    crosses_slices: bool,
}

impl Sequence {
    fn parse(bits: &mut BitReader) -> Result<Sequence> {
        let profile = bits.take(8);
        bits.skip(8); // Level.
        let is_progressive = bits.flag();
        let has_fields = bits.flag();
        let (width, height) = (bits.take(14) as usize, bits.take(14) as usize);
        let chroma = bits.take(2);
        bits.skip(3); // How many bits the samples had before.
        let precision = if profile == 0x22 { bits.take(3) } else { 1 };
        let aspect_code = bits.take(4);
        // Frame rate and bit rate, with a marker between its parts.
        bits.skip(4 + 18 + 1 + 12);
        let low_delay = bits.flag();
        bits.skip(1);
        let has_layers = bits.flag();
        bits.skip(18); // The size of the buffer.
        let tree_size = bits.take(3);
        let has_matrices = bits.flag();
        if has_matrices && bits.flag() {
            for _ in 0..16 + 64 {
                read_number(bits)?;
            }
        }
        let has_backgrounds = !bits.flag();
        let [
            has_skip_modes,
            has_pairs,
            has_weighted_skip,
            has_uneven_parts,
            has_inter_strips,
            has_intra_strips,
            has_second_transform,
            has_offsets,
            has_adaptive_filter,
            has_growing_steps,
        ] = [(); 10].map(|()| bits.flag());
        bits.skip(1);
        let needs = (0..bits.take(6)).map(|_| Needs::parse(bits)).collect();
        let delay = if low_delay { 0 } else { bits.take(5) };
        let crosses_slices = bits.flag();
        bits.check()?;
        check_size(width, height)?;
        if width < 16 || height < 16 || !(4..=6).contains(&tree_size) {
            return Err(Error::Invalid("the sequence header"));
        }
        if has_fields {
            return Err(Error::Unsupported("AVS2 with separate fields"));
        }
        if chroma != 1 {
            return Err(Error::Unsupported("AVS2 with other than 4:2:0"));
        }
        if !(1..=2).contains(&precision) {
            return Err(Error::Unsupported("AVS2 with more than 10 bits"));
        }
        Ok(Sequence {
            width,
            height,
            bits: 6 + 2 * precision,
            tree_size,
            is_progressive,
            low_delay,
            delay,
            aspect_code,
            display_size: None,
            color: Color::default(),
            has_layers,
            has_matrices,
            has_backgrounds,
            has_skip_modes,
            has_pairs,
            has_weighted_skip,
            has_uneven_parts,
            has_inter_strips,
            has_intra_strips,
            has_second_transform,
            has_offsets,
            has_adaptive_filter,
            has_growing_steps,
            needs,
            crosses_slices,
        })
    }

    /// Reads what follows the sequence header.
    fn extend(&mut self, bits: &mut BitReader) {
        if let Some((color, size)) = crate::avs::read_display(bits) {
            self.color = color;
            self.display_size = size;
        }
    }

    fn pixel_aspect(&self) -> Option<(u32, u32)> {
        let whole = (self.width as u32, self.height as u32);
        crate::avs::pixel_aspect(self.aspect_code, self.display_size.unwrap_or(whole))
    }

    /// The size of whole blocks, in samples.
    fn whole_size(&self) -> (usize, usize) {
        (
            self.width.next_multiple_of(8),
            self.height.next_multiple_of(8),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureKind {
    Intra,
    P,
    B,
    /// Like P, and blocks can also be predicted from two places.
    F,
}

/// What applies to one picture.
#[derive(Debug, Clone)]
struct Header {
    kind: PictureKind,
    /// Its number in the stream. It starts again after 255.
    number: u8,
    /// How much later it is shown than it could be.
    delay: u32,
    needs: Needs,
    is_progressive: bool,
    top_first: bool,
    repeats_field: bool,
    /// Whether the quantizer stays the same everywhere.
    has_fixed_quantizer: bool,
    quantizer: u8,
    settings: Settings,
}

impl Header {
    fn parse(bits: &mut BitReader, code: u8, sequence: &Sequence) -> Result<Header> {
        bits.skip(32); // How full the buffer is.
        let kind = if code == INTER_PICTURE {
            let kind = match bits.take(2) {
                1 => PictureKind::P,
                2 => PictureKind::B,
                3 => PictureKind::F,
                _ => return Err(Error::Invalid("the kind of a picture")),
            };
            // Such a picture is a background, or it is predicted from one.
            if sequence.has_backgrounds
                && kind != PictureKind::B
                && ((kind == PictureKind::P && bits.flag()) || bits.flag())
            {
                return Err(Error::Unsupported("AVS2 with background pictures"));
            }
            kind
        } else {
            if bits.flag() {
                bits.skip(24); // The time of day.
            }
            if sequence.has_backgrounds && bits.flag() {
                return Err(Error::Unsupported("AVS2 with background pictures"));
            }
            PictureKind::Intra
        };
        let number = bits.take(8) as u8;
        if sequence.has_layers {
            bits.skip(3);
        }
        let delay = if sequence.low_delay {
            0
        } else {
            read_number(bits)?
        };
        let needs = match bits.flag() {
            true => {
                let needs = sequence.needs.get(bits.take(5) as usize);
                needs.ok_or(Error::Invalid("the references"))?.clone()
            }
            false => Needs::parse(bits),
        };
        if sequence.low_delay {
            read_number(bits)?; // How often the buffer is checked.
        }
        let is_progressive = bits.flag();
        if !is_progressive && !bits.flag() {
            return Err(Error::Unsupported("AVS2 with separate fields"));
        }
        let (top_first, repeats_field) = (bits.flag(), bits.flag());
        let has_fixed_quantizer = bits.flag();
        let quantizer = bits.take(7) as u8;
        if kind != PictureKind::Intra {
            if kind != PictureKind::B {
                bits.skip(1);
            }
            bits.skip(1); // Whether decoding could start before this picture.
        }
        let edges = match bits.flag() {
            true => None,
            false if bits.flag() => Some([read_signed(bits)?, read_signed(bits)?]),
            false => Some([0; 2]),
        };
        let chroma_quantizers = match bits.flag() {
            true => [0; 2],
            false => [read_signed(bits)?, read_signed(bits)?],
        };
        let mut numbers = edges.iter().flatten().chain(&chroma_quantizers);
        if delay > 63 || numbers.any(|number| number.abs() > 64) {
            return Err(Error::Invalid("the picture header"));
        }
        if sequence.has_matrices && bits.flag() {
            return Err(Error::Unsupported("AVS2 with quantization matrices"));
        }
        let (mut luma, mut chroma) = (None, [None; 2]);
        if sequence.has_adaptive_filter {
            let [has_luma, has_cb, has_cr] = [(); 3].map(|()| bits.flag());
            if has_luma {
                luma = Some(read_luma_factors(bits)?);
            }
            for (factors, _) in chroma
                .iter_mut()
                .zip([has_cb, has_cr])
                .filter(|(_, has)| *has)
            {
                *factors = Some(read_factors(bits)?);
            }
        }
        bits.check()?;
        check_quantizer(quantizer, sequence)?;
        Ok(Header {
            kind,
            number,
            delay,
            needs,
            is_progressive,
            top_first,
            repeats_field,
            has_fixed_quantizer,
            quantizer,
            settings: Settings {
                edges,
                luma,
                chroma,
                skips_still_edges: matches!(kind, PictureKind::P | PictureKind::F),
                has_inter_strips: sequence.has_inter_strips,
                crosses_slices: sequence.crosses_slices,
                chroma_quantizers,
                tree_size: sequence.tree_size,
                bits: sequence.bits,
            },
        })
    }
}

fn check_quantizer(quantizer: u8, sequence: &Sequence) -> Result<()> {
    match u32::from(quantizer) < 64 + 8 * (sequence.bits - 8) {
        true => Ok(()),
        false => Err(Error::Invalid("a quantizer")),
    }
}

/// Reads the adaptive loop filter for luma: up to 16 filters, and where each one starts.
pub(crate) fn read_luma_factors(bits: &mut BitReader) -> Result<Box<[Factors; 16]>> {
    let count = read_number(bits)? as usize + 1;
    if count > 16 {
        return Err(Error::Invalid("the number of filters"));
    }
    let mut all = Box::new([[0; 9]; 16]);
    let mut start = 0;
    for number in 0..count {
        if number > 0 {
            start += if count < 16 {
                read_number(bits)? as usize
            } else {
                1
            };
        }
        if start > 15 {
            return Err(Error::Invalid("where a filter starts"));
        }
        let factors = read_factors(bits)?;
        all[start..].fill(factors);
    }
    Ok(all)
}

pub(crate) fn read_factors(bits: &mut BitReader) -> Result<Factors> {
    let mut factors = [0; 9];
    for factor in &mut factors {
        *factor = read_signed(bits)?;
        if factor.abs() > 1 << 12 {
            return Err(Error::Invalid("the coefficients of a filter"));
        }
    }
    // All together they are 64.
    factors[8] += 64 - 2 * factors[..8].iter().sum::<i32>();
    Ok(factors)
}

/// Pictures for one kind of samples.
#[derive(Clone)]
struct Pictures<S> {
    /// With their numbers.
    references: Vec<(i64, Arc<Reference<S>>)>,
    is_damaged: Vec<i64>,
}

/// The most pictures that are kept.
const MOST_REFERENCES: usize = 16;

impl<S: Sample + Send + Sync> Pictures<S> {
    const fn new() -> Pictures<S> {
        Pictures {
            references: Vec::new(),
            is_damaged: Vec::new(),
        }
    }

    /// Finds the pictures that are needed. Returns also whether all are there.
    fn find(&self, header: &Header, number: i64) -> Result<(Vec<Arc<Reference<S>>>, bool)> {
        let mut is_fine = true;
        let mut found = Vec::new();
        if header.kind == PictureKind::Intra {
            return Ok((found, is_fine));
        }
        for &distance in &header.needs.references {
            let wanted = number - i64::from(distance);
            let (other, reference) = self
                .references
                .iter()
                .min_by_key(|(other, _)| (other - wanted).abs())
                .ok_or(Error::Missing("a picture to predict from"))?;
            is_fine &= *other == wanted && !self.is_damaged.contains(other);
            found.push(Arc::clone(reference));
        }
        let least = if header.kind == PictureKind::B { 2 } else { 1 };
        if found.len() < least {
            return Err(Error::Invalid("the references"));
        }
        Ok((found, is_fine))
    }
}

#[derive(Clone)]
pub(crate) struct Decoder {
    sequence: Option<Sequence>,
    bytes: Pictures<u8>,
    words: Pictures<u16>,
    /// The number of the last picture.
    last: Option<i64>,
    /// Frames that are not shown yet, by their place in time.
    waiting: BTreeMap<i64, Frame>,
    threads: usize,
}

/// A picture with its slices.
struct Parts<'a> {
    code: u8,
    header: &'a [u8],
    slices: Vec<(u8, &'a [u8])>,
}

/// A slice that is about to be decoded.
struct Start<'a> {
    /// The first of the largest blocks.
    tree: usize,
    bits: BitReader<'a>,
    quantizer: u8,
    has_differences: bool,
    has_offsets: [bool; 3],
}

impl<'a> Start<'a> {
    fn parse(code: u8, data: &'a [u8], sequence: &Sequence, header: &Header) -> Result<Start<'a>> {
        let mut bits = BitReader::new(data);
        let (width, height) = sequence.whole_size();
        let size = 1 << sequence.tree_size;
        let mut row = usize::from(code);
        if sequence.height > 144 * size {
            row += (bits.take(3) as usize) << 7;
        }
        let mut column = bits.take(8) as usize;
        if width > 255 * size {
            column += (bits.take(2) as usize) << 8;
        }
        let (mut quantizer, mut has_differences) = (header.quantizer, false);
        if !header.has_fixed_quantizer {
            has_differences = !bits.flag();
            quantizer = bits.take(7) as u8;
        }
        let has_offsets = [(); 3].map(|()| sequence.has_offsets && bits.flag());
        bits.check()?;
        check_quantizer(quantizer, sequence)?;
        let (columns, rows) = (width.div_ceil(size), height.div_ceil(size));
        if row >= rows || column >= columns {
            return Err(Error::Invalid("the place of a slice"));
        }
        Ok(Start {
            tree: row * columns + column,
            bits,
            quantizer,
            has_differences,
            has_offsets,
        })
    }
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            sequence: None,
            bytes: Pictures::new(),
            words: Pictures::new(),
            last: None,
            waiting: BTreeMap::new(),
            threads,
        }
    }

    fn read_sequence(&mut self, data: &[u8], output: &mut Output) -> Result<()> {
        let mut sequence = Sequence::parse(&mut BitReader::new(data))?;
        if let Some(old) = &self.sequence {
            if (old.width, old.height, old.bits) == (sequence.width, sequence.height, sequence.bits)
            {
                // The extension may follow only once.
                (sequence.color, sequence.display_size) = (old.color, old.display_size);
            } else {
                self.finish(output);
                self.reset();
            }
        }
        self.sequence = Some(sequence);
        Ok(())
    }

    /// Decodes a picture from its header and its slices.
    fn decode_picture(
        &mut self,
        parts: &Parts,
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let sequence = self.sequence.as_ref();
        let sequence = sequence.ok_or(Error::Missing("a sequence header"))?;
        let data = unescape(parts.header);
        let header = Header::parse(&mut BitReader::new(&data), parts.code, sequence)?;
        // The numbers go on after 255.
        let mut number = i64::from(header.number);
        if let Some(last) = self.last {
            number += last & !255;
            number += if number < last { 256 } else { 0 };
        }
        self.last = Some(number);
        let time = match sequence.low_delay {
            true => number,
            false => number + i64::from(header.delay) - i64::from(sequence.delay),
        };
        let mut info = FrameInfo::new(sequence.width, sequence.height, timestamp);
        info.bit_depth = sequence.bits as u8;
        info.pixel_aspect = sequence.pixel_aspect();
        info.color = sequence.color;
        info.is_key = header.kind == PictureKind::Intra;
        info.interlaced = (!header.is_progressive).then_some(match header.top_first {
            true => FieldOrder::TopFirst,
            false => FieldOrder::BottomFirst,
        });
        info.extra_fields = match (header.repeats_field, sequence.is_progressive) {
            (false, _) => 0,
            (true, false) => 1,
            // Then these two say how many whole frames to add.
            (true, true) if header.top_first => 4,
            (true, true) => 2,
        };
        let task = Task {
            sequence,
            header: &header,
            number,
            time,
            threads: self.threads,
        };
        let (samples, result) = if sequence.bits == 8 {
            let (picture, result) = task.run(&mut self.bytes, parts, &mut info)?;
            (Samples::Bytes(picture), result)
        } else {
            let (picture, result) = task.run(&mut self.words, parts, &mut info)?;
            (Samples::Words(picture), result)
        };
        let ready = number - i64::from(sequence.delay);
        self.show(time, Frame { samples, info }, ready, output);
        result
    }

    /// Shows all frames up to a time.
    fn show(&mut self, mut time: i64, frame: Frame, ready: i64, output: &mut Output) {
        // Only damaged streams have two at the same time.
        while self.waiting.contains_key(&time) {
            time += 1;
        }
        self.waiting.insert(time, frame);
        while let Some(entry) = self.waiting.first_entry()
            && *entry.key() <= ready
        {
            let frame = entry.remove();
            self.pass_on(frame, output);
        }
    }

    fn pass_on(&mut self, mut frame: Frame, output: &mut Output) {
        if output.has_decoding_times {
            // The earliest time that is left belongs to this frame.
            for other in self.waiting.values_mut() {
                if other.info.timestamp < frame.info.timestamp {
                    std::mem::swap(&mut other.info.timestamp, &mut frame.info.timestamp);
                }
            }
        }
        output.show(frame);
    }
}

/// Decodes one picture.
struct Task<'a> {
    sequence: &'a Sequence,
    header: &'a Header,
    number: i64,
    time: i64,
    threads: usize,
}

impl Task<'_> {
    fn run<S: Sample + Send + Sync>(
        &self,
        pictures: &mut Pictures<S>,
        parts: &Parts,
        info: &mut FrameInfo,
    ) -> Result<(Arc<Picture<S>>, Result<()>)> {
        let (sequence, header) = (self.sequence, self.header);
        let (references, is_fine) = pictures.find(header, self.number)?;
        let distances: Vec<_> = references
            .iter()
            .enumerate()
            .map(|(index, reference)| {
                let distance = (self.time - reference.time) as i32;
                let is_later = header.kind == PictureKind::B && index == 0;
                Distance::new(if is_later { -distance } else { distance })
            })
            .collect();
        let scene = Scene {
            sequence,
            kind: header.kind,
            references: &references,
            distances: &distances,
            chroma_quantizers: header.settings.chroma_quantizers,
            is_filtered: [
                header.settings.luma.is_some(),
                header.settings.chroma[0].is_some(),
                header.settings.chroma[1].is_some(),
            ],
        };
        let (width, height) = sequence.whole_size();
        let gray = S::from_word(1 << (sequence.bits - 1));
        let picture = Picture::new(width, height, ChromaFormat::Yuv420, 3, gray)?;
        let mut canvas = Canvas::new(picture, sequence.tree_size);
        let result = self.decode_slices(&scene, &mut canvas, &parts.slices);
        let missing: Vec<usize> = (0..canvas.trees.len())
            .filter(|&tree| canvas.is_missing(tree, sequence.tree_size))
            .collect();
        let last = pictures.references.last().map(|(_, last)| last);
        if let Some(source) = references.first().or(last) {
            for &tree in &missing {
                canvas.copy(tree, sequence.tree_size, &source.picture);
            }
        }
        let size = 1 << (sequence.tree_size - 4);
        info.missing_macroblocks = missing.len() * size * size;
        info.is_damaged = !is_fine || !missing.is_empty();
        filter::filter(&mut canvas, &header.settings, self.threads);

        for &distance in &header.needs.removed {
            let removed = self.number - i64::from(distance);
            pictures.references.retain(|(number, _)| *number != removed);
        }
        pictures
            .references
            .retain(|(_, other)| (other.time - self.time).abs() < 128);
        let picture = Arc::new(canvas.picture);
        if header.needs.is_reference {
            if pictures.references.len() == MOST_REFERENCES {
                pictures.references.remove(0);
            }
            let reference = Reference {
                picture: Arc::clone(&picture),
                motion: canvas.motion,
                distances,
                time: self.time,
            };
            pictures.references.push((self.number, Arc::new(reference)));
            pictures
                .is_damaged
                .retain(|number| *number > self.number - 256);
            if info.is_damaged {
                pictures.is_damaged.push(self.number);
            }
        }
        Ok((picture, result))
    }

    fn decode_slices<S: Sample + Send + Sync>(
        &self,
        scene: &Scene<S>,
        canvas: &mut Canvas<S>,
        slices: &[(u8, &[u8])],
    ) -> Result<()> {
        let mut result = Ok(());
        let data: Vec<_> = slices
            .iter()
            .map(|&(code, data)| (code, unescape_slice(code, data)))
            .collect();
        let mut starts = Vec::new();
        for (code, data) in &data {
            match Start::parse(*code, data, self.sequence, self.header) {
                Ok(start) => starts.push(start),
                Err(error) => result = result.and(Err(error)),
            }
        }
        starts.sort_by_key(|start| start.tree);
        starts.dedup_by_key(|start| start.tree);
        let columns = self
            .sequence
            .whole_size()
            .0
            .div_ceil(1 << self.sequence.tree_size);
        let ends: Vec<_> = starts.iter().skip(1).map(|start| start.tree).collect();
        let ends = ends.into_iter().chain([canvas.trees.len()]);
        let mut room = Room::new();
        let mut is_complete = starts.first().is_some_and(|start| start.tree == 0);
        for (number, (start, end)) in starts.into_iter().zip(ends).enumerate() {
            let mut slice = Slice {
                scene,
                canvas: &mut *canvas,
                coder: Arithmetic::new(start.bits),
                contexts: Box::new(Contexts::new()),
                number: number as u16 + 1,
                quantizer: start.quantizer,
                has_differences: start.has_differences,
                had_difference: false,
                has_offsets: start.has_offsets,
                room,
            };
            for tree in start.tree..end {
                match slice.read_tree(tree % columns, tree / columns) {
                    Ok(true) => {}
                    Ok(false) => {
                        is_complete &= tree + 1 == end;
                        break;
                    }
                    Err(error) => {
                        slice.canvas.forget(tree, self.sequence.tree_size);
                        result = result.and(Err(error));
                        break;
                    }
                }
            }
            room = slice.room;
        }
        match is_complete {
            true => result,
            false => result.and(Err(Error::Missing("a part of a picture"))),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // Only the headers are needed, and some containers have other data here.
        self.decode(config, None, &mut Output::default())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        let mut picture: Option<Parts> = None;
        for section in sections(data) {
            if let (0..=LAST_SLICE, Some(picture)) = (section.code, &mut picture) {
                picture.slices.push((section.code, section.data));
            }
            if matches!(section.code, SEQUENCE | END | INTRA_PICTURE | INTER_PICTURE)
                && let Some(picture) = picture.take()
            {
                result = result.and(self.decode_picture(&picture, timestamp, output));
            }
            match section.code {
                SEQUENCE => result = result.and(self.read_sequence(section.data, output)),
                EXTENSION if picture.is_none() => {
                    if let Some(sequence) = &mut self.sequence {
                        sequence.extend(&mut BitReader::new(section.data));
                    }
                }
                INTRA_PICTURE | INTER_PICTURE => {
                    picture = Some(Parts {
                        code: section.code,
                        header: section.data,
                        slices: Vec::new(),
                    });
                }
                _ => {}
            }
        }
        match picture {
            Some(picture) => result.and(self.decode_picture(&picture, timestamp, output)),
            None => result,
        }
    }

    fn finish(&mut self, output: &mut Output) {
        while let Some((_, frame)) = self.waiting.pop_first() {
            self.pass_on(frame, output);
        }
    }

    fn reset(&mut self) {
        self.bytes = Pictures::new();
        self.words = Pictures::new();
        self.last = None;
        self.waiting.clear();
    }
}

/// Where the packets of a raw stream start.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    crate::avs::packet_starts(stream)
}

/// Takes out what keeps start codes away. The number of the slice counts too.
pub(crate) fn unescape_slice(code: u8, data: &[u8]) -> Cow<'_, [u8]> {
    if code != 0 || !data.starts_with(&[0, 2]) {
        return unescape(data);
    }
    let whole = [&[code], data].concat();
    Cow::Owned(unescape(&whole)[1..].to_vec())
}
