//! Dirac, and VC-2 (SMPTE ST 2042-1), which is a simple part of it. Pictures are divided into
//! bands by wavelets, and can be predicted from one or two others with blocks that overlap.

mod header;
mod motion;
mod numbers;
#[cfg(test)]
mod random;
mod residue;
mod wavelet;

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel::for_each;
use crate::picture::{Picture, Plane, Sample};

use header::Sequence;
use motion::{Motion, Reference};
use numbers::Bits;
use residue::{Data, Kind, Layout, Options};

/// The size of what each part of a stream starts with.
const HEAD: usize = 13;
/// How many pictures can be used for prediction at the same time.
const MOST_REFERENCES: usize = 8;
/// How many pictures can wait until an earlier one comes.
const MOST_WAITING: usize = 5;

const SEQUENCE: u8 = 0;
const END: u8 = 0x10;
const NOTE: u8 = 0x20;

/// A part of a stream: what it is, and what comes after its head.
struct Unit<'a> {
    start: usize,
    code: u8,
    data: &'a [u8],
}

impl Unit<'_> {
    fn is_picture(&self) -> bool {
        self.code & 8 != 0
    }
}

/// Finds the parts of a stream.
fn units(stream: &[u8]) -> impl Iterator<Item = Unit<'_>> {
    let mut at = 0;
    std::iter::from_fn(move || {
        at += stream
            .get(at..)?
            .windows(4)
            .position(|name| name == b"BBCD")?;
        let head = stream.get(at..at + HEAD)?;
        let start = at;
        let size = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
        let end = match size {
            HEAD.. => start.saturating_add(size).min(stream.len()),
            // The size can be missing.
            _ => {
                let rest = &stream[start + HEAD..];
                let next = rest.windows(4).position(|name| name == b"BBCD");
                next.map_or(stream.len(), |next| start + HEAD + next)
            }
        };
        at = end;
        Some(Unit {
            start,
            code: head[4],
            data: &stream[start + HEAD..end],
        })
    })
}

/// Splits a raw stream. Each packet has one picture, with what comes before it.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut has_picture = true;
    for unit in units(stream) {
        // The end belongs to the last picture.
        if has_picture && unit.code != END {
            starts.push(unit.start);
            has_picture = false;
        }
        has_picture |= unit.is_picture();
    }
    starts
}

/// A decoded picture, which is a field in some videos.
struct Decoded {
    samples: Samples,
    timestamp: Option<i64>,
    is_key: bool,
    is_damaged: bool,
}

pub(crate) struct Decoder {
    threads: usize,
    sequence: Option<Sequence>,
    references: Vec<Reference>,
    /// Those that come after one that is not there yet, by number.
    waiting: BTreeMap<u32, Decoded>,
    /// The number of the picture to show next.
    next: Option<u32>,
    /// The field that waits for the other one of its frame.
    field: Option<(u32, Decoded)>,
    /// Old versions of an encoder stored a bit less.
    lacks_changes: bool,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            sequence: None,
            references: Vec::new(),
            waiting: BTreeMap::new(),
            next: None,
            field: None,
            lacks_changes: false,
        }
    }

    fn read_unit(
        &mut self,
        unit: &Unit,
        timestamp: &mut Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        match unit.code {
            SEQUENCE => {
                let sequence = Some(Sequence::read(unit.data)?);
                if self.sequence != sequence {
                    self.end_sequence(output);
                    self.show_field(output);
                    self.sequence = sequence;
                }
                Ok(())
            }
            END => {
                self.end_sequence(output);
                Ok(())
            }
            NOTE => {
                if let Some(version) = unit.data.strip_prefix(b"\x01Schroedinger 1.0.") {
                    let digits = version.iter().take_while(|byte| byte.is_ascii_digit());
                    let number = digits.fold(0u32, |number, digit| {
                        number.saturating_mul(10) + u32::from(digit - b'0')
                    });
                    self.lacks_changes = number <= 7;
                }
                Ok(())
            }
            _ if unit.is_picture() => {
                let (number, decoded, result) = self.read_picture(unit, timestamp.take())?;
                self.show_in_order(number, decoded, output);
                result
            }
            _ => Ok(()),
        }
    }

    /// Everything after this starts anew. Only the second field of a frame can still come.
    fn end_sequence(&mut self, output: &mut Output) {
        while let Some((number, decoded)) = self.waiting.pop_first() {
            self.show(number, decoded, output);
        }
        self.next = None;
        self.references.clear();
    }

    /// Reads a picture, and tells its number and whether all of it is fine.
    fn read_picture(
        &mut self,
        unit: &Unit,
        timestamp: Option<i64>,
    ) -> Result<(u32, Decoded, Result<()>)> {
        let sequence = self.sequence.as_ref();
        let sequence = sequence.ok_or(Error::Missing("the header of the sequence"))?;
        let code = unit.code;
        let sources = usize::from(code & 3);
        let is_reference = code & 0xc == 0xc;
        let kind = match code & 0xf8 {
            0x08 | 0x48 => Kind::Bands,
            0x88 | 0xc8 => Kind::FixedSlices,
            0xe8 => Kind::OwnSlices,
            _ => return Err(Error::Invalid("the kind of picture")),
        };
        if sources > 2 {
            return Err(Error::Invalid("the number of pictures to predict from"));
        }
        if sources > 0 && sequence.bits > 8 {
            return Err(Error::Unsupported("prediction with more than 8 bits"));
        }
        let bits = &mut Bits::new(unit.data);
        let number = bits.take(32);
        let mut result = Ok(());
        let mut references = Vec::with_capacity(sources);
        for _ in 0..sources {
            let wanted = number.wrapping_add_signed(bits.signed());
            let nearest = self.references.iter().min_by_key(|reference| {
                let distance = reference.number.wrapping_sub(wanted) as i32;
                distance.unsigned_abs()
            });
            let nearest = nearest.ok_or(Error::Missing("a picture to predict from"))?;
            if nearest.number != wanted {
                result = Err(Error::Missing("a picture to predict from"));
            }
            references.push(nearest.clone());
        }
        if is_reference {
            let retired = number.wrapping_add_signed(bits.signed());
            if retired != number {
                let at = self.references.iter().position(|old| old.number == retired);
                at.map(|at| self.references.remove(at));
            }
        }
        let mut check = |is_fine: bool| {
            if !is_fine && result.is_ok() {
                result = Err(Error::Invalid("the coefficients or vectors"));
            }
        };
        let size = sequence.size(0);
        let mut motion = None;
        if sources > 0 {
            let chroma = sequence.chroma.shifts(1);
            let (new, is_fine) = Motion::read(bits, sources, size, chroma)?;
            motion = Some(new);
            check(is_fine);
        }
        bits.align();
        let mut residue = None;
        if sources == 0 || !bits.flag() {
            let layout = Layout::read(bits, kind, size, sequence.has_row_wavelets)?;
            let (data, is_fine) = Data::read(bits, &layout);
            check(is_fine);
            residue = Some((layout, data));
        }
        let drawing = Drawing {
            sequence,
            references,
            motion,
            residue,
            options: Options {
                is_intra: sources == 0,
                has_coder: code & 0x48 == 8,
                has_expected: sources == 0 && code & 0x28 == 8,
                lacks_changes: self.lacks_changes,
            },
        };
        let (samples, is_fine) = if sequence.bits == 8 {
            let (picture, is_fine) = drawing.draw(self.threads)?;
            (Samples::Bytes(Arc::new(picture)), is_fine)
        } else {
            let (picture, is_fine) = drawing.draw(self.threads)?;
            (Samples::Words(Arc::new(picture)), is_fine)
        };
        check(is_fine);
        if let (true, Samples::Bytes(picture)) = (is_reference, &samples) {
            if self.references.len() == MOST_REFERENCES {
                self.references.remove(0);
            }
            let reference = Reference::new(number, Arc::clone(picture));
            self.references.push(reference);
        }
        let decoded = Decoded {
            samples,
            timestamp,
            is_key: sources == 0,
            is_damaged: result.is_err(),
        };
        Ok((number, decoded, result))
    }

    /// Shows a picture after all earlier ones.
    fn show_in_order(&mut self, number: u32, decoded: Decoded, output: &mut Output) {
        let next = self.next.unwrap_or(number);
        self.next = Some(next);
        if (number.wrapping_sub(next) as i32) < 0 {
            // It is too late.
            return;
        }
        self.waiting.insert(number, decoded);
        while let Some((&number, _)) = self.waiting.first_key_value() {
            if Some(number) != self.next && self.waiting.len() <= MOST_WAITING {
                break;
            }
            if let Some((number, decoded)) = self.waiting.pop_first() {
                self.next = Some(number.wrapping_add(1));
                self.show(number, decoded, output);
            }
        }
    }

    fn show(&mut self, number: u32, decoded: Decoded, output: &mut Output) {
        let Some(sequence) = &self.sequence else {
            return;
        };
        if !sequence.has_fields {
            output.show(frame(sequence, decoded));
            return;
        }
        // The first field of a frame has an even number.
        match self.field.take() {
            Some((first, field)) if number % 2 == 1 && first == number - 1 => {
                let first = (Some(field), Some(decoded));
                output.show(woven(sequence, first));
            }
            field => {
                self.field = field;
                self.show_field(output);
                if number.is_multiple_of(2) {
                    self.field = Some((number, decoded));
                } else if let Some(sequence) = &self.sequence {
                    output.show(woven(sequence, (None, Some(decoded))));
                }
            }
        }
    }

    /// Shows a field without the other one.
    fn show_field(&mut self, output: &mut Output) {
        if let (Some((_, field)), Some(sequence)) = (self.field.take(), &self.sequence) {
            output.show(woven(sequence, (Some(field), None)));
        }
    }
}

/// Everything that a picture consists of.
struct Drawing<'a> {
    sequence: &'a Sequence,
    references: Vec<Reference>,
    motion: Option<Motion>,
    residue: Option<(Layout, Data<'a>)>,
    options: Options,
}

impl Drawing<'_> {
    /// Puts the picture together. The flag is `false` if something is wrong.
    fn draw<S: Sample + Send>(&self, threads: usize) -> Result<(Picture<S>, bool)> {
        let sequence = self.sequence;
        let (width, height) = sequence.size(0);
        let gray = S::from_word(1 << (sequence.bits - 1));
        let mut picture = Picture::new(width, height, sequence.chroma, 3, gray)?;
        let mut results = [true; 3];
        let work = picture.planes.iter_mut().zip(&mut results).enumerate();
        for_each(threads, work.collect(), |(number, (plane, is_fine))| {
            *is_fine = self.draw_plane(number, plane);
        });
        Ok((picture, results == [true; 3]))
    }

    fn draw_plane<S: Sample>(&self, number: usize, plane: &mut Plane<S>) -> bool {
        let size = (plane.width, plane.height);
        let shifts = self.sequence.chroma.shifts(number);
        let motion = self.motion.as_ref();
        let expected = motion.map(|motion| motion.predict(number, size, shifts, &self.references));
        let residue = self.residue.as_ref();
        let residue =
            residue.map(|(layout, data)| residue::decode(data, layout, number, size, self.options));
        let half = 1 << (self.sequence.bits - 1);
        let most = (1 << self.sequence.bits) - 1;
        let is_fine = residue.as_ref().is_none_or(|(_, is_fine)| *is_fine);
        for (y, row) in plane.samples.chunks_exact_mut(size.0).enumerate() {
            let from = residue.as_ref();
            let from = from.map(|(bands, _)| &bands.samples[y * bands.width..][..size.0]);
            let expected = expected.as_ref().map(|all| &all[y * size.0..][..size.0]);
            let put = |value: i32| S::from_word(value.clamp(0, most) as u16);
            let round = |value: u16| (i32::from(value) + 32) >> 6;
            match (from, expected) {
                (Some(from), Some(expected)) => {
                    for ((to, from), &expected) in row.iter_mut().zip(from).zip(expected) {
                        *to = put(from.saturating_add(round(expected)));
                    }
                }
                (Some(from), None) => {
                    for (to, from) in row.iter_mut().zip(from) {
                        *to = put(from.saturating_add(half));
                    }
                }
                (None, Some(expected)) => {
                    for (to, &expected) in row.iter_mut().zip(expected) {
                        *to = put(round(expected));
                    }
                }
                (None, None) => {}
            }
        }
        is_fine
    }
}

fn frame(sequence: &Sequence, decoded: Decoded) -> Frame {
    let mut info = FrameInfo::new(sequence.width, sequence.height, decoded.timestamp);
    info.bit_depth = sequence.bits as u8;
    info.pixel_aspect = sequence.pixel_aspect;
    info.color = sequence.color;
    info.interlaced = sequence.interlaced;
    info.is_key = decoded.is_key;
    info.is_damaged = decoded.is_damaged;
    Frame {
        samples: decoded.samples,
        info,
    }
}

/// Makes a frame of two fields. If one is missing, the other one takes its place.
fn woven(sequence: &Sequence, fields: (Option<Decoded>, Option<Decoded>)) -> Frame {
    use crate::frame::FieldOrder;

    fn weave<S: Sample>(top: &Picture<S>, bottom: &Picture<S>) -> Picture<S> {
        let planes = top.planes.iter().zip(&bottom.planes).map(|(top, bottom)| {
            let rows = top.samples.chunks_exact(top.width);
            let rows = rows.zip(bottom.samples.chunks_exact(top.width));
            Plane {
                samples: rows.flat_map(|(a, b)| a.iter().chain(b)).copied().collect(),
                width: top.width,
                height: 2 * top.height,
            }
        });
        Picture {
            chroma: top.chroma,
            planes: planes.collect(),
        }
    }

    let is_damaged = match &fields {
        (Some(first), Some(second)) => first.is_damaged || second.is_damaged,
        _ => true,
    };
    let is_key = fields.0.as_ref().is_some_and(|field| field.is_key);
    let timestamp = fields.0.as_ref().and_then(|field| field.timestamp);
    let timestamp = timestamp.or(fields.1.as_ref().and_then(|field| field.timestamp));
    let first = fields.0.as_ref().or(fields.1.as_ref());
    let second = fields.1.as_ref().or(fields.0.as_ref());
    let (mut top, mut bottom) = (first, second);
    if sequence.interlaced == Some(FieldOrder::BottomFirst) {
        std::mem::swap(&mut top, &mut bottom);
    }
    let samples = match (
        top.map(|field| &field.samples),
        bottom.map(|field| &field.samples),
    ) {
        (Some(Samples::Bytes(top)), Some(Samples::Bytes(bottom))) => {
            Samples::Bytes(Arc::new(weave(top, bottom)))
        }
        (Some(Samples::Words(top)), Some(Samples::Words(bottom))) => {
            Samples::Words(Arc::new(weave(top, bottom)))
        }
        // All pictures of a sequence are of the same kind.
        _ => unreachable!(),
    };
    frame(
        sequence,
        Decoded {
            samples,
            timestamp,
            is_key,
            is_damaged,
        },
    )
}

impl Format for Decoder {
    /// Some containers store the header of the sequence too.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        for unit in units(config).filter(|unit| unit.code == SEQUENCE) {
            self.sequence = Some(Sequence::read(unit.data)?);
        }
        Ok(())
    }

    fn decode(
        &mut self,
        data: &[u8],
        mut timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let mut result = Ok(());
        let mut has_any = data.is_empty();
        for unit in units(data) {
            has_any = true;
            result = result.and(self.read_unit(&unit, &mut timestamp, output));
        }
        match has_any {
            true => result,
            false => Err(Error::Invalid("there is no picture")),
        }
    }

    fn finish(&mut self, output: &mut Output) {
        self.end_sequence(output);
        self.show_field(output);
    }

    fn reset(&mut self) {
        self.references.clear();
        self.waiting.clear();
        self.next = None;
        self.field = None;
    }
}
