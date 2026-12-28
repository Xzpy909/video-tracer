//! Writes VC-1 and WMV3 streams with random contents.
//!
//! Almost any bits mean something in these formats, so the bits are random as well. The
//! decoder tells how many of them each macroblock takes, and which ones are not allowed.
//! If it reads something in the wrong way, FFmpeg loses track of the stream.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;

use super::headers::{FrameHeader, Kind, PictureHeader, Structure};
use super::{Decoder, ENTRY_POINT, FIELD, FRAME, Reference, SEQUENCE, SLICE};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::msmpeg4::random::last_macroblock;
use crate::output::Output;
use crate::random::{BitWriter, Random, compare, decode};
use crate::{Codec, Frame};

thread_local! {
    /// While a stream is written: the bits of the macroblocks, for each slice.
    static USED: RefCell<Option<Vec<Vec<Range<usize>>>>> = const { RefCell::new(None) };
    static LARGEST: Cell<i32> = const { Cell::new(0) };
}

/// Whether the decoder should look for bits.
pub(super) fn is_writing() -> bool {
    USED.with_borrow(Option::is_some)
}

/// Whether FFmpeg can decode the last macroblock in the same way.
pub(super) fn is_usable() -> bool {
    LARGEST.replace(0) < 2048
}

/// Stores where the bits of each macroblock of a slice are.
pub(super) fn keep_used(used: Vec<Range<usize>>) {
    USED.with_borrow_mut(|all| all.as_mut().unwrap().push(used));
}

/// The transforms are not defined for large coefficients.
pub(super) fn note_coefficient(value: i32) {
    LARGEST.set(LARGEST.get().max(value.abs()));
}

struct Writer {
    random: Random,
    decoder: Decoder,
    stream: Vec<u8>,
    is_advanced: bool,
    /// Whether there are I pictures of the second kind.
    has_x8: bool,
    /// Whether the last picture that others can be predicted from is one.
    is_after_x8: bool,
    /// Pictures with half of the contrast are only compared if nothing depends on them.
    has_only_intra: bool,
    number: u32,
}

/// Copies some bits of `data`.
fn copy(bits: &mut BitWriter, data: &[u8], range: Range<usize>) {
    for i in range {
        bits.flag(data[i / 8] >> (7 - i % 8) & 1 != 0);
    }
}

fn escape(data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut zeros = 0;
    for &byte in data {
        if zeros >= 2 && byte < 4 {
            bytes.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bytes.push(byte);
    }
    bytes
}

/// A picture header, and where it starts and ends in its data.
struct Header {
    data: Vec<u8>,
    frame: FrameHeader,
    picture: PictureHeader,
    middle: usize,
    end: usize,
}

impl Writer {
    fn new(seed: u64, is_advanced: bool) -> Writer {
        Writer {
            random: Random::new(seed),
            decoder: Decoder::new(1),
            stream: Vec::new(),
            is_advanced,
            has_x8: false,
            is_after_x8: false,
            has_only_intra: false,
            number: 0,
        }
    }

    fn write(mut self) -> Vec<u8> {
        match self.is_advanced {
            true => self.advanced_sequence(),
            false => self.main_sequence(),
        }
        let sequence = self.decoder.sequence.clone().unwrap();
        self.frame(&[Kind::I]);
        for _ in 0..5 {
            match self.has_only_intra || self.random.one_in(8) {
                true => self.frame(&[Kind::I]),
                false => self.frame(&[Kind::P]),
            }
            if sequence.has_b_pictures && !self.has_only_intra {
                for _ in 0..self.random.below(3) {
                    self.frame(&[Kind::B, Kind::BI]);
                }
            }
        }
        if !self.is_advanced {
            self.stream[0] = self.number as u8;
        } else {
            self.stream.extend([0, 0, 1, 0x0a]);
        }
        self.stream
    }

    fn main_sequence(&mut self) {
        // In FFmpeg, the filter goes wrong with only one column.
        let width = 18 + 2 * self.random.below(40);
        let height = 16 + 2 * self.random.below(30);
        self.has_only_intra = self.random.one_in(8);
        let is_main = self.has_only_intra || !self.random.one_in(4);
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(u32::from(is_main), 2);
        bits.put(0, 2 + 3 + 5);
        bits.flag(is_main && !self.has_only_intra && random.one_in(2)); // Loop filter
        bits.flag(self.has_x8);
        bits.put(0, 1);
        bits.flag(!random.one_in(4)); // The exact transform
        bits.flag(!is_main || random.one_in(2)); // Fast chroma
        bits.flag(is_main && random.one_in(2)); // Long vectors
        bits.put(u32::from(is_main && random.one_in(2)), 2); // Quantizer changes
        bits.flag(random.one_in(2)); // Transforms of other sizes
        bits.put(0, 1);
        bits.flag(!self.has_only_intra && random.one_in(2)); // Overlap
        bits.put(0, 1);
        bits.flag(self.has_only_intra); // Range reduction
        bits.put(if is_main { random.below(3) } else { 0 }, 3); // B pictures
        bits.put(random.below(4), 2); // Quantizer
        bits.flag(random.one_in(2)); // A flag for interpolation
        bits.flag(true);
        self.decoder.set_size(width as usize, height as usize);
        self.decoder.configure(&bits.bytes).unwrap();
        self.stream.extend([0, 0, 0, 0xc5, 4, 0, 0, 0]);
        self.stream.extend(bits.bytes);
        for value in [height, width, 12, 0, 0, 25] {
            self.stream.extend(value.to_le_bytes());
        }
    }

    fn advanced_sequence(&mut self) {
        let is_interlaced = !self.random.one_in(3);
        let random = &mut self.random;
        let width = 18 + 2 * random.below(40);
        let height = match is_interlaced {
            true => 32 + 4 * random.below(15),
            false => 16 + 2 * random.below(30),
        };
        let mut bits = BitWriter::default();
        bits.put(3, 2);
        bits.put(3, 3);
        bits.put(1, 2);
        bits.put(0, 3 + 5);
        bits.flag(random.one_in(4)); // Postprocessing
        bits.put(width / 2 - 1, 12);
        bits.put(height / 2 - 1, 12);
        bits.flag(random.one_in(4)); // Fields that are shown again
        bits.flag(is_interlaced);
        bits.flag(random.one_in(4)); // Frame counter
        bits.flag(random.one_in(2)); // A flag for interpolation
        bits.put(1, 1);
        bits.put(0, 1); // Segmented
        bits.put(0, 2);
        bits.put(1, 1);
        self.section(SEQUENCE, &bits.bytes);

        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(0, 3);
        for _ in 0..4 {
            // Distances, loop filter, fast chroma, long vectors
            bits.flag(random.one_in(2));
        }
        let has_long_vectors = bits.bytes[0] & 2 != 0;
        bits.put(random.below(2), 2); // Quantizer changes
        bits.flag(random.one_in(2)); // Transforms of other sizes
        bits.flag(random.one_in(2)); // Overlap
        bits.put(random.below(4), 2); // Quantizer
        bits.put(0, 1);
        if has_long_vectors {
            bits.flag(random.one_in(2));
        }
        bits.put(0, 2);
        bits.put(1, 1);
        self.section(ENTRY_POINT, &bits.bytes);
    }

    fn section(&mut self, code: u8, data: &[u8]) {
        if matches!(code, SEQUENCE | ENTRY_POINT) {
            self.decoder.read_header(code, data).unwrap();
        }
        self.stream.extend([0, 0, 1, code]);
        self.stream.extend(escape(data));
    }

    /// Looks for random bits that are a header with one of some kinds.
    fn header(&mut self, kinds: &[Kind], first: Option<&Header>) -> Header {
        let sequence = self.decoder.sequence.clone().unwrap();
        loop {
            let data: Vec<u8> = (0..200).map(|_| self.random.below(256) as u8).collect();
            let mut bits = BitReader::new(&data);
            let mut memory = self.decoder.memory;
            let frame = match (first, sequence.is_advanced) {
                (Some(first), _) => Ok(first.frame.clone()),
                (_, true) => FrameHeader::parse_advanced(&mut bits, &sequence, &mut memory),
                (_, false) => FrameHeader::parse_main(&mut bits, &sequence, &mut memory),
            };
            let Ok(frame) = frame else { continue };
            // Frames without any data are left out.
            if frame.is_skipped || !kinds.contains(&frame.kinds[0]) {
                continue;
            }
            let middle = bits.position();
            let picture = PictureHeader::parse(&mut bits, &sequence, &frame, first.is_some());
            let Ok(picture) = picture else { continue };
            let header = Header {
                frame,
                picture,
                middle,
                end: bits.position(),
                data,
            };
            if self.is_comparable(&header, first) {
                return header;
            }
        }
    }

    /// Whether FFmpeg can decode it. It leaves out some rare combinations.
    fn is_comparable(&self, header: &Header, first: Option<&Header>) -> bool {
        let frame = &header.frame;
        // It shows I pictures of the second kind with half of the contrast.
        if header.picture.is_x8 && frame.is_reduced {
            return false;
        }
        let last = self.decoder.references[1].as_ref();
        if last.is_none() && frame.kinds != [Kind::I; 2] {
            return false;
        }
        // It does not forget the vectors of the picture before one of those.
        if self.is_after_x8 && frame.kinds[0] == Kind::B {
            return false;
        }
        let is_fields = frame.structure == Structure::Fields;
        let was = |structure| last.is_some_and(|last: &Reference| last.structure == structure);
        if frame.kinds.contains(&Kind::B) {
            if is_fields != was(Structure::Fields) {
                return false;
            }
            let is_interlaced = frame.structure == Structure::Interlaced;
            if is_interlaced && was(Structure::Progressive) {
                return false;
            }
        }
        // Both fields of a progressive frame have to stay alike, because it depends on
        // that how FFmpeg goes on outside of the picture.
        match header.picture.fades {
            Some([top, bottom]) => top == bottom && first.is_none() || !was(Structure::Progressive),
            None => true,
        }
    }

    fn frame(&mut self, kinds: &[Kind]) {
        let header = self.header(kinds, None);
        let second = (header.frame.structure == Structure::Fields)
            .then(|| self.header(kinds, Some(&header)));
        let sequence = self.decoder.sequence.clone().unwrap();
        let rows = sequence.rows(header.frame.structure);
        // The parts of the picture: code, bits before the macroblocks.
        let mut parts: Vec<(u8, BitWriter)> = Vec::new();
        for (index, field) in [Some(&header), second.as_ref()].into_iter().enumerate() {
            let Some(field) = field else { continue };
            let mut bits = BitWriter::default();
            copy(&mut bits, &field.data, 0..field.end);
            parts.push(([FRAME, FIELD][index], bits));
            if !self.is_advanced || !self.random.one_in(3) {
                continue;
            }
            for row in 1..rows {
                if !self.random.one_in(2) {
                    continue;
                }
                let mut bits = BitWriter::default();
                bits.put((row + index * rows) as u32, 9);
                let is_same = header.frame.kinds[0] == header.frame.kinds[1];
                let can_repeat = field.picture.fades.is_none() && (index == 0 || is_same);
                let has_header = can_repeat && self.random.one_in(2);
                bits.flag(has_header);
                if has_header {
                    copy(&mut bits, &header.data, 0..header.middle);
                    let start = if index == 0 { field.middle } else { 0 };
                    copy(&mut bits, &field.data, start..field.end);
                }
                parts.push((SLICE, bits));
            }
        }
        if header.picture.kind.is_reference() {
            self.is_after_x8 = header.picture.is_x8;
        }
        if header.picture.is_x8 {
            let bits = self.x8_picture(&parts[0].1);
            self.part(FRAME, bits);
            self.number += 1;
            return;
        }
        // Finds bits for the macroblocks.
        let filled: Vec<(u8, Cow<[u8]>)> = parts
            .iter()
            .map(|(code, bits)| {
                let mut all = BitWriter::default();
                copy(&mut all, &bits.bytes, 0..bits.len());
                while !all.is_aligned() {
                    all.flag(self.random.one_in(2));
                }
                let random = (0..60_000).map(|_| self.random.below(256) as u8);
                all.bytes.extend(random);
                (*code, all.bytes.into())
            })
            .collect();
        USED.set(Some(Vec::new()));
        let result = self
            .decoder
            .decode_frame(&filled, None, &mut Output::default());
        let used = USED.take().unwrap();
        result.unwrap();
        assert_eq!(used.len(), parts.len());
        for (((code, mut bits), (_, data)), used) in parts.into_iter().zip(&filled).zip(used) {
            for range in used {
                copy(&mut bits, data, range);
            }
            bits.flag(true);
            self.part(code, bits);
        }
        self.number += 1;
    }

    /// Finds bits for an I picture of the second kind. When a block goes wrong, it gets others.
    fn x8_picture(&mut self, header: &BitWriter) -> BitWriter {
        let references = self.decoder.references.clone();
        let mut data = header.bytes.clone();
        let mut start = header.len();
        for _ in 0..3000 {
            let mut bits = BitWriter::default();
            copy(&mut bits, &data, 0..start);
            while !bits.is_aligned() {
                bits.flag(self.random.one_in(2));
            }
            data = bits.bytes;
            data.extend((0..20_000).map(|_| self.random.below(256) as u8));
            USED.set(Some(Vec::new()));
            let parts = [(FRAME, Cow::from(&data))];
            let result = self
                .decoder
                .decode_frame(&parts, None, &mut Output::default());
            let used = USED.take().unwrap();
            if result.is_ok() {
                let mut bits = BitWriter::default();
                copy(&mut bits, &data, 0..used[0][0].end);
                bits.flag(true);
                return bits;
            }
            self.decoder.references = references.clone();
            start = last_macroblock().max(header.len());
        }
        panic!("no picture came out");
    }

    fn part(&mut self, code: u8, bits: BitWriter) {
        if self.is_advanced {
            return self.section(code, &bits.bytes);
        }
        let data = [&bits.bytes[..], &[0]].concat();
        let size = (data.len() as u32).to_le_bytes();
        self.stream.extend(&size[..3]);
        self.stream.push(0x80);
        self.stream.extend((40 * self.number).to_le_bytes());
        self.stream.extend(data);
    }
}

/// Decodes WMV3 in the simple container that is made for tests.
fn decode_rcv(stream: &[u8]) -> Vec<Frame> {
    let number = |at: usize| u32::from_le_bytes(stream[at..at + 4].try_into().unwrap()) as usize;
    let mut decoder = crate::Decoder::new(Codec::Vc1);
    decoder.set_size(number(16), number(12));
    decoder.configure(&stream[8..12]).unwrap();
    let mut at = 36;
    while at < stream.len() {
        let size = number(at) & 0xff_ffff;
        decoder.decode(&stream[at + 8..][..size], None).unwrap();
        at += 8 + size;
    }
    decoder.flush();
    std::iter::from_fn(|| decoder.next_frame()).collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vc1_matches_ffmpeg() {
    let write = |seed| Writer::new(seed, true).write();
    compare("vc1", &[], write, |stream| decode(Codec::Vc1, stream));
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_wmv3_matches_ffmpeg() {
    let write = |seed| Writer::new(seed, false).write();
    compare("rcv", &[], write, decode_rcv);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_x8_matches_ffmpeg() {
    let write = |seed| {
        let mut writer = Writer::new(seed, false);
        writer.has_x8 = true;
        writer.write()
    };
    compare("x8.rcv", &[], write, decode_rcv);
}
