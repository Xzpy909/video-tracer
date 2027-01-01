//! Writes streams with random contents.
//!
//! Only the headers are made with care. The slices are random numbers, and the decoder says
//! whether they mean something.

use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, decode, for_each_seed};
use std::path::Path;
use std::process::Command;

struct Writer {
    random: Random,
    decoder: Decoder,
    stream: Vec<u8>,
    bits: u32,
    /// Chosen for the whole stream.
    flags: Flags,
    /// The numbers and the times of the pictures that others can be predicted from.
    references: Vec<(i32, i32)>,
    number: i32,
}

#[derive(Default)]
struct Flags {
    low_delay: bool,
    has_layers: bool,
    has_backgrounds: bool,
    has_filter: bool,
    has_offsets: bool,
    is_noisy: bool,
}

/// How many pictures later the frames are shown.
const DELAY: i32 = 8;

/// Writes an exponential Golomb code.
fn write_number(bits: &mut BitWriter, number: u32) {
    bits.put(number + 1, 2 * (number + 1).ilog2() + 1);
}

fn write_signed(bits: &mut BitWriter, number: i32) {
    let sign = u32::from(number > 0);
    write_number(bits, 2 * number.unsigned_abs() - sign);
}

impl Writer {
    /// Adds a part of a picture. Two bits keep apart what would look like a start code.
    fn push(stream: &mut Vec<u8>, code: u8, mut bits: BitWriter) {
        bits.flag(true);
        bits.align();
        stream.extend([0, 0, 1, code]);
        let mut escaped = BitWriter::default();
        let count = bits.len();
        let bit = |at: usize| at < count && bits.bytes[at / 8] >> (7 - at % 8) & 1 != 0;
        let mut at = 0;
        while at < count {
            let bytes = &escaped.bytes;
            let has_zeros = match bytes.len() {
                0 => false,
                1 => code == 0 && bytes[0] == 0,
                _ => bytes.ends_with(&[0, 0]),
            };
            if escaped.is_aligned() && has_zeros && !(at..at + 6).any(bit) {
                escaped.put(2, 8);
                at += 6;
            }
            escaped.flag(bit(at));
            at += 1;
        }
        escaped.align();
        stream.extend(escaped.bytes);
    }

    fn sequence(&mut self, width: u32, height: u32) {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(if self.bits == 8 { 0x20 } else { 0x22 }, 8);
        bits.put(0x6a, 8);
        bits.put(2, 2);
        bits.put(width, 14);
        bits.put(height, 14);
        bits.put(1, 2);
        let precision = (self.bits - 6) / 2;
        bits.put(precision, 3);
        if self.bits > 8 {
            bits.put(precision, 3);
        }
        bits.put(1 + random.below(4), 4);
        bits.put(3, 4);
        bits.put(0x3ffff, 18);
        bits.put(1, 1);
        bits.put(0, 12);
        bits.flag(self.flags.low_delay);
        bits.put(1, 1);
        bits.flag(self.flags.has_layers);
        bits.put(0x3ffff, 18);
        bits.put(4 + random.below(3), 3);
        bits.put(0, 1);
        bits.flag(!self.flags.has_backgrounds);
        for _ in 0..7 {
            bits.flag(!random.one_in(4));
        }
        bits.flag(self.flags.has_offsets);
        bits.flag(self.flags.has_filter);
        bits.flag(random.one_in(2));
        bits.put(1, 1);
        bits.put(0, 6);
        if !self.flags.low_delay {
            bits.put(DELAY as u32, 5);
        }
        bits.flag(random.one_in(2));
        bits.put(0, 2);
        Self::push(&mut self.stream, SEQUENCE, bits);
    }

    /// Writes a picture that is shown at a time.
    fn picture(&mut self, kind: PictureKind, time: i32) {
        // Tries again until the slice has a meaning.
        for _ in 0..2000 {
            let (mut part, references) = self.try_picture(kind, time);
            let decode = |part: &[u8]| {
                let mut decoder = self.decoder.clone();
                let result = decoder.decode(part, None, &mut Output::default());
                result.is_ok().then_some(decoder)
            };
            if let Some(mut decoder) = decode(&part) {
                // Not much more than what is needed. The decoder looks at some zeros after the
                // end, so it needs to find them there.
                let start = part.windows(4).rposition(|bytes| bytes == [0, 0, 1, 0]);
                let start = start.unwrap() + 8;
                while part.len() > start {
                    let mut end = start + (part.len() - start) * 3 / 4;
                    while part[end - 1] == 0 {
                        end -= 1;
                    }
                    match decode(&part[..end]) {
                        Some(new) if end + 16 < part.len() => {
                            decoder = new;
                            part.truncate(end);
                            part.extend([0, 0, 2].repeat(5));
                            part.push(0x80);
                        }
                        _ => break,
                    }
                }
                self.decoder = decoder;
                self.stream.extend(part);
                self.references = references;
                self.number += 1;
                return;
            }
        }
        panic!("no picture that could be decoded");
    }

    fn try_picture(&mut self, kind: PictureKind, time: i32) -> (Vec<u8>, Vec<(i32, i32)>) {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(u32::MAX, 32);
        let is_intra = kind == PictureKind::Intra;
        if is_intra {
            bits.flag(false);
        } else {
            let code = match kind {
                PictureKind::P => 1,
                PictureKind::B => 2,
                _ => 3,
            };
            bits.put(code, 2);
        }
        if self.flags.has_backgrounds && kind != PictureKind::B {
            bits.flag(false);
            if kind == PictureKind::P {
                bits.flag(false);
            }
        }
        bits.put(self.number as u32 & 255, 8);
        if self.flags.has_layers {
            bits.put(random.below(8), 3);
        }
        if !self.flags.low_delay {
            write_number(&mut bits, (time - self.number + DELAY) as u32);
        }
        // Which pictures it needs, in any order.
        let mut needed = Vec::new();
        let mut later: Vec<_> = self.references.clone();
        for i in (1..later.len()).rev() {
            later.swap(i, random.below(i as u32 + 1) as usize);
        }
        match kind {
            PictureKind::Intra => {}
            PictureKind::B => {
                needed.extend(later.iter().find(|(_, other)| *other > time));
                needed.extend(later.iter().find(|(_, other)| *other < time));
            }
            _ => {
                let most = later.iter().filter(|(_, other)| *other < time).count();
                let count = 1 + random.below(most as u32) as usize;
                needed.extend(later.iter().filter(|(_, other)| *other < time).take(count));
            }
        }
        let is_reference = kind != PictureKind::B || random.one_in(2);
        bits.flag(false);
        bits.flag(is_reference);
        bits.put(needed.len() as u32, 3);
        for (number, _) in needed {
            bits.put((self.number - number) as u32, 6);
        }
        let mut references = self.references.clone();
        let mut removed = Vec::new();
        while references.len() > 3 {
            removed.push(references.remove(0).0);
        }
        bits.put(removed.len() as u32, 3);
        for number in removed {
            bits.put((self.number - number) as u32, 6);
        }
        bits.put(1, 1);
        if is_reference {
            references.push((self.number, time));
        }
        if self.flags.low_delay {
            write_number(&mut bits, random.below(3));
        }
        bits.flag(true);
        bits.put(random.below(4), 2);
        let is_fixed = random.one_in(4);
        bits.flag(is_fixed);
        let most = 64 + 8 * (self.bits - 8);
        // Small ones, so that not all samples are black or white.
        let mut quantizer = || match self.flags.is_noisy {
            true => random.below(most),
            false => random.below(most / 3),
        };
        bits.put(quantizer(), 7);
        let slice_quantizer = quantizer();
        if !is_intra {
            if kind != PictureKind::B {
                bits.put(1, 1);
            }
            bits.put(1, 1);
        }
        let has_edges = !random.one_in(4);
        bits.flag(!has_edges);
        if has_edges {
            let has_offsets = random.one_in(2);
            bits.flag(has_offsets);
            if has_offsets {
                write_signed(&mut bits, random.signed(8));
                write_signed(&mut bits, random.signed(8));
            }
        }
        let is_same = random.one_in(2);
        bits.flag(is_same);
        if !is_same {
            // davs2 does not limit large quantizers of chroma if there are more than 8 bits.
            let most = if self.bits > 8 { 0 } else { 16 };
            write_signed(&mut bits, random.signed(16).min(most));
            write_signed(&mut bits, random.signed(16).min(most));
        }
        if self.flags.has_filter {
            let planes = [(); 3].map(|()| !random.one_in(3));
            planes.iter().for_each(|has| bits.flag(*has));
            for (plane, _) in planes.iter().enumerate().filter(|(_, has)| **has) {
                let count = if plane == 0 { 1 + random.below(16) } else { 1 };
                if plane == 0 {
                    write_number(&mut bits, count - 1);
                }
                let mut left = 16 - count;
                for number in 0..count {
                    if number > 0 && count < 16 {
                        let more = random.below(left.min(3) + 1);
                        left -= more;
                        write_number(&mut bits, 1 + more);
                    }
                    for _ in 0..9 {
                        write_signed(&mut bits, random.signed(6));
                    }
                }
            }
        }
        let mut part = Vec::new();
        let code = if is_intra {
            INTRA_PICTURE
        } else {
            INTER_PICTURE
        };
        Self::push(&mut part, code, bits);

        let mut bits = BitWriter::default();
        bits.put(0, 8);
        if !is_fixed {
            bits.flag(random.one_in(4));
            bits.put(slice_quantizer, 7);
        }
        if self.flags.has_offsets {
            (0..3).for_each(|_| bits.flag(!random.one_in(4)));
        }
        while !bits.is_aligned() {
            bits.flag(true);
        }
        let sequence = self.decoder.sequence.as_ref().unwrap();
        for _ in 0..3 * sequence.width * sequence.height / 2 {
            // Many zeros, which could look like start codes.
            let most = if random.one_in(50) { 4 } else { 256 };
            bits.put(random.below(most), 8);
        }
        Self::push(&mut part, 0, bits);
        (part, references)
    }
}

fn write(seed: u64, bits: u32) -> Vec<u8> {
    let mut random = Random::new(seed);
    let flags = Flags {
        low_delay: random.one_in(3),
        has_layers: random.one_in(3),
        has_backgrounds: random.one_in(3),
        has_filter: random.one_in(2),
        has_offsets: random.one_in(2),
        is_noisy: random.one_in(3),
    };
    let width = 72 + random.below(80);
    let height = 16 + random.below(100);
    let mut writer = Writer {
        random,
        decoder: Decoder::new(1),
        stream: Vec::new(),
        bits,
        flags,
        references: Vec::new(),
        number: 0,
    };
    // The reference decoder does not know other sizes.
    writer.sequence(width & !1, height & !1);
    let sequence = writer.stream.clone();
    let output = &mut Output::default();
    writer.decoder.decode(&sequence, None, output).unwrap();
    writer.picture(PictureKind::Intra, 0);
    let mut time = 0;
    for _ in 0..3 {
        let others = match writer.flags.low_delay {
            true => 0,
            false => writer.random.below(3) as i32,
        };
        let last = time;
        time = last + 1 + others;
        let kind = match writer.random.below(8) {
            0 => PictureKind::Intra,
            1..4 => PictureKind::P,
            _ => PictureKind::F,
        };
        writer.picture(kind, time);
        for i in 0..others {
            let kind = match writer.random.below(4) {
                0 => PictureKind::F,
                _ => PictureKind::B,
            };
            writer.picture(kind, last + 1 + i);
        }
    }
    // Without an end, davs2 reads the last picture in another way.
    writer.stream.extend([0, 0, 1, 0xb1]);
    writer.stream
}

/// Decodes a file with the program that an environment variable names.
fn reference(program: &str, path: &Path) -> Vec<u8> {
    let target = path.with_extension("yuv");
    let output = Command::new(program)
        .args(["-t", "1", "-i"])
        .arg(path)
        .arg("-o")
        .arg(&target)
        .output()
        .expect("davs2 should work");
    assert!(output.status.success());
    let samples = std::fs::read(&target).unwrap();
    std::fs::remove_file(target).unwrap();
    samples
}

fn compare(variable: &str, extension: &str, bits: u32) {
    // It is no part of common systems.
    let Ok(program) = std::env::var(variable) else {
        return println!("{variable} does not name a program to compare with");
    };
    for_each_seed(extension, |seed, path| {
        let stream = write(seed, bits);
        std::fs::write(path, &stream).unwrap();
        (decode(Codec::Avs2, &stream), reference(&program, path))
    });
}

#[test]
#[ignore = "needs davs2"]
fn random_avs2_matches_davs2() {
    compare("TRACER_DAVS2", "avs2", 8);
}

#[test]
#[ignore = "needs davs2 for 10 bits"]
fn random_avs2_with_10_bits_matches_davs2() {
    compare("TRACER_DAVS2_10", "avs2-10", 10);
}
