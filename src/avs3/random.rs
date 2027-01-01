//! Writes streams with random contents.
//!
//! Only the headers are made with care. The patches are random numbers, and the decoder says
//! up to where they mean something.

use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, decode, for_each_seed};
use std::cell::Cell;
use std::path::Path;
use std::process::Command;

thread_local! {
    /// How many bytes of the last patch the decoder has used.
    pub static REACHED: Cell<usize> = const { Cell::new(0) };
}

struct Writer {
    random: Random,
    decoder: Decoder,
    stream: Vec<u8>,
    bits: u32,
    /// The numbers and the times of the pictures that others can be predicted from.
    references: Vec<(i32, i32)>,
    number: i32,
    has_filter: bool,
    has_offsets: bool,
    is_noisy: bool,
}

/// How many pictures later the frames are shown.
const DELAY: i32 = 8;

/// Lists of references that pictures can name by their number.
const LISTS: [&[i32]; 3] = [&[1], &[1, 2], &[2, 1]];

/// Writes an exponential Golomb code.
fn write_number(bits: &mut BitWriter, number: u32) {
    bits.put(number + 1, 2 * (number + 1).ilog2() + 1);
}

fn write_signed(bits: &mut BitWriter, number: i32) {
    let sign = u32::from(number > 0);
    write_number(bits, 2 * number.unsigned_abs() - sign);
}

fn write_distances(bits: &mut BitWriter, distances: &[i32]) {
    write_number(bits, distances.len() as u32);
    let mut last = 0;
    for (index, distance) in distances.iter().enumerate() {
        let more = distance - last;
        write_number(bits, more.unsigned_abs());
        if index == 0 || more != 0 {
            bits.flag(more < 0);
        }
        last = *distance;
    }
}

/// Adds a part of a picture. Two bits keep apart what would look like a start code.
fn push(stream: &mut Vec<u8>, code: u8, bits: &BitWriter) {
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

/// Adds random bytes. Some of them look like start codes.
fn add_bytes(random: &mut Random, data: &mut Vec<u8>, count: usize) {
    let end = data.len() + count;
    while data.len() < end {
        match random.one_in(50) {
            true => data.extend([0, 0, random.below(4) as u8]),
            false => data.push(random.below(256) as u8),
        }
    }
}

fn write_end(bits: &mut BitWriter) {
    bits.flag(true);
    bits.align();
}

impl Writer {
    fn sequence(&mut self, width: u32, height: u32) {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        let low_delay = random.one_in(3);
        bits.put(if self.bits == 8 { 0x20 } else { 0x22 }, 8);
        bits.put(0x6a, 8);
        bits.put(0b10001, 5);
        bits.put(width, 14);
        bits.put(1, 1);
        bits.put(height, 14);
        bits.put(1, 2);
        let precision = (self.bits - 6) / 2;
        bits.put(1 + random.below(precision), 3);
        if self.bits > 8 {
            bits.put(precision, 3);
        }
        bits.put(1, 1);
        bits.put(1 + random.below(4), 4);
        bits.put(3, 4);
        bits.put(1, 1);
        bits.put(0x3ffff, 18);
        bits.put(1, 1);
        bits.put(0, 12);
        bits.flag(low_delay);
        bits.flag(random.one_in(3));
        bits.put(1, 1);
        bits.put(0x3ffff, 18);
        bits.put(1, 1);
        bits.put(7, 4);
        bits.flag(random.one_in(2));
        let is_same = random.one_in(2);
        bits.flag(is_same);
        bits.put(1, 1);
        for _ in 0..if is_same { 1 } else { 2 } {
            write_number(&mut bits, LISTS.len() as u32);
            for list in LISTS {
                write_distances(&mut bits, list);
            }
        }
        write_number(&mut bits, 0);
        write_number(&mut bits, 0);
        // Sizes of blocks.
        bits.put(3 + random.below(3), 3);
        bits.put(0, 2);
        bits.put(random.below(2), 2);
        bits.put(random.below(3), 3);
        bits.put(random.below(6), 3);
        bits.put(random.below(6), 3);
        bits.put(random.below(4), 2);
        bits.put(1, 1);
        let has_matrices = random.one_in(3);
        bits.flag(has_matrices);
        if has_matrices {
            let has_own = random.one_in(2);
            bits.flag(has_own);
            if has_own {
                (0..80).for_each(|_| write_number(&mut bits, 1 + random.below(255)));
            }
        }
        bits.flag(!random.one_in(3));
        bits.flag(self.has_offsets);
        bits.flag(self.has_filter);
        bits.flag(!random.one_in(3));
        bits.flag(!random.one_in(3));
        bits.flag(random.one_in(2));
        let has_precision = !random.one_in(3);
        bits.flag(has_precision);
        let history_size = random.below(9);
        bits.put(history_size, 4);
        bits.flag(random.one_in(2));
        if has_precision && history_size > 0 {
            bits.flag(!random.one_in(3));
        }
        bits.flag(!random.one_in(3));
        bits.flag(!random.one_in(3));
        bits.put(1, 1);
        let has_parts = !random.one_in(3);
        bits.flag(has_parts);
        if has_parts {
            bits.put(random.below(3), 2);
        }
        bits.flag(!random.one_in(3));
        if !low_delay {
            bits.put(DELAY as u32, 5);
        }
        bits.flag(random.one_in(2));
        bits.put(0b0111, 4);
        write_number(&mut bits, 255);
        write_number(&mut bits, random.below(4));
        bits.put(1, 3);
        bits.align();
        push(&mut self.stream, SEQUENCE, &bits);
    }

    /// Writes a picture that is shown at a time.
    fn picture(&mut self, kind: PictureKind, time: i32) {
        let bits = self.header(kind, time);
        let mut part = Vec::new();
        let code = if kind == PictureKind::Intra {
            INTRA_PICTURE
        } else {
            INTER_PICTURE
        };
        push(&mut part, code, &bits);
        let sequence = self.decoder.sequence.as_ref().unwrap();
        let (_, height) = sequence.whole_size();
        let rows = height.div_ceil(1 << sequence.tree_size);
        let count = rows.div_ceil(sequence.patch_rows);
        let header = unescape(&part[4..]).into_owned();
        let header = Header::parse(&mut BitReader::new(&header), code, sequence).unwrap();
        for number in 0..count {
            let patch = self.patch(&part, number as u8, number + 1 == count, &header);
            part.extend(patch);
        }
        self.decoder
            .decode(&part, None, &mut Output::default())
            .unwrap();
        self.stream.extend(part);
        self.references.push((self.number, time));
        self.number += 1;
    }

    /// Finds data for a patch that has a meaning.
    fn patch(&mut self, before: &[u8], number: u8, is_last: bool, header: &Header) -> Vec<u8> {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        if !header.has_fixed_quantizer {
            bits.flag(random.one_in(3));
            bits.put(quantizer(random, self.is_noisy, self.bits), 7);
        }
        if self.has_offsets {
            (0..3).for_each(|_| bits.flag(!random.one_in(4)));
        }
        while !bits.is_aligned() {
            bits.flag(true);
        }
        let start = bits.bytes.len();
        let mut data = bits.bytes;
        add_bytes(random, &mut data, 256);
        let (mut best, mut tries) = (0, 0);
        for _ in 0..100_000 {
            let mut bits = BitWriter::default();
            data.iter().for_each(|&byte| bits.put(byte.into(), 8));
            write_end(&mut bits);
            let mut patch = Vec::new();
            push(&mut patch, number, &bits);
            patch.extend([0, 0, 1, 0x8f]);
            let whole = [before, &patch].concat();
            let mut decoder = self.decoder.clone();
            let result = decoder.decode(&whole, None, &mut Output::default());
            let reached = REACHED.get();
            // uavs3d also looks at some bytes after those that it needs.
            if reached + 8 > data.len() {
                let more = data.len();
                add_bytes(random, &mut data, more);
                continue;
            }
            let is_fine = match result {
                Ok(()) => is_last,
                Err(Error::Missing("a part of a picture")) => !is_last,
                Err(_) => false,
            };
            if is_fine {
                if data.len() <= reached + 16 {
                    return patch;
                }
                data.truncate(reached + 12);
                continue;
            }
            // Another try, from a bit before the place where it went wrong.
            if reached > best {
                (best, tries) = (reached, 0);
            }
            tries += 1;
            let first = reached.saturating_sub(4 + tries / 1000).max(start);
            let count = data.len() - first;
            data.truncate(first);
            add_bytes(random, &mut data, count);
        }
        panic!("no patch that could be decoded");
    }

    /// Writes the lists of references, and how many of them are used.
    fn lists(&mut self, bits: &mut BitWriter, kind: PictureKind, time: i32) {
        let random = &mut self.random;
        let sequence = self.decoder.sequence.as_ref().unwrap();
        let has_last = |distance: i32| {
            let mut references = self.references.iter();
            references.any(|(number, _)| *number == self.number - distance)
        };
        let is_known = has_last(1) && has_last(2) && random.one_in(4);
        let mut lists: [Vec<i32>; 2] = Default::default();
        bits.flag(is_known);
        if is_known {
            let index = random.below(3);
            write_number(bits, index);
            lists[0] = LISTS[index as usize].to_vec();
            if sequence.has_second_index {
                bits.flag(true);
                let index = random.below(3);
                write_number(bits, index);
                lists[1] = LISTS[index as usize].to_vec();
            } else {
                lists[1] = lists[0].clone();
            }
        } else {
            // Any of them in any order, where the first ones are on the right side most times.
            for (index, list) in lists.iter_mut().enumerate() {
                let mut others = self.references.clone();
                for i in (1..others.len()).rev() {
                    others.swap(i, random.below(i as u32 + 1) as usize);
                }
                if random.one_in(2) {
                    others.sort_by_key(|(_, other)| (*other > time) != (index == 1));
                }
                others.truncate(4);
                *list = others
                    .iter()
                    .map(|(number, _)| self.number - number)
                    .collect();
                if index == 1 && sequence.has_second_index {
                    bits.flag(false);
                }
                write_distances(bits, list);
            }
        }
        self.references.retain(|(number, _)| {
            lists
                .iter()
                .flatten()
                .any(|distance| self.number - distance == *number)
        });
        if kind == PictureKind::Intra {
            return;
        }
        let has_counts = !random.one_in(3);
        bits.flag(has_counts);
        if has_counts {
            let count = if kind == PictureKind::B { 2 } else { 1 };
            for list in &lists[..count] {
                write_number(bits, random.below(list.len() as u32));
            }
        }
    }

    fn header(&mut self, kind: PictureKind, time: i32) -> BitWriter {
        let sequence = self.decoder.sequence.clone().unwrap();
        let mut bits = BitWriter::default();
        let is_intra = kind == PictureKind::Intra;
        if !is_intra {
            bits.put(1, 1);
        }
        bits.put(u32::MAX, 32);
        match kind {
            PictureKind::Intra => bits.put(0, 1),
            PictureKind::P => bits.put(1, 2),
            PictureKind::B => bits.put(2, 2),
        }
        bits.put(self.number as u32 & 255, 8);
        if sequence.has_layers {
            bits.put(self.random.below(8), 3);
        }
        if sequence.low_delay {
            write_number(&mut bits, self.random.below(3));
        } else {
            write_number(&mut bits, (time - self.number + DELAY) as u32);
        }
        bits.flag(true);
        bits.put(self.random.below(4), 2);
        self.lists(&mut bits, kind, time);
        let random = &mut self.random;
        bits.flag(random.one_in(3));
        bits.put(quantizer(random, self.is_noisy, self.bits), 7);
        if kind == PictureKind::P {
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
            write_signed(&mut bits, random.signed(16));
            write_signed(&mut bits, random.signed(16));
        }
        if sequence.matrices.is_some() {
            let has_matrices = !random.one_in(4);
            bits.flag(has_matrices);
            if has_matrices {
                let kind = random.below(3);
                bits.put(kind, 2);
                match kind {
                    0 => {}
                    1 => {
                        bits.put(1, 1);
                        let kind = random.below(3);
                        bits.put(kind, 2);
                        bits.put(random.below(4), 2);
                        for _ in 0..if kind == 0 { 0 } else { 6 } {
                            write_signed(&mut bits, random.signed(40));
                        }
                    }
                    _ => (0..80).for_each(|_| write_number(&mut bits, 1 + random.below(255))),
                }
            }
        }
        if self.has_filter {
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
        if !is_intra && sequence.has_affine {
            bits.flag(random.one_in(2));
        }
        write_end(&mut bits);
        bits
    }
}

/// Small ones most times, so that not all samples are black or white.
fn quantizer(random: &mut Random, is_noisy: bool, bits: u32) -> u32 {
    let most = 64 + 8 * (bits - 8);
    random.below(if is_noisy { most } else { most / 3 })
}

fn write(seed: u64, bits: u32) -> Vec<u8> {
    let mut random = Random::new(seed);
    let (has_filter, has_offsets) = (random.one_in(2), random.one_in(2));
    let is_noisy = random.one_in(3);
    let width = 16 + 2 * random.below(80);
    let mut height = 16 + 2 * random.below(70);
    // uavs3d reads samples it never set where a patch has only eight rows.
    if has_filter && height.next_multiple_of(8) % 32 == 8 {
        height += 8;
    }
    let mut writer = Writer {
        random,
        decoder: Decoder::new(1),
        stream: Vec::new(),
        bits,
        references: Vec::new(),
        number: 0,
        has_filter,
        has_offsets,
        is_noisy,
    };
    writer.sequence(width, height);
    let sequence = writer.stream.clone();
    let output = &mut Output::default();
    writer.decoder.decode(&sequence, None, output).unwrap();
    let low_delay = writer.decoder.sequence.as_ref().unwrap().low_delay;
    writer.picture(PictureKind::Intra, 0);
    let mut time = 0;
    for _ in 0..3 {
        let others = match low_delay {
            true => 0,
            false => writer.random.below(3) as i32,
        };
        let last = time;
        time = last + 1 + others;
        let kind = match writer.random.below(8) {
            0 => PictureKind::Intra,
            1..5 => PictureKind::P,
            _ => PictureKind::B,
        };
        writer.picture(kind, time);
        for i in 0..others {
            writer.picture(PictureKind::B, last + 1 + i);
        }
    }
    writer.stream.extend([0, 0, 1, END]);
    writer.stream
}

/// Decodes a file with the program that an environment variable names.
fn reference(program: &str, path: &Path) -> Vec<u8> {
    let target = path.with_extension("yuv");
    // It would add to a file that is there.
    let _ = std::fs::remove_file(&target);
    let output = Command::new(program)
        .args(["-t", "1", "-l", "0", "-i"])
        .arg(path)
        .arg("-o")
        .arg(&target)
        .output()
        .expect("uavs3d should work");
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
        (decode(Codec::Avs3, &stream), reference(&program, path))
    });
}

#[test]
#[ignore = "needs uavs3d"]
fn random_avs3_matches_uavs3d() {
    compare("TRACER_UAVS3D", "avs3", 8);
}

#[test]
#[ignore = "needs uavs3d for 10 bits"]
fn random_avs3_with_10_bits_matches_uavs3d() {
    compare("TRACER_UAVS3D_10", "avs3-10", 10);
}
