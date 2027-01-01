//! EVC (ISO/IEC 23094-1), Essential Video Coding. Only its Baseline profile.

mod arithmetic;
mod block;
mod filter;
mod intra;
mod motion;
#[cfg(test)]
mod random;
mod transform;

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::avs::residue::{read_number, read_signed};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, Sample, check_size};
use arithmetic::Arithmetic;
use block::{Canvas, Reference, Scene, TREE_SIZE};
use filter::Settings;
use motion::Place;

// Kinds of units. Everything up to the sequence header is a part of a picture.
const KEY_PICTURE: u32 = 1;
const SEQUENCE: u32 = 24;
const PICTURES: u32 = 25;

/// How many pictures are kept when the next group of pictures starts, with the new one.
const MOST_KEPT: usize = 5;
/// No picture can need more than these.
const MOST_REFERENCES: usize = 21;

/// The shapes of samples that have a number, starting with 1.
const ASPECTS: [(u32, u32); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

/// What the sequence header says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sequence {
    width: usize,
    height: usize,
    bits: u32,
    is_gray: bool,
    /// How many pictures a group has, as a power of two.
    group: u32,
    /// Only each of these pictures is kept longer.
    gap: i32,
    most_references: usize,
    /// How many samples are not shown on the left, on the right, at the top and at the bottom.
    hidden: [usize; 4],
    /// The quantizers of Cb and Cr by that of luma.
    chroma: [ChromaTable; 2],
    pixel_aspect: Option<(u32, u32)>,
    color: Color,
}

/// Quantizers of a chroma plane. The first ones are for negative numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChromaTable {
    values: Vec<i32>,
    /// How many of them are.
    negative: i32,
}

/// The largest quantizer for chroma before it is looked up.
const MOST_CHROMA: i32 = 57;

/// What larger quantizers than 29 become if the stream does not say it.
const DEFAULT_CHROMA: [u8; 28] = [
    29, 29, 30, 31, 32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 39, 39, 40, 40,
    40, 41, 41, 41,
];

impl ChromaTable {
    fn new(bits: u32) -> ChromaTable {
        let negative = 6 * (bits as i32 - 8);
        let small = (-negative..30).chain(DEFAULT_CHROMA.map(i32::from));
        ChromaTable {
            values: small.collect(),
            negative,
        }
    }

    /// Reads points, and draws lines between them.
    fn read(bits: &mut BitReader, depth: u32, starts_at_16: bool) -> Result<ChromaTable> {
        let error = Error::Invalid("the quantizers for chroma");
        let negative = 6 * (depth as i32 - 8);
        let count = read_number(bits)? + 1;
        let start = if starts_at_16 { 16 } else { -negative };
        let (mut input, mut output) = (start - 1, start - 1);
        let mut values: Vec<i32> = Vec::new();
        for number in 0..count {
            let step = bits.take(6) as i32 + 1;
            let rise = step + read_signed(bits)?;
            let next = (input + step, output + rise);
            let range = -negative..=MOST_CHROMA;
            if !range.contains(&next.0) || !range.contains(&next.1) {
                return Err(error);
            }
            if number == 0 {
                let down = (-negative..next.0).rev();
                values.extend(down.map(|value| (next.1 - next.0 + value).max(-negative)));
                values.reverse();
                values.push(next.1);
            } else {
                // Falling lines are rounded up, so they can miss their point.
                let last = values[values.len() - 1];
                let line = (1..=step).map(|i| last + (rise * i + (step >> 1)) / step);
                values.extend(line);
            }
            (input, output) = next;
        }
        let last = values[values.len() - 1];
        let up = (input + 1)..=MOST_CHROMA;
        values.extend(up.map(|value| (last - input + value).min(MOST_CHROMA)));
        Ok(ChromaTable { values, negative })
    }

    /// The same by the quantizer of luma, for a picture that adds something to it.
    fn by_luma(&self, more: i32) -> Vec<i32> {
        let place = |quantizer: i32| (quantizer + more).clamp(-self.negative, MOST_CHROMA);
        let value = |quantizer| self.values[(place(quantizer) + self.negative) as usize];
        (0..52).map(value).collect()
    }
}

impl Sequence {
    /// Returns also its number.
    fn parse(bits: &mut BitReader) -> Result<(u32, Sequence)> {
        let number = read_number(bits)?;
        let profile = bits.take(8);
        // The level, and which tools there are.
        bits.skip(8 + 32 + 32);
        if profile != 0 && profile != 2 {
            return Err(Error::Unsupported("EVC with the Main profile"));
        }
        let chroma = read_number(bits)?;
        let (width, height) = (read_number(bits)? as usize, read_number(bits)? as usize);
        let (depth, chroma_depth) = (read_number(bits)?, read_number(bits)?);
        bits.check()?;
        check_size(width, height)?;
        if chroma > 1 {
            return Err(Error::Unsupported("EVC with more than 4:2:0"));
        }
        if depth > 8 {
            return Err(Error::Invalid("the number of bits"));
        }
        if depth != chroma_depth && chroma != 0 {
            return Err(Error::Unsupported("EVC with other bits for chroma"));
        }
        if width % 4 != 0 || height % 4 != 0 {
            return Err(Error::Invalid("the size of the picture"));
        }
        if bits.take(13) != 0 {
            return Err(Error::Invalid("the Baseline profile with other tools"));
        }
        let group = read_number(bits)?;
        let gap = if group == 0 { read_number(bits)? } else { 0 };
        if group > 5 || gap > 5 {
            return Err(Error::Invalid("the size of the groups of pictures"));
        }
        let most_references = read_number(bits)? as usize;
        let mut hidden = [0; 4];
        if bits.flag() {
            let unit = if chroma == 0 { 1 } else { 2 };
            for hidden in &mut hidden {
                *hidden = unit * read_number(bits)? as usize;
            }
            if hidden[0] + hidden[1] >= width || hidden[2] + hidden[3] >= height {
                return Err(Error::Invalid("the size of the picture"));
            }
        }
        let depth = 8 + depth;
        let mut tables = [0, 1].map(|_| ChromaTable::new(depth));
        if chroma != 0 && bits.flag() {
            let (is_same, starts_at_16) = (bits.flag(), bits.flag());
            tables[0] = ChromaTable::read(bits, depth, starts_at_16)?;
            tables[1] = match is_same {
                true => tables[0].clone(),
                false => ChromaTable::read(bits, depth, starts_at_16)?,
            };
        }
        let mut sequence = Sequence {
            width,
            height,
            bits: depth,
            is_gray: chroma == 0,
            group,
            gap: 1 << gap,
            most_references,
            hidden,
            chroma: tables,
            pixel_aspect: None,
            color: Color::default(),
        };
        if bits.flag() {
            sequence.read_display(bits);
        }
        bits.check()?;
        Ok((number, sequence))
    }

    /// Reads how to show the video.
    fn read_display(&mut self, bits: &mut BitReader) {
        if bits.flag() {
            self.pixel_aspect = match bits.take(8) {
                255 => Some((bits.take(16), bits.take(16))),
                code => ASPECTS.get((code as usize).wrapping_sub(1)).copied(),
            };
        }
        if bits.flag() {
            bits.skip(1);
        }
        if bits.flag() {
            bits.skip(3);
            self.color.full_range = Some(bits.flag());
            if bits.flag() {
                let [primaries, transfer, matrix] = [0; 3].map(|_| bits.take(8) as u8);
                (self.color.primaries, self.color.transfer) = (primaries, transfer);
                self.color.matrix = matrix;
            }
        }
    }
}

/// What the header for some pictures says.
#[derive(Debug, Clone)]
struct PictureSettings {
    sequence: u32,
    is_separate: bool,
    has_changes: bool,
}

impl PictureSettings {
    /// Returns also its number.
    fn parse(bits: &mut BitReader) -> Result<(u32, PictureSettings)> {
        let (number, sequence) = (read_number(bits)?, read_number(bits)?);
        // How many pictures both lists have, which is not used without lists in the stream.
        for _ in 0..3 {
            read_number(bits)?;
        }
        bits.skip(1);
        if !bits.flag() {
            return Err(Error::Unsupported("EVC with tiles"));
        }
        read_number(bits)?;
        bits.skip(3);
        let settings = PictureSettings {
            sequence,
            is_separate: bits.flag(),
            has_changes: bits.flag(),
        };
        bits.check()?;
        Ok((number, settings))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PictureKind {
    B,
    P,
    Intra,
}

/// The header of a picture.
#[derive(Debug, Clone)]
struct Header {
    kind: PictureKind,
    has_filter: bool,
    quantizer: i32,
    /// What is added to it for Cb and Cr.
    chroma: [i32; 2],
}

impl Header {
    fn parse(bits: &mut BitReader, is_key: bool) -> Result<Header> {
        let kind = match read_number(bits)? {
            0 => PictureKind::B,
            1 => PictureKind::P,
            2 => PictureKind::Intra,
            _ => return Err(Error::Invalid("the kind of a picture")),
        };
        if is_key {
            // Whether earlier pictures are not shown.
            bits.skip(1);
        }
        if kind != PictureKind::Intra && bits.flag() {
            for _ in 0..if kind == PictureKind::B { 2 } else { 1 } {
                read_number(bits)?;
            }
        }
        let header = Header {
            kind,
            has_filter: bits.flag(),
            quantizer: bits.take(6) as i32,
            chroma: [read_signed(bits)?, read_signed(bits)?],
        };
        bits.check()?;
        bits.align();
        match header.quantizer {
            0..52 => Ok(header),
            _ => Err(Error::Invalid("a quantizer")),
        }
    }
}

/// A picture that can be used, with its layer in the group.
#[derive(Clone)]
struct Kept<S> {
    layer: u32,
    reference: Arc<Reference<S>>,
}

/// The pictures for one kind of samples, in the order of the stream.
#[derive(Clone)]
struct Pictures<S>(Vec<Kept<S>>);

/// The references of one picture, for both lists.
type References<S> = [Vec<Arc<Reference<S>>>; 2];

impl<S> Pictures<S> {
    /// Finds the pictures that a picture can use.
    fn find(&self, kind: PictureKind, now: &Moment, most: usize) -> Result<References<S>> {
        if kind == PictureKind::Intra {
            return Ok([Vec::new(), Vec::new()]);
        }
        let mut kept: Vec<&Kept<S>> = self.0.iter().collect();
        kept.sort_by_key(|kept| -kept.reference.time);
        let is_earlier = |kept: &&&Kept<S>| kept.reference.time < now.time;
        // Nothing from before the last intra picture is used after it.
        let is_near =
            |kept: &&&Kept<S>| now.time < now.last_intra || kept.reference.time >= now.last_intra;
        let mut lists: [Vec<&Kept<S>>; 2] = Default::default();
        if kind == PictureKind::P {
            let earlier = kept.iter().filter(is_earlier);
            lists[0] = match now.layer {
                0 => earlier.filter(is_near).copied().collect(),
                1 => earlier.filter(|kept| kept.layer <= 1).copied().collect(),
                _ => {
                    let mut is_first = true;
                    let first = |kept: &&&Kept<S>| std::mem::take(&mut is_first) || kept.layer <= 1;
                    earlier.filter(first).copied().collect()
                }
            };
        } else {
            let near = || kept.iter().filter(is_near).copied();
            let earlier: Vec<_> = near()
                .filter(|kept| kept.reference.time < now.time)
                .collect();
            let later: Vec<_> = near()
                .filter(|kept| kept.reference.time > now.time)
                .collect();
            for (list, parts) in lists.iter_mut().zip([false, true]) {
                for is_later in [parts, !parts] {
                    // Each one is from a lower layer than the one before.
                    let mut layer = now.layer.saturating_sub(1);
                    let others: Vec<&Kept<S>> = match is_later {
                        true => later.iter().rev().copied().collect(),
                        false => earlier.clone(),
                    };
                    for kept in others {
                        if list.len() < most && kept.layer <= layer {
                            layer = kept.layer.saturating_sub(1);
                            list.push(kept);
                        }
                    }
                }
            }
        }
        let count = if kind == PictureKind::B { 2 } else { 1 };
        if lists[..count].iter().any(|list| list.is_empty()) || most == 0 {
            return Err(Error::Missing("a picture to predict from"));
        }
        Ok(lists.map(|list| {
            let list = list.iter().take(most);
            list.map(|kept| Arc::clone(&kept.reference)).collect()
        }))
    }

    /// Forgets pictures that are not needed any more when a new group starts.
    fn clean(&mut self, gap: i32) {
        let mut index = 0;
        self.0.retain(|kept| {
            let is_kept = kept.layer == 0 && (index == 0 || kept.reference.time % gap == 0);
            index += usize::from(is_kept);
            is_kept
        });
        let more = (self.0.len() + 1).saturating_sub(MOST_KEPT);
        self.0.drain(..more);
    }

    fn keep(&mut self, layer: u32, reference: Arc<Reference<S>>) {
        if self.0.len() == MOST_REFERENCES {
            self.0.remove(0);
        }
        self.0.push(Kept { layer, reference });
    }
}

/// The place of a picture in time.
#[derive(Debug, Clone, Copy, Default)]
struct Moment {
    time: i32,
    layer: u32,
    /// The time of the last picture of the lowest layer.
    last: i32,
    /// The place in the group, as far as it is known.
    place: Option<i32>,
    last_intra: i32,
}

impl Moment {
    /// Goes on with the next picture.
    fn next(&mut self, layer: u32, group: u32) -> Result<()> {
        if layer > group {
            return Err(Error::Invalid("the layer of a picture"));
        }
        self.layer = layer;
        let count = 1 << group;
        if layer == 0 {
            self.last += count;
            (self.time, self.place) = (self.last, Some(0));
            return Ok(());
        }
        let mut place = self.place.map_or(0, |place| (place + 1) % count);
        if place == 0 {
            self.last += count;
        }
        while place == 0 || place.ilog2() + 1 != layer {
            place = (place + 1) % count;
        }
        self.place = Some(place);
        self.time = self.last + (((2 * place + 1) << (group - layer)) - 2 * count);
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Decoder {
    /// By their numbers.
    sequences: BTreeMap<u32, Sequence>,
    settings: BTreeMap<u32, PictureSettings>,
    /// The one of the last picture.
    sequence: Option<Sequence>,
    bytes: Pictures<u8>,
    words: Pictures<u16>,
    now: Option<Moment>,
    /// If the video did not start with a key picture, when its first picture is shown.
    start: Option<i32>,
    /// Frames that are not shown yet, by their place in time.
    waiting: BTreeMap<i32, Frame>,
    /// The time of the next frame.
    next: i32,
    /// How many bytes the size of a unit has.
    size_bytes: usize,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            sequences: BTreeMap::new(),
            settings: BTreeMap::new(),
            sequence: None,
            bytes: Pictures(Vec::new()),
            words: Pictures(Vec::new()),
            now: None,
            start: None,
            waiting: BTreeMap::new(),
            next: 0,
            size_bytes: 4,
        }
    }

    fn decode_unit(
        &mut self,
        unit: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let mut bits = BitReader::new(unit);
        let (is_bad, kind) = (bits.flag(), bits.take(6));
        let layer = bits.take(3);
        // Nothing is known about units with extensions.
        if is_bad || kind == 0 || bits.take(6) != 0 {
            return Err(Error::Invalid("the header of a unit"));
        }
        match kind - 1 {
            SEQUENCE => {
                let (number, sequence) = Sequence::parse(&mut bits)?;
                self.sequences.insert(number, sequence);
                Ok(())
            }
            PICTURES => {
                let (number, settings) = PictureSettings::parse(&mut bits)?;
                self.settings.insert(number, settings);
                Ok(())
            }
            kind @ 0..=KEY_PICTURE => {
                let is_key = kind == KEY_PICTURE;
                self.decode_picture(bits, is_key, layer, timestamp, output)
            }
            _ => Ok(()),
        }
    }

    fn decode_picture(
        &mut self,
        mut bits: BitReader,
        is_key: bool,
        layer: u32,
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let settings = self.settings.get(&read_number(&mut bits)?);
        let settings = settings.ok_or(Error::Missing("a picture header"))?.clone();
        let sequence = self.sequences.get(&settings.sequence);
        let sequence = sequence.ok_or(Error::Missing("a sequence header"))?.clone();
        let size = |sequence: &Sequence| {
            let Sequence {
                width,
                height,
                bits,
                ..
            } = *sequence;
            (width, height, bits, sequence.is_gray)
        };
        if self.sequence.as_ref().map(size) != Some(size(&sequence)) {
            self.finish(output);
            self.reset();
        }
        let header = Header::parse(&mut bits, is_key)?;
        self.sequence = Some(sequence.clone());
        let is_intra = header.kind == PictureKind::Intra;
        if is_key {
            // Everything before it is shown first.
            self.finish(output);
            self.now = Some(Moment::default());
            self.start = None;
            self.next = 0;
            self.bytes.0.clear();
            self.words.0.clear();
        } else {
            let is_start = self.now.is_none();
            if is_start && !is_intra {
                return Err(Error::Missing("a picture to predict from"));
            }
            let now = self.now.get_or_insert_default();
            now.next(layer, sequence.group)?;
            if is_start && is_intra {
                self.start = Some(now.time);
                self.next = now.time;
            } else if self.start.is_some_and(|start| now.time < start) && !is_intra {
                // It would need pictures from before the start.
                return Ok(());
            }
        }
        let now = self.now.get_or_insert_default();
        if is_intra {
            now.last_intra = now.time;
        }
        let now = *now;
        let mut info = FrameInfo::new(
            sequence.width - sequence.hidden[0] - sequence.hidden[1],
            sequence.height - sequence.hidden[2] - sequence.hidden[3],
            timestamp,
        );
        info.bit_depth = sequence.bits as u8;
        info.pixel_aspect = sequence.pixel_aspect;
        info.color = sequence.color;
        info.is_key = is_intra;
        let task = Task {
            sequence: &sequence,
            settings: &settings,
            header: &header,
            now: &now,
            is_start: is_key || self.start == Some(now.time),
        };
        let (samples, result) = if sequence.bits == 8 {
            let (picture, result) = task.run(&mut self.bytes, bits, &mut info)?;
            (Samples::Bytes(crop(picture, &sequence.hidden)), result)
        } else {
            let (picture, result) = task.run(&mut self.words, bits, &mut info)?;
            (Samples::Words(crop(picture, &sequence.hidden)), result)
        };
        self.show(
            now.time,
            Frame { samples, info },
            1 << sequence.group,
            output,
        );
        result
    }

    /// Shows all frames that are complete up to their time. `most` is how many can wait.
    fn show(&mut self, mut time: i32, frame: Frame, most: usize, output: &mut Output) {
        // Only damaged streams have two at the same time.
        while self.waiting.contains_key(&time) {
            time += 1;
        }
        self.waiting.insert(time, frame);
        while let Some((&time, _)) = self.waiting.first_key_value()
            && (time <= self.next || self.waiting.len() > most)
        {
            self.next = time + 1;
            self.pass_on(output);
        }
    }

    /// Shows the frame that waits for the earliest time.
    fn pass_on(&mut self, output: &mut Output) {
        let Some((_, mut frame)) = self.waiting.pop_first() else {
            return;
        };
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

/// Leaves out what is hidden on the left and at the top.
fn crop<S: Sample>(picture: Arc<Picture<S>>, hidden: &[usize; 4]) -> Arc<Picture<S>> {
    let &[left, _, top, _] = hidden;
    if (left, top) == (0, 0) {
        return picture;
    }
    let crop = |(number, plane): (usize, &Plane<S>)| {
        let shift = usize::from(number > 0);
        let (left, top) = (left >> shift, top >> shift);
        let rows = plane.samples.chunks_exact(plane.width).skip(top);
        Plane {
            samples: rows.flat_map(|row| &row[left..]).copied().collect(),
            width: plane.width - left,
            height: plane.height - top,
        }
    };
    Arc::new(Picture {
        chroma: picture.chroma,
        planes: picture.planes.iter().enumerate().map(crop).collect(),
    })
}

/// Decodes one picture.
struct Task<'a> {
    sequence: &'a Sequence,
    settings: &'a PictureSettings,
    header: &'a Header,
    now: &'a Moment,
    /// Whether no earlier pictures are used from here on.
    is_start: bool,
}

impl Task<'_> {
    fn run<S: Sample + Send + Sync>(
        &self,
        pictures: &mut Pictures<S>,
        bits: BitReader,
        info: &mut FrameInfo,
    ) -> Result<(Arc<Picture<S>>, Result<()>)> {
        let Task {
            sequence,
            header,
            now,
            ..
        } = *self;
        let references = pictures.find(header.kind, now, sequence.most_references)?;
        let chroma = [0, 1].map(|i| sequence.chroma[i].by_luma(header.chroma[i]));
        let chroma = [&*chroma[0], &*chroma[1]];
        let scene = Scene {
            references: [&references[0], &references[1]],
            time: now.time,
            size: (sequence.width, sequence.height),
            bits: sequence.bits,
            is_separate: self.settings.is_separate,
            has_changes: self.settings.has_changes,
            chroma,
        };
        let gray = S::from_word(1 << (sequence.bits - 1));
        let (planes, format) = match sequence.is_gray {
            true => (1, ChromaFormat::Gray),
            false => (3, ChromaFormat::Yuv420),
        };
        let (width, height) = scene.size;
        let picture = Picture::new(width, height, format, planes, gray)?;
        let mut canvas = Canvas::new(picture);
        let mut places = (0..height).step_by(TREE_SIZE).flat_map(|y| {
            let places = (0..width).step_by(TREE_SIZE);
            places.map(move |x| (x, y))
        });
        let coder = Arithmetic::new(bits);
        let mut decoder = block::Decoder::new(&scene, &mut canvas, coder, header.quantizer);
        #[cfg(test)]
        random::hand_over(&mut decoder.coder);
        let mut result = Ok(());
        let mut first_missing = None;
        for (x, y) in &mut places {
            result = decoder.tree(x, y, TREE_SIZE);
            if result.is_err() {
                first_missing = Some((x, y));
                break;
            }
        }
        if result.is_ok() && !decoder.coder.end() {
            result = Err(Error::Invalid("the end of a picture"));
        }
        #[cfg(test)]
        random::take_back(&mut decoder.coder);
        let mut missing = 0;
        let last = pictures.0.last().map(|kept| &kept.reference);
        let source = references[0].first().or(last);
        for (x, y) in first_missing.into_iter().chain(places) {
            missing += 1;
            let size = TREE_SIZE;
            for row in y / 4..((y + size) / 4).min(height / 4) {
                let row = &mut canvas.units[row * width / 4..][..width / 4];
                row[x / 4..((x + size) / 4).min(width / 4)].fill(block::UNIT);
            }
            if let Some(source) = source {
                canvas.replace(Place { x, y, size }, &source.picture);
            }
        }
        info.missing_macroblocks = missing * (TREE_SIZE / 16).pow(2);
        info.is_damaged = missing > 0 || result.is_err();
        if header.has_filter {
            let settings = Settings {
                chroma,
                bits: sequence.bits,
            };
            filter::filter(&mut canvas, &settings);
        }
        let picture = Arc::new(canvas.picture);
        if self.is_start {
            pictures.0.clear();
        } else if now.layer == 0 {
            pictures.clean(sequence.gap);
        }
        // The highest layer is not used by others.
        if now.layer == 0 || now.layer < sequence.group {
            let reference = Reference {
                picture: Arc::clone(&picture),
                vectors: canvas.units.iter().map(|unit| unit.vectors[0]).collect(),
                time: now.time,
                first_time: references[0].first().map_or(now.time, |first| first.time),
            };
            pictures.keep(now.layer, Arc::new(reference));
        }
        Ok((picture, result))
    }
}

/// Goes through units that start with their size. What is left at the end does not fit.
fn units(mut data: &[u8], size_bytes: usize) -> impl Iterator<Item = Result<&[u8]>> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut data);
        let Some((size, rest)) = rest.split_at_checked(size_bytes) else {
            return Some(Err(Error::UnexpectedEnd));
        };
        let size = size
            .iter()
            .fold(0, |size, byte| size << 8 | usize::from(*byte));
        let Some((unit, rest)) = rest.split_at_checked(size) else {
            return Some(Err(Error::UnexpectedEnd));
        };
        data = rest;
        Some(Ok(unit))
    })
}

impl Format for Decoder {
    /// Takes the headers as they are in MP4 files.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let error = Error::Invalid("the configuration");
        let (Some(sizes), Some(arrays)) = (config.get(16), config.get(18..)) else {
            return Err(error);
        };
        self.size_bytes = usize::from(sizes & 3) + 1;
        let mut bits = BitReader::new(arrays);
        for _ in 0..config[17] {
            bits.skip(8);
            for _ in 0..bits.take(16) {
                let size = bits.take(16) as usize;
                let unit = arrays.get(bits.position() / 8..).unwrap_or(&[]);
                let unit = unit.get(..size).ok_or(Error::UnexpectedEnd)?;
                self.decode_unit(unit, None, &mut Output::default())?;
                bits.skip(8 * size as u32);
            }
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        for unit in units(data, self.size_bytes) {
            result = result.and(unit.and_then(|unit| self.decode_unit(unit, timestamp, output)));
        }
        result
    }

    fn finish(&mut self, output: &mut Output) {
        while !self.waiting.is_empty() {
            self.pass_on(output);
        }
    }

    fn reset(&mut self) {
        self.bytes.0.clear();
        self.words.0.clear();
        self.now = None;
        self.start = None;
        self.next = 0;
        self.waiting.clear();
    }
}

/// Where the packets of a raw stream start, which has sizes of four bytes.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let (mut at, mut is_new) = (0, true);
    for unit in units(stream, 4).map_while(Result::ok) {
        if is_new {
            starts.push(at);
        }
        // A packet ends with its picture.
        let kind = unit.first().map_or(0, |byte| u32::from(byte >> 1 & 63));
        is_new = (1..=SEQUENCE).contains(&kind);
        at += 4 + unit.len();
    }
    starts
}
