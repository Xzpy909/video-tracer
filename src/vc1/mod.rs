//! VC-1 (SMPTE 421M), and WMV3 (Windows Media Video 9), which is its Simple and Main
//! profile.
//!
//! The names in capitals in the source are those of the standard.

mod bitplane;
pub(crate) mod coefficients;
mod effects;
mod filter;
mod headers;
mod macroblocks;
mod predict;
#[cfg(test)]
mod random;
pub(crate) mod tables;
pub(crate) mod transform;
mod vectors;

use std::borrow::Cow;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::codec::starts_before_pictures;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{FieldOrder, Frame, FrameInfo, Samples};
use crate::msmpeg4::spatial;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture};
use crate::startcode::sections;

use filter::Lines;
use headers::{Fade, FrameHeader, Kind, Memory, PictureHeader, Sequence, Structure};
use macroblocks::{Colocated, Context, Macroblock, Slice};
use predict::{Predictor, Source};

const SLICE: u8 = 0x0b;
const FIELD: u8 = 0x0c;
const FRAME: u8 = 0x0d;
const ENTRY_POINT: u8 = 0x0e;
const SEQUENCE: u8 = 0x0f;

/// Where each packet of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let is_header = |code| matches!(code, SEQUENCE | ENTRY_POINT);
    starts_before_pictures(stream, is_header, |code| code == FRAME)
}

/// Takes out the bytes that keep start codes from appearing by chance.
fn unescape(data: &[u8]) -> Cow<'_, [u8]> {
    let is_escape = |i: usize| {
        i >= 2
            && data[i] == 3
            && data[i - 2..i] == [0, 0]
            && data.get(i + 1).is_some_and(|&next| next < 4)
    };
    let Some(first) = (0..data.len()).find(|&i| is_escape(i)) else {
        return Cow::Borrowed(data);
    };
    let mut bytes = data[..first].to_vec();
    bytes.extend(
        (first..data.len())
            .filter(|&i| !is_escape(i))
            .map(|i| data[i]),
    );
    Cow::Owned(bytes)
}

/// A picture that later ones can be predicted from.
#[derive(Clone)]
struct Reference {
    /// As it was decoded.
    shown: Arc<Picture<u8>>,
    /// The same, but with changes of brightness that later pictures ask for.
    used: Arc<Picture<u8>>,
    structure: Structure,
    is_reduced: bool,
    macroblocks: Arc<[Vec<Macroblock>; 2]>,
    is_damaged: bool,
}

/// A part of a picture that starts with a start code.
struct Piece<'a> {
    header: PictureHeader,
    bits: BitReader<'a>,
    /// The row in the frame or field.
    row: usize,
}

pub(crate) struct Decoder {
    threads: usize,
    /// The size in the container.
    size: Option<(usize, usize)>,
    sequence: Option<Sequence>,
    memory: Memory,
    /// Whether the pictures are not video, but material for effects.
    is_image: bool,
    /// The last two pictures that others can be predicted from, the older one first.
    references: [Option<Reference>; 2],
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
            sequence: None,
            memory: Memory::default(),
            is_image: false,
            references: [None, None],
        }
    }

    fn read_header(&mut self, code: u8, data: &[u8]) -> Result<()> {
        let data = unescape(data);
        let mut bits = BitReader::new(&data);
        match (code, &mut self.sequence) {
            (SEQUENCE, sequence) => *sequence = Some(Sequence::parse_advanced(&mut bits)?),
            (ENTRY_POINT, Some(sequence)) => sequence.read_entry_point(&mut bits)?,
            _ => {}
        }
        Ok(())
    }

    /// Decodes a frame. `parts` has the data of the frame, and then its second field and
    /// slices with their codes.
    fn decode_frame(
        &mut self,
        parts: &[(u8, Cow<[u8]>)],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let no_sequence = Error::Missing("a sequence header");
        let sequence = self.sequence.clone().ok_or(no_sequence)?;
        if !sequence.is_complete() {
            return Err(Error::Missing("an entry point"));
        }
        let columns = sequence.columns();
        let mut rows = sequence.rows(Structure::Progressive);
        if sequence.interlace {
            rows = rows.next_multiple_of(2);
        }
        let (width, height) = (16 * columns, 16 * rows);
        let size = (width, height);
        for reference in &mut self.references {
            reference.take_if(|r| (r.shown.planes[0].width, r.shown.planes[0].height) != size);
        }

        let mut bits = BitReader::new(&parts[0].1);
        let mut has_two = false;
        if self.is_image {
            // The same pictures can be shown in another way.
            let is_old = bits.flag();
            has_two = bits.flag();
            if is_old {
                let mut info = FrameInfo::new(width, height, timestamp);
                info.color = sequence.color;
                return self.show_effect(&sequence, bits, has_two, info, output);
            }
        }
        let frame = match sequence.is_advanced {
            true => FrameHeader::parse_advanced(&mut bits, &sequence, &mut self.memory)?,
            false => FrameHeader::parse_main(&mut bits, &sequence, &mut self.memory)?,
        };
        let mut info = FrameInfo::new(sequence.width, sequence.height, timestamp);
        info.pixel_aspect = sequence.pixel_aspect;
        info.color = sequence.color;
        info.is_key = frame.kinds[0] == Kind::I;
        info.extra_fields = frame.extra_fields;
        let order = match frame.top_first {
            true => FieldOrder::TopFirst,
            false => FieldOrder::BottomFirst,
        };
        info.interlaced = (frame.structure != Structure::Progressive).then_some(order);
        let is_reference = frame.kinds[0].is_reference();
        let no_reference = Error::Missing("a frame to predict from");
        if frame.is_skipped {
            let before = self.references[1].clone().ok_or(no_reference)?;
            info.is_damaged = before.is_damaged;
            let reference = Reference {
                used: before.shown.clone(),
                structure: frame.structure,
                macroblocks: Arc::default(),
                ..before
            };
            self.finish_frame(&sequence, reference, info, true, output);
            return Ok(());
        }
        // Without any of them, a B picture has at least one unknown reference.
        match (frame.kinds[0], &self.references) {
            (Kind::P, [_, None]) | (Kind::B, [None, _] | [_, None]) => return Err(no_reference),
            _ => {}
        }

        let first = PictureHeader::parse(&mut bits, &sequence, &frame, false)?;
        if first.size != 0 {
            return Err(Error::Unsupported("pictures of another size"));
        }
        if self.is_image && (frame.kinds[0] != Kind::I || frame.structure == Structure::Fields) {
            return Err(Error::Invalid("a picture for effects needs another one"));
        }
        let mut error = None;
        let fields = self.split_frame(&sequence, first, bits, parts, &mut error);
        // For B pictures these are the ones before and after, for others the last one.
        let mut references = self.references.clone();
        if is_reference {
            references.swap(0, 1);
            references[1] = None;
        }
        let mut picture = Picture::new(width, height, ChromaFormat::Yuv420, 3, 128)?;
        let mut macroblocks = [Vec::new(), Vec::new()];
        let mut faded = None;
        let mut end = 0;
        for (index, pieces) in fields.into_iter().enumerate() {
            let Some(header) = pieces.first().map(|piece| piece.header.clone()) else {
                continue;
            };
            let is_second = index == 1;
            // Later slices can repeat the header, which does not count.
            if let (Some(fades), Some(past)) = (header.fades, &mut references[0]) {
                for (parity, fade) in fades.into_iter().enumerate() {
                    if !is_second || parity == header.parity {
                        change_brightness(Arc::make_mut(&mut past.used), parity, fade);
                    }
                }
                self.references[1] = Some(past.clone());
            }
            if !header.kind.is_intra() {
                let used = references.iter().flatten();
                info.is_damaged |= used.into_iter().any(|reference| reference.is_damaged);
            }
            // The second field can use the first one.
            let mut own = None;
            if is_second && !header.kind.is_intra() {
                let mut copy = picture.clone();
                let other = 1 - header.parity;
                if let Some(fades) = header.fades {
                    change_brightness(&mut copy, other, fades[other]);
                    faded = Some((other, fades[other]));
                }
                own = Some(copy);
            }
            let result =
                self.decode_field(&sequence, &references, own.as_ref(), &mut picture, pieces);
            macroblocks[index] = result.0;
            info.missing_macroblocks += result.1;
            error = error.or(result.2);
            end = result.3;
        }
        if frame.structure == Structure::Fields && macroblocks[1].is_empty() {
            error = error.or(Some(Error::Missing("the second field")));
            let first = usize::from(!frame.top_first);
            show_twice(&mut picture, first);
            info.missing_macroblocks += columns * rows / 2;
        }
        info.is_damaged |= info.missing_macroblocks > 0;

        let shown = Arc::new(picture);
        let mut used = shown.clone();
        // Pictures that use this one next see the first field as the second one did.
        if let Some((parity, fade)) = faded {
            change_brightness(Arc::make_mut(&mut used), parity, fade);
        }
        let reference = Reference {
            shown,
            used,
            structure: frame.structure,
            is_reduced: frame.is_reduced,
            macroblocks: Arc::new(macroblocks),
            is_damaged: info.is_damaged,
        };
        if self.is_image {
            self.references.swap(0, 1);
            self.references[1] = Some(reference);
            let mut rest = BitReader::new(&parts[parts.len() - 1].1);
            rest.back_to(end);
            // After an error nobody knows where the effect is.
            return match error {
                Some(error) => Err(error),
                None => self.show_effect(&sequence, rest, has_two, info, output),
            };
        }
        self.finish_frame(&sequence, reference, info, is_reference, output);
        error.map_or(Ok(()), Err)
    }

    /// Reads how to move and mix the last pictures, and shows the result.
    fn show_effect(
        &self,
        sequence: &Sequence,
        mut bits: BitReader,
        has_two: bool,
        mut info: FrameInfo,
        output: &mut Output,
    ) -> Result<()> {
        // For the older version, FFmpeg allows that a few bits are missing.
        let spare = if sequence.is_advanced { 0 } else { 64 };
        let sprites = effects::read(&mut bits, has_two, spare)?;
        let [before, last] = &self.references;
        let last = last.as_ref().ok_or(Error::Missing("a picture to show"))?;
        let before = before.as_ref().filter(|_| has_two);
        info.is_damaged = last.is_damaged || before.is_some_and(|before| before.is_damaged);
        (info.width, info.height) = self.size.ok_or(Error::Missing("the size of the video"))?;
        let whole = |reference: &Reference| match reference.is_reduced {
            true => Arc::new(change_range(&reference.shown, false)),
            false => reference.shown.clone(),
        };
        let pictures = [Some(whole(last)), before.map(whole)];
        let picture = effects::draw(
            pictures.each_ref().map(Option::as_deref),
            (sequence.width, sequence.height),
            &sprites,
            (info.width, info.height),
        )?;
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        Ok(())
    }

    /// Finds where the slices of a frame start, or those of its fields.
    fn split_frame<'a>(
        &mut self,
        sequence: &Sequence,
        first: PictureHeader,
        bits: BitReader<'a>,
        parts: &'a [(u8, Cow<[u8]>)],
        error: &mut Option<Error>,
    ) -> [Vec<Piece<'a>>; 2] {
        let frame = first.frame.clone();
        let rows = sequence.rows(frame.structure);
        let mut fields = [Vec::new(), Vec::new()];
        fields[0].push(Piece {
            header: first,
            bits,
            row: 0,
        });
        let mut field = 0;
        for (code, data) in &parts[1..] {
            let mut bits = BitReader::new(data);
            let piece = match *code {
                FIELD if frame.structure == Structure::Fields => {
                    field = 1;
                    let header = PictureHeader::parse(&mut bits, sequence, &frame, true);
                    header.map(|header| (header, 0))
                }
                SLICE => {
                    let row = bits.take(9) as usize % rows;
                    let last = fields[field].last();
                    let header = match (bits.flag(), last) {
                        (true, _) => {
                            // It is the same for all slices, apart from the details.
                            let mut memory = self.memory;
                            FrameHeader::parse_advanced(&mut bits, sequence, &mut memory).and_then(
                                |_| PictureHeader::parse(&mut bits, sequence, &frame, field == 1),
                            )
                        }
                        (false, Some(last)) => Ok(last.header.clone()),
                        (false, None) => continue,
                    };
                    header.map(|header| (header, row))
                }
                _ => continue,
            };
            let last_row = fields[field].last().map(|piece| piece.row);
            let piece = piece.and_then(|(header, row)| match last_row.is_none_or(|r| r < row) {
                true => Ok(Piece { header, bits, row }),
                false => Err(Error::Invalid("slices are in the wrong order")),
            });
            match piece {
                Ok(piece) => fields[field].push(piece),
                Err(new) => *error = error.or(Some(new)),
            }
        }
        fields
    }

    /// Decodes a frame that has no fields of its own, or one field. Returns its
    /// macroblocks, how many are missing, the first error, and where the bits of the last slice
    /// end.
    fn decode_field(
        &self,
        sequence: &Sequence,
        references: &[Option<Reference>; 2],
        own: Option<&Picture<u8>>,
        picture: &mut Picture<u8>,
        pieces: Vec<Piece>,
    ) -> (Vec<Macroblock>, usize, Option<Error>, usize) {
        if pieces[0].header.is_x8 {
            return decode_x8(sequence, picture, &pieces[0]);
        }
        let header = pieces[0].header.clone();
        let structure = header.frame.structure;
        let (columns, rows) = (sequence.columns(), sequence.rows(structure));
        // The Main profile can have pictures with half of the contrast.
        let is_reduced = header.frame.is_reduced;
        let converted = references.each_ref().map(|reference| {
            let reference = reference.as_ref()?;
            (reference.is_reduced != is_reduced).then(|| change_range(&reference.used, is_reduced))
        });
        let mut sources = [0, 1].map(|direction| {
            let source = references[direction].as_ref().map(|reference| Source {
                picture: converted[direction].as_ref().unwrap_or(&reference.used),
                is_interlaced: reference.structure != Structure::Progressive,
            });
            [source; 2]
        });
        if let Some(picture) = own {
            sources[0][1 - header.parity] = Some(Source {
                picture,
                is_interlaced: true,
            });
        }
        let (width, height) = match sequence.is_advanced {
            true => (sequence.width, sequence.height),
            false => (16 * columns, 16 * rows),
        };
        let context = Context {
            sequence,
            predictor: Predictor {
                sources,
                structure,
                parity: header.parity,
                width,
                height,
                is_advanced: sequence.is_advanced,
                bicubic: true,
                rounds_down: false,
                fast_chroma: sequence.fast_chroma,
            },
            colocated: references[1].as_ref().map(|reference| Colocated {
                macroblocks: &reference.macroblocks,
                structure: reference.structure,
            }),
            rows,
        };

        // Gives each slice its part of the picture.
        let step = match structure {
            Structure::Fields => 2,
            _ => 1,
        };
        let mut rest = picture
            .planes
            .iter_mut()
            .map(|plane| {
                (
                    &mut plane.samples[header.parity * plane.width..],
                    plane.width,
                )
            })
            .collect::<Vec<_>>();
        let ends: Vec<usize> = pieces.iter().skip(1).map(|piece| piece.row).collect();
        let mut slices: Vec<Slice> = Vec::new();
        for (index, piece) in pieces.iter().enumerate() {
            let end = ends.get(index).copied().unwrap_or(rows);
            let count = end - piece.row;
            let planes = std::array::from_fn(|plane| {
                let (samples, width) = &mut rest[plane];
                let height = if plane == 0 { 16 } else { 8 };
                let size = (count * height * step * *width).min(samples.len());
                let (own, others) = std::mem::take(samples).split_at_mut(size);
                *samples = others;
                Lines {
                    samples: own,
                    stride: step * *width,
                }
            });
            slices.push(Slice {
                header: &piece.header,
                bits: piece.bits.clone(),
                planes,
                first_row: piece.row,
                rows: count,
                macroblocks: Vec::new(),
                missing: 0,
                error: None,
            });
        }
        parallel::for_each(self.threads, slices.iter_mut().collect(), |slice| {
            slice.decode(&context);
        });
        let missing = slices.iter().map(|slice| slice.missing).sum();
        let error = slices.iter().find_map(|slice| slice.error);
        let end = slices.last().map_or(0, |slice| slice.bits.position());
        let macroblocks = slices.into_iter().map(|slice| slice.macroblocks);
        (macroblocks.flatten().collect(), missing, error, end)
    }

    fn finish_frame(
        &mut self,
        sequence: &Sequence,
        reference: Reference,
        info: FrameInfo,
        is_reference: bool,
        output: &mut Output,
    ) {
        let mut picture = reference.shown.clone();
        if reference.is_reduced {
            picture = Arc::new(change_range(&picture, false));
        }
        if sequence.stretch.iter().any(Option::is_some) {
            for (index, plane) in Arc::make_mut(&mut picture).planes.iter_mut().enumerate() {
                if let Some(factor) = sequence.stretch[index.min(1)] {
                    let factor = i32::from(factor) + 9;
                    map(&mut plane.samples, |sample| {
                        (((sample - 128) * factor + 4) >> 3) + 128
                    });
                }
            }
        }
        let frame = Frame {
            samples: Samples::Bytes(picture),
            info,
        };
        if !is_reference {
            return output.show(frame);
        }
        self.references.swap(0, 1);
        self.references[1] = Some(reference);
        match sequence.has_b_pictures {
            true => output.show_later(frame),
            false => output.show(frame),
        }
    }
}

/// Decodes a picture that is a part of one in MSS2. It can be larger than `width` and `height`.
/// The other result is set if it has only half of the size.
pub(crate) fn decode_for_screen(
    data: &[u8],
    width: usize,
    height: usize,
) -> Result<(Picture<u8>, bool)> {
    let mut bits = BitReader::new(data);
    let mut sequence = Sequence::for_screen(width, height, bits.peek(2) == 1)?;
    let frame = FrameHeader::parse_main(&mut bits, &sequence, &mut Memory::default())?;
    if frame.kinds[0] != Kind::I {
        return Err(Error::Invalid("a part of the picture is not an I picture"));
    }
    let header = PictureHeader::parse(&mut bits, &sequence, &frame, false)?;
    let is_small = match header.size {
        0 => false,
        3 => true,
        _ => {
            return Err(Error::Unsupported(
                "pictures that are smaller in one direction",
            ));
        }
    };
    if is_small {
        sequence.width = 16 * sequence.columns().div_ceil(2);
        sequence.height = 16 * sequence.rows(Structure::Progressive).div_ceil(2);
    }
    let size = (
        16 * sequence.columns(),
        16 * sequence.rows(Structure::Progressive),
    );
    let mut picture = Picture::new(size.0, size.1, ChromaFormat::Yuv420, 3, 128)?;
    let piece = Piece {
        header,
        bits,
        row: 0,
    };
    let references = [None, None];
    let decoder = Decoder::new(1);
    let (_, _, error, _) =
        decoder.decode_field(&sequence, &references, None, &mut picture, vec![piece]);
    if frame.is_reduced {
        picture = change_range(&picture, false);
    }
    error.map_or(Ok((picture, is_small)), Err)
}

/// Decodes an I picture of the second kind. Returns the same as [`Decoder::decode_field`].
fn decode_x8(
    sequence: &Sequence,
    picture: &mut Picture<u8>,
    piece: &Piece,
) -> (Vec<Macroblock>, usize, Option<Error>, usize) {
    let header = &piece.header;
    let mut bits = piece.bits.clone();
    #[cfg(test)]
    let start = bits.position();
    let quant = header.quantizer;
    let gap = if header.has_gap { quant } else { 0 };
    let scale = (2 * quant + header.half_step, gap);
    let has_filter = sequence.loop_filter;
    let mut reader = spatial::Reader::new(&mut bits, picture, quant, scale, has_filter);
    let (count, result) = reader.read();
    #[cfg(test)]
    if random::is_writing() {
        random::keep_used(std::iter::once(start..bits.position()).collect());
    }
    let all = sequence.columns() * sequence.rows(Structure::Progressive);
    // B pictures find no vectors in it.
    let macroblocks = vec![Macroblock::default(); all];
    (macroblocks, all - count, result.err(), bits.position())
}

/// Replaces each sample with one that depends only on it.
fn map(samples: &mut [u8], change: impl Fn(i32) -> i32) {
    let table: [u8; 256] = std::array::from_fn(|i| change(i as i32).clamp(0, 255) as u8);
    for sample in samples {
        *sample = table[usize::from(*sample)];
    }
}

/// Halves the contrast, or doubles it.
fn change_range(picture: &Picture<u8>, is_reduced: bool) -> Picture<u8> {
    let mut picture = picture.clone();
    for plane in &mut picture.planes {
        match is_reduced {
            true => map(&mut plane.samples, |sample| ((sample - 128) >> 1) + 128),
            false => map(&mut plane.samples, |sample| (sample - 128) * 2 + 128),
        }
    }
    picture
}

/// Changes one field to the brightness that a new picture has, so that it can be
/// predicted from it.
fn change_brightness(picture: &mut Picture<u8>, parity: usize, (scale, shift): Fade) {
    let (scale, mut shift) = (i32::from(scale), i32::from(shift));
    let factor;
    if scale == 0 {
        factor = -64;
        shift = 255 - 2 * shift + if shift > 31 { 128 } else { 0 };
    } else {
        factor = scale + 32;
        shift -= if shift > 31 { 64 } else { 0 };
    }
    for (index, plane) in picture.planes.iter_mut().enumerate() {
        for row in plane
            .samples
            .chunks_mut(plane.width)
            .skip(parity)
            .step_by(2)
        {
            match index {
                0 => map(row, |sample| (factor * sample + 64 * shift + 32) >> 6),
                _ => map(row, |sample| (factor * (sample - 128) + 128 * 64 + 32) >> 6),
            }
        }
    }
}

/// Shows the lines of a field in place of the other one too.
fn show_twice(picture: &mut Picture<u8>, parity: usize) {
    for plane in &mut picture.planes {
        for pair in plane.samples.chunks_exact_mut(2 * plane.width) {
            let (top, bottom) = pair.split_at_mut(plane.width);
            match parity {
                0 => bottom.copy_from_slice(top),
                _ => top.copy_from_slice(bottom),
            }
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        if let Some(sequence) = self
            .sequence
            .as_mut()
            .filter(|s| !s.is_advanced && !s.is_image)
        {
            (sequence.width, sequence.height) = (width, height);
        }
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        // These have pictures that are moved and mixed instead of real video.
        self.is_image = matches!(&fourcc.map(|c| c.to_ascii_uppercase()), b"WMVP" | b"WVP2");
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if sections(config).any(|section| section.code == SEQUENCE) {
            for section in sections(config) {
                self.read_header(section.code, section.data)?;
            }
            return Ok(());
        }
        let mut bits = BitReader::new(config);
        let (width, height) = self.size.unwrap_or_default();
        let sequence = Sequence::parse_main(&mut bits, width, height)?;
        self.is_image = sequence.is_image;
        self.sequence = Some(sequence);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        // Containers leave out a frame that is the same as the one before.
        if data.is_empty() {
            return Ok(());
        }
        let is_main = self.sequence.as_ref().is_some_and(|s| !s.is_advanced);
        if is_main {
            let parts = [(FRAME, Cow::Borrowed(data))];
            return self.decode_frame(&parts, timestamp, output);
        }
        let mut result = Ok(());
        let mut parts: Vec<(u8, Cow<[u8]>)> = Vec::new();
        // The start code of the frame is often left out too.
        if !data.starts_with(&[0, 0, 1]) {
            let end = sections(data).next().map_or(data.len(), |s| s.start);
            parts.push((FRAME, unescape(&data[..end])));
        }
        for section in sections(data) {
            match section.code {
                FRAME => {
                    if !parts.is_empty() {
                        result = result.and(self.decode_frame(&parts, timestamp, output));
                        parts.clear();
                    }
                    parts.push((FRAME, unescape(section.data)));
                }
                FIELD | SLICE if !parts.is_empty() => {
                    parts.push((section.code, unescape(section.data)));
                }
                code => result = result.and(self.read_header(code, section.data)),
            }
        }
        match parts.is_empty() {
            true => result,
            false => result.and(self.decode_frame(&parts, timestamp, output)),
        }
    }

    fn reset(&mut self) {
        self.references = [None, None];
        self.memory = Memory::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_are_removed() {
        let data = [0, 0, 3, 1, 0, 0, 3, 4, 0, 0, 3, 0, 0, 3, 3, 9];
        assert_eq!(*unescape(&data), [0, 0, 1, 0, 0, 3, 4, 0, 0, 0, 0, 3, 9]);
        assert!(matches!(unescape(&data[4..9]), Cow::Borrowed(_)));
    }
}
