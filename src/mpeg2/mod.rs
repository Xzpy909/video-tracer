//! MPEG-2 video (ITU-T H.262, ISO/IEC 13818-2), and MPEG-1 video (ISO/IEC
//! 11172-2), which is nearly a part of it.
//!
//! Table and figure numbers in the source refer to H.262.

mod headers;
#[cfg(test)]
mod random;
mod slice;
pub(crate) mod tables;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::codec::starts_before_pictures;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::Picture;
use crate::startcode::{Section, sections};

use headers::{Kind, Matrices, PictureHeader, Sequence, Structure};
use slice::{Band, Context};
pub(crate) use slice::{CODES, read_dc};

const PICTURE: u8 = 0;
const FIRST_SLICE: u8 = 1;
const LAST_SLICE: u8 = 0xaf;
const USER_DATA: u8 = 0xb2;
const SEQUENCE: u8 = 0xb3;
const EXTENSION: u8 = 0xb5;
const GROUP: u8 = 0xb8;

/// Where each packet of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let is_header = |code| matches!(code, SEQUENCE | GROUP);
    starts_before_pictures(stream, is_header, |code| code == PICTURE)
}

/// Finds the precision of the first coefficients in what TMPGEnc writes into MPEG-1 streams.
/// The standard only has that in MPEG-2. After a mark, there is a name, eight digits for the
/// length of the value, and then the value in as many digits.
fn dc_precision(user_data: &[u8]) -> Option<u32> {
    let after = |data: &[u8], name: &[u8]| {
        let at = data.windows(name.len()).position(|part| part == name)?;
        Some(at + name.len())
    };
    let data = &user_data[after(user_data, b"TMPGEXS\0")?..];
    let data = &data[after(data, b"IDCPREC\0")?..];
    let digits = std::str::from_utf8(data.get(8..16)?).ok()?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    (value < 4).then_some(value)
}

/// A frame that later ones can be predicted from.
#[derive(Clone)]
struct Reference {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

/// A frame of which only one field was decoded so far.
struct Unfinished {
    picture: Picture<u8>,
    info: FrameInfo,
    kind: Kind,
    /// The field that is there.
    parity: usize,
}

pub(crate) struct Decoder {
    threads: usize,
    sequence: Option<Sequence>,
    matrices: Option<Matrices>,
    /// The two last frames that others can be predicted from, the older one
    /// first.
    references: [Option<Reference>; 2],
    unfinished: Option<Unfinished>,
    /// Whether B frames without an earlier frame can be decoded, because they
    /// do not use it.
    is_group_closed: bool,
    /// Whether there was a sequence header right before the picture.
    is_at_start: bool,
    /// The precision of the first coefficients in MPEG-1, which some encoders raise.
    mpeg1_dc_precision: u32,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            sequence: None,
            matrices: None,
            references: [None, None],
            unfinished: None,
            is_group_closed: false,
            is_at_start: false,
            mpeg1_dc_precision: 0,
        }
    }

    /// Reads any header but that of a picture.
    fn read_header(&mut self, section: &Section) -> Result<()> {
        let bits = &mut BitReader::new(section.data);
        match section.code {
            SEQUENCE => {
                let (sequence, matrices) = Sequence::parse(bits)?;
                self.sequence = Some(sequence);
                self.matrices = Some(matrices);
                self.is_at_start = true;
            }
            GROUP => {
                bits.skip(25);
                self.is_group_closed = bits.flag();
            }
            EXTENSION => match (bits.take(4), &mut self.sequence, &mut self.matrices) {
                (1, Some(sequence), _) => sequence.extend(bits)?,
                (2, Some(sequence), _) => sequence.extend_display(bits)?,
                (3, _, Some(matrices)) => matrices.update(bits)?,
                (5 | 9 | 10, ..) => return Err(Error::Unsupported("scalable video")),
                _ => {}
            },
            USER_DATA => {
                if let Some(precision) = dc_precision(section.data) {
                    self.mpeg1_dc_precision = precision;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn decode_picture(
        &mut self,
        header: &PictureHeader,
        slices: &[(u8, &[u8])],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let no_sequence = Error::Missing("a sequence header");
        let sequence = self.sequence.clone().ok_or(no_sequence)?;
        let matrices = self.matrices.clone().ok_or(no_sequence)?;
        sequence.check()?;
        if !header.has_extension && !sequence.is_mpeg1 {
            return Err(Error::Invalid("a picture has no picture_coding_extension"));
        }
        let (columns, rows) = (sequence.columns(), sequence.rows());
        let is_at_start = std::mem::take(&mut self.is_at_start);

        // The second field of a frame goes together with the first one.
        let first = match header.structure {
            Structure::Field(parity) => self.unfinished.take_if(|first| {
                first.parity != parity && (first.kind == Kind::B) == (header.kind == Kind::B)
            }),
            Structure::Frame => None,
        };
        self.finish_field(output);
        // Frames of another size cannot be used.
        let fits = |picture: &Picture<u8>| {
            picture.planes[0].width == 16 * columns
                && picture.planes[0].height == 16 * rows
                && picture.chroma == sequence.chroma
        };
        let first = first.filter(|first| fits(&first.picture));
        for reference in &mut self.references {
            reference.take_if(|reference| !fits(&reference.picture));
        }
        let mut references = self.references.clone();
        if header.kind != Kind::B {
            // The newer one is the only one.
            references.swap(0, 1);
            references[1] = None;
        }
        let new_picture = |value| Picture::new(16 * columns, 16 * rows, sequence.chroma, 3, value);
        let is_second = first.is_some();
        let mut is_damaged = false;
        match (header.kind, &mut references) {
            (Kind::I, _) => {}
            (Kind::P, [None, _]) if is_second => {}
            (Kind::P, [before @ None, _]) if is_at_start => {
                // Some streams have no I pictures. Each picture has a few
                // macroblocks that do not depend on others instead.
                let picture = Arc::new(new_picture(128)?);
                is_damaged = true;
                *before = Some(Reference {
                    picture,
                    is_damaged,
                });
            }
            (Kind::B, [None, Some(_)]) if self.is_group_closed => {}
            (Kind::P, [None, _]) | (Kind::B, [None, _] | [_, None]) => {
                return Err(Error::Missing("a frame to predict from"));
            }
            _ => {}
        }
        if header.kind != Kind::I {
            is_damaged |= references.iter().flatten().any(|r| r.is_damaged);
        }

        let (mut picture, mut info, first_field) = match first {
            Some(first) => {
                // P fields can be predicted from the first field.
                let copy = (header.kind == Kind::P).then(|| first.picture.clone());
                (first.picture, first.info, copy)
            }
            None => {
                let mut info = FrameInfo::new(sequence.width, sequence.height, timestamp);
                info.pixel_aspect = sequence.pixel_aspect();
                info.color = sequence.color;
                info.is_key = header.kind == Kind::I;
                let top_first = match header.structure {
                    Structure::Frame => header.top_field_first,
                    Structure::Field(parity) => parity == 0,
                };
                info.interlaced = (!header.is_progressive).then_some(match top_first {
                    true => FieldOrder::TopFirst,
                    false => FieldOrder::BottomFirst,
                });
                info.extra_fields = match (header.repeat_first_field, sequence.is_progressive) {
                    (false, _) => 0,
                    (true, false) => 1,
                    // Then these two say how many whole frames to add.
                    (true, true) if header.top_field_first => 4,
                    (true, true) => 2,
                };
                (new_picture(128)?, info, None)
            }
        };

        let context = Context {
            sequence: &sequence,
            header,
            matrices: &matrices,
            references: references
                .each_ref()
                .map(|r| r.as_ref().map(|r| &*r.picture)),
            first_field: first_field.as_ref(),
        };
        let (missing, error) = self.decode_slices(&context, &mut picture, slices);
        info.missing_macroblocks += missing;
        info.is_damaged |= is_damaged || missing > 0;

        match header.structure {
            Structure::Field(parity) if !is_second => {
                self.unfinished = Some(Unfinished {
                    picture,
                    info,
                    kind: header.kind,
                    parity,
                });
            }
            _ => self.finish_frame(picture, info, header.kind, output),
        }
        error.map_or(Ok(()), Err)
    }

    /// Returns how many macroblocks are missing, and the first error.
    fn decode_slices(
        &self,
        context: &Context,
        picture: &mut Picture<u8>,
        slices: &[(u8, &[u8])],
    ) -> (usize, Option<Error>) {
        let sequence = context.sequence;
        let (columns, mut rows) = (sequence.columns(), sequence.rows());
        let mut lines = 16;
        let mut first_line = 0;
        if let Structure::Field(parity) = context.header.structure {
            rows /= 2;
            lines *= 2;
            first_line = parity;
        }
        // In MPEG-1, slices can go over several rows.
        let rows_per_band = if sequence.is_mpeg1 { rows.max(1) } else { 1 };
        let mut chunks: Vec<_> = picture
            .planes
            .iter_mut()
            .enumerate()
            .map(|(index, plane)| {
                let (_, shift) = sequence.chroma.shifts(index);
                let size = (lines >> shift) * rows_per_band * plane.width;
                let start = first_line * plane.width;
                plane
                    .samples
                    .chunks_mut(size)
                    .map(move |chunk| &mut chunk[start..])
            })
            .collect();
        let mut bands: Vec<Band> = (0..rows)
            .step_by(rows_per_band)
            .map(|first_row| Band {
                planes: std::array::from_fn(|plane| chunks[plane].next().unwrap_or_default()),
                first_row,
                is_done: vec![false; columns * rows_per_band],
                slices: Vec::new(),
                error: None,
            })
            .collect();
        let mut error = None;
        for &(code, data) in slices {
            let mut row = usize::from(code - FIRST_SLICE);
            let mut band = row / rows_per_band;
            if !sequence.is_mpeg1 && sequence.height > 2800 {
                // The slice has the rest of its row number.
                band += usize::from(data.first().map_or(0, |byte| byte >> 5)) << 7;
            }
            if sequence.is_mpeg1 {
                row = row.min(rows);
            }
            match bands.get_mut(band) {
                Some(band) => band.slices.push((row, data)),
                None => error = Some(Error::Invalid("a slice is outside of the picture")),
            }
        }
        // Threads take longer to start than small pictures to decode.
        let threads = if columns * rows < 400 {
            1
        } else {
            self.threads
        };
        parallel::for_each(threads, bands.iter_mut().collect(), |band| {
            context.decode_band(band);
        });
        let missing = bands.iter().flat_map(|band| &band.is_done);
        let missing = missing.filter(|&&is_done| !is_done).count();
        (missing, bands.iter().find_map(|band| band.error).or(error))
    }

    fn finish_frame(
        &mut self,
        picture: Picture<u8>,
        info: FrameInfo,
        kind: Kind,
        output: &mut Output,
    ) {
        let picture = Arc::new(picture);
        let is_damaged = info.is_damaged;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        if kind == Kind::B {
            return output.show(frame);
        }
        let reference = Reference {
            picture,
            is_damaged,
        };
        self.references.swap(0, 1);
        self.references[1] = Some(reference);
        match self
            .sequence
            .as_ref()
            .is_some_and(|sequence| sequence.low_delay)
        {
            true => output.show(frame),
            false => output.show_later(frame),
        }
    }

    /// If a frame has only one field, shows its lines twice.
    fn finish_field(&mut self, output: &mut Output) {
        let Some(mut first) = self.unfinished.take() else {
            return;
        };
        for plane in &mut first.picture.planes {
            for pair in plane.samples.chunks_exact_mut(2 * plane.width) {
                let (top, bottom) = pair.split_at_mut(plane.width);
                match first.parity {
                    0 => bottom.copy_from_slice(top),
                    _ => top.copy_from_slice(bottom),
                }
            }
        }
        first.info.missing_macroblocks += first.picture.planes[0].samples.len() / 512;
        first.info.is_damaged = true;
        self.finish_frame(first.picture, first.info, first.kind, output);
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        for section in sections(config) {
            self.read_header(&section)?;
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        let mut picture: Option<PictureHeader> = None;
        let mut slices = Vec::new();
        for section in sections(data) {
            let mut bits = BitReader::new(section.data);
            if matches!(section.code, FIRST_SLICE..=LAST_SLICE) {
                slices.push((section.code, section.data));
                continue;
            }
            if !slices.is_empty() {
                if let Some(header) = picture.take() {
                    let decoded = self.decode_picture(&header, &slices, timestamp, output);
                    result = result.and(decoded);
                }
                slices.clear();
            }
            let read = match (section.code, &mut picture) {
                (PICTURE, _) => {
                    let header = PictureHeader::parse(&mut bits);
                    header.map(|mut header| {
                        // The extension of MPEG-2 has another one.
                        header.dc_precision = self.mpeg1_dc_precision;
                        picture = Some(header);
                    })
                }
                (EXTENSION, Some(header)) if bits.peek(4) == 8 => {
                    bits.skip(4);
                    let read = header.extend(&mut bits);
                    if read.is_err() {
                        picture = None;
                    }
                    read
                }
                _ => self.read_header(&section),
            };
            result = result.and(read);
        }
        if let Some(header) = picture {
            result = result.and(match slices.is_empty() {
                true => Err(Error::Invalid("a picture has no slices")),
                false => self.decode_picture(&header, &slices, timestamp, output),
            });
        }
        result
    }

    fn finish(&mut self, output: &mut Output) {
        self.finish_field(output);
    }

    fn reset(&mut self) {
        self.references = [None, None];
        self.unfinished = None;
        self.is_group_closed = false;
        self.is_at_start = false;
    }
}
