//! Writes videos in the formats that record the screen with random contents.

use std::collections::HashMap;
use std::fs;
use std::ops::Range;

use super::random::{bytes, unpack};
use crate::Codec;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// Bytes that can be packed well in some places.
pub(crate) fn contents(random: &mut Random, count: usize) -> Vec<u8> {
    let mut data = Vec::new();
    while data.len() < count {
        let length = 1 + random.below(300) as usize;
        match random.below(4) {
            0 => data.extend(bytes(random, length / 4)),
            1 => data.resize(data.len() + length, 0),
            2 => data.resize(data.len() + length, random.below(256) as u8),
            _ => {
                let start = random.below(data.len() as u32 + 1) as usize;
                let end = data.len().min(start + length);
                data.extend_from_within(start..end);
            }
        }
    }
    data.truncate(count);
    data
}

/// Packs data as zlib does, but chooses everything at random.
#[derive(Default)]
struct Packer {
    /// What was packed before, which can be repeated.
    history: Vec<u8>,
    packed: Vec<u8>,
    /// How many bits of the last byte are used, or 0 for all.
    used: u32,
}

/// A byte, or a length and a distance.
enum Part {
    Byte(u8),
    Repeat(usize, usize),
}

/// Random lengths for the codes of some values. Each bit sequence has a meaning.
fn code_lengths(random: &mut Random, values: &[usize], count: usize, longest: u32) -> Vec<u32> {
    let mut lengths = vec![0];
    while lengths.len() < values.len() {
        let place = random.below(lengths.len() as u32) as usize;
        if lengths[place] < longest {
            lengths[place] += 1;
            lengths.push(lengths[place]);
        }
    }
    let mut all = vec![0; count];
    for &value in values {
        let place = random.below(lengths.len() as u32) as usize;
        all[value] = lengths.swap_remove(place);
    }
    all
}

/// The values that are used, and some more.
fn used(random: &mut Random, values: impl Iterator<Item = usize>, count: u32) -> Vec<usize> {
    let mut values: Vec<usize> = values.collect();
    values.extend((0..2 + random.below(8)).map(|_| random.below(count) as usize));
    // A single code would leave a gap.
    values.extend([0, 1]);
    values.sort_unstable();
    values.dedup();
    values
}

/// The code for a length or a distance, and the number of more bits with their value.
fn split(number: usize, step: usize) -> (usize, u32, u32) {
    if number < 2 * step {
        return (number, 0, 0);
    }
    let more = (number / step).ilog2();
    let code = step * more as usize + (number >> more);
    (code, more, (number % (1 << more)) as u32)
}

fn split_length(length: usize) -> (usize, u32, u32) {
    match length {
        258 => (285, 0, 0),
        _ => {
            let (code, count, more) = split(length - 3, 4);
            (257 + code, count, more)
        }
    }
}

impl Packer {
    /// Writes the least significant bit first.
    fn put(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.used == 0 {
                self.packed.push(0);
            }
            *self.packed.last_mut().unwrap() |= ((value >> bit & 1) << self.used) as u8;
            self.used = (self.used + 1) % 8;
        }
    }

    fn code(&mut self, lengths: &[u32], value: usize) {
        let length = lengths[value];
        assert!(length > 0);
        // Shorter codes come first, and then smaller values.
        let code: u32 = (lengths.iter().enumerate())
            .filter(|&(other, &l)| l > 0 && (l, other) < (length, value))
            .map(|(_, &l)| 1 << (15 - l))
            .sum();
        self.put(code.reverse_bits() >> 17, length);
    }

    fn header(&mut self) {
        self.packed.extend([0x78, 0x9c]);
    }

    /// Writes a block that is not compressed.
    fn store(&mut self, data: &[u8], is_last: bool) {
        self.put(is_last.into(), 3);
        self.used = 0;
        let size = data.len() as u16;
        self.packed.extend(size.to_le_bytes());
        self.packed.extend((!size).to_le_bytes());
        self.packed.extend(data);
        self.history.extend(data);
    }

    fn parts(&mut self, random: &mut Random, data: &[u8]) -> Vec<Part> {
        let start = self.history.len();
        self.history.extend(data);
        let all = &self.history;
        let mut last = HashMap::new();
        for at in start.saturating_sub(1 << 15)..start {
            last.insert(&all[at..all.len().min(at + 3)], at);
        }
        let mut parts = Vec::new();
        let mut at = start;
        while at < all.len() {
            let next = &all[at..all.len().min(at + 3)];
            let from = match random.below(4) {
                0 => at.checked_sub(1 + random.below(4) as usize),
                1 => None,
                _ => last.get(next).copied(),
            };
            let from = from.filter(|from| at - from <= 1 << 15);
            let same = from.map_or(0, |from| {
                let pairs = all[at..].iter().zip(&all[from..]);
                pairs.take(258).take_while(|(a, b)| a == b).count()
            });
            let length = match same {
                0..3 => 1,
                _ if random.one_in(3) => 3 + random.below(same as u32 - 2) as usize,
                _ => same,
            };
            parts.push(match from {
                Some(from) if length > 1 => Part::Repeat(length, at - from),
                _ => Part::Byte(all[at]),
            });
            for at in at..at + length {
                last.insert(&all[at..all.len().min(at + 3)], at);
            }
            at += length;
        }
        parts
    }

    fn block(&mut self, random: &mut Random, data: &[u8], is_last: bool) {
        if random.one_in(6) && data.len() < 1 << 16 {
            return self.store(data, is_last);
        }
        let parts = self.parts(random, data);
        self.put(is_last.into(), 1);
        let (values, distances) = if random.one_in(3) {
            self.put(1, 2);
            let lengths = [(8, 144), (9, 112), (7, 24), (8, 8)];
            let lengths = lengths.map(|(length, count)| vec![length; count]);
            (lengths.concat(), vec![5; 30])
        } else {
            self.put(2, 2);
            self.random_codes(random, &parts)
        };
        for part in parts {
            match part {
                Part::Byte(byte) => self.code(&values, byte.into()),
                Part::Repeat(length, distance) => {
                    let (code, count, more) = split_length(length);
                    self.code(&values, code);
                    self.put(more, count);
                    let (code, count, more) = split(distance - 1, 2);
                    self.code(&distances, code);
                    self.put(more, count);
                }
            }
        }
        self.code(&values, 256);
    }

    /// Chooses codes and writes their lengths.
    fn random_codes(&mut self, random: &mut Random, parts: &[Part]) -> (Vec<u32>, Vec<u32>) {
        let values = parts.iter().map(|part| match part {
            Part::Byte(byte) => usize::from(*byte),
            Part::Repeat(length, _) => split_length(*length).0,
        });
        let values = used(random, values.chain([256]), 286);
        let distances = parts.iter().filter_map(|part| match part {
            Part::Byte(_) => None,
            Part::Repeat(_, distance) => Some(split(distance - 1, 2).0),
        });
        let distances = used(random, distances, 30);
        let value_count = (values.last().unwrap() + 1).max(257);
        let distance_count = distances.last().unwrap() + 1;
        let values = code_lengths(random, &values, value_count, 15);
        let distances = code_lengths(random, &distances, distance_count, 15);

        let all = [&values[..], &distances].concat();
        // Each length, and how often it repeats with more bits.
        let mut steps = Vec::new();
        let mut at = 0;
        while at < all.len() {
            let same = all[at..].iter().take_while(|&&l| l == all[at]).count();
            let before = at > 0 && all[at - 1] == all[at];
            let (code, bits, range) = match all[at] {
                0 if same >= 11 && random.below(4) > 0 => (18, 7, 11..139),
                0 if same >= 3 && random.below(4) > 0 => (17, 3, 3..11),
                _ if before && same >= 3 && random.below(4) > 0 => (16, 2, 3..7),
                length => (length as usize, 0, 1..2),
            };
            let range: Range<usize> = range;
            let times = same.min(range.end - 1);
            steps.push((code, bits, (times - range.start) as u32));
            at += times;
        }
        let codes = used(random, steps.iter().map(|step| step.0), 19);
        let codes = code_lengths(random, &codes, 19, 7);
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let count = ORDER.iter().rposition(|&code| codes[code] > 0).unwrap() + 1;
        let count = count.max(4);
        self.put(value_count as u32 - 257, 5);
        self.put(distance_count as u32 - 1, 5);
        self.put(count as u32 - 4, 4);
        ORDER[..count]
            .iter()
            .for_each(|&code| self.put(codes[code], 3));
        for (code, bits, more) in steps {
            self.code(&codes, code);
            self.put(more, bits);
        }
        (values, distances)
    }

    /// Packs data in one or more blocks.
    fn pack(&mut self, random: &mut Random, data: &[u8], is_last: bool) {
        let mut data = data;
        while random.one_in(2) {
            let (first, rest) = data.split_at(random.below(data.len() as u32 + 1) as usize);
            self.block(random, first, false);
            data = rest;
        }
        self.block(random, data, is_last);
    }

    /// Ends the data with the checksum.
    fn finish(&mut self, data: &[u8]) -> Vec<u8> {
        let (mut low, mut high) = (1, 0);
        for &byte in data {
            low = (low + u32::from(byte)) % 65521;
            high = (high + low) % 65521;
        }
        self.used = 0;
        self.packed.extend((high << 16 | low).to_be_bytes());
        std::mem::take(&mut self.packed)
    }
}

pub(crate) fn zlib(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packer = Packer::default();
    packer.header();
    packer.pack(random, data, true);
    packer.finish(data)
}

/// Writes data of LZO that unpacks to this many random bytes.
pub(crate) fn lzo(random: &mut Random, size: usize) -> Vec<u8> {
    /// A length of which some bits are in the first byte.
    fn length(packed: &mut Vec<u8>, kind: u8, length: usize, largest: usize) {
        if length <= largest {
            packed.push(kind | length as u8);
            return;
        }
        packed.push(kind);
        let rest = length - largest - 1;
        packed.extend(vec![0; rest / 255]);
        packed.push((rest % 255 + 1) as u8);
    }
    let mut packed = Vec::new();
    let mut done = 0;
    if random.one_in(2) {
        let count = 1 + random.below(238.min(size as u32 / 2)) as usize;
        packed.push(17 + count as u8);
        packed.extend(bytes(random, count));
        done = count;
    }
    // How many new bytes came last. None means four or more.
    let mut new = Some(0);
    while done < size {
        let left = size - done;
        let is_end = left < 40;
        if new == Some(0) && !is_end && (done == 0 || random.one_in(3)) && packed.len() != done + 1
        {
            let most = (left - 20).min([20, 800][random.below(2) as usize]);
            let count = 4 + random.below(most as u32 - 3) as usize;
            length(&mut packed, 0, count - 3, 15);
            packed.extend(bytes(random, count));
            done += count;
            new = None;
            continue;
        }
        let trailing = if is_end { 0 } else { random.below(4) };
        let low = trailing as u8;
        let most = if is_end { left } else { left - 20 };
        let mut distance = |from: usize, most: usize| {
            let most = most.min(done);
            (from <= most).then(|| from + random.below((most - from + 1) as u32) as usize)
        };
        let short = distance(1, 1024);
        let middle = distance(0x801, 0xc00);
        let usual = distance(1, 0x800);
        let long = distance(1, 0x4000);
        let far = distance(0x4001, 0xbfff);
        let count = match (random.below(5), new) {
            (0, None) if middle.is_some() && !is_end => {
                let code = middle.unwrap() - 0x801;
                packed.extend([((code % 4) << 2) as u8 | low, (code / 4) as u8]);
                3
            }
            (0, Some(1..)) if !is_end => {
                let code = short.unwrap() - 1;
                packed.extend([((code % 4) << 2) as u8 | low, (code / 4) as u8]);
                2
            }
            (1 | 2, _) if !is_end => {
                let code = usual.unwrap() - 1;
                let count = 3 + random.below(6) as usize;
                let first = (count - 1) << 5 | (code % 8) << 2;
                packed.extend([first as u8 | low, (code / 8) as u8]);
                count
            }
            (kind, _) => {
                let most = if random.one_in(4) { most } else { most.min(40) };
                let count = match is_end {
                    true => left,
                    false => 3 + random.below(most as u32 - 2) as usize,
                };
                let (code, largest, first) = match far {
                    Some(far) if kind == 3 => {
                        let code = far - 0x4000;
                        (code, 7, 16 | (code >> 14) << 3)
                    }
                    _ => (long.unwrap() - 1, 31, 32),
                };
                length(&mut packed, first as u8, count - 2, largest);
                let word = ((code % 0x4000) << 2) as u16;
                packed.extend((word | u16::from(low)).to_le_bytes());
                count
            }
        };
        packed.extend(bytes(random, trailing as usize));
        done += count + trailing as usize;
        new = Some(trailing);
    }
    packed.extend([17, 0, 0]);
    packed
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_camstudio_matches_ffmpeg() {
    for_each_seed("camstudio.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (8 + random.below(90) as usize, 8 + random.below(90) as usize);
        let kinds = [(16, "rgb555"), (24, "bgr24"), (32, "bgr0")];
        let (bits, kind) = kinds[random.below(3) as usize];
        let pixel = bits / 8;
        let whole = (size.0 * pixel).next_multiple_of(4) * size.1;
        let short = size.0 / 4 * 4 * pixel * size.1;
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| {
                let is_key = number == 0 || random.one_in(4);
                let is_zlib = random.one_in(2);
                let packed = if is_zlib {
                    // What comes after the end is not known in the first picture.
                    let is_short = number > 0 && random.one_in(5);
                    let data = contents(random, if is_short { short } else { whole });
                    zlib(random, &data)
                } else {
                    lzo(random, whole)
                };
                let flags = u8::from(is_key) | u8::from(is_zlib) << 1 | 0x90;
                [vec![flags, 8 * random.below(2) as u8], packed].concat()
            })
            .collect();
        let file = avi_with_depth(*b"CSCD", bits, size, &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, kind);
        (decode_avi(Codec::CamStudio, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_zmbv_matches_ffmpeg() {
    for_each_seed("zmbv.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (4 + random.below(70) as usize, 4 + random.below(70) as usize);
        // FFmpeg leaves out the format 7 with 24 bits.
        let kinds = [
            (4, 1, "pal8"),
            (5, 2, "rgb555"),
            (6, 2, "rgb565"),
            (8, 4, "bgr0"),
        ];
        let (format, pixel, kind) = kinds[random.below(4) as usize];
        let (mut packer, mut is_packed, mut block) = (Packer::default(), false, (1, 1));
        let mut packets = Vec::new();
        for number in 0..1 + random.below(6) {
            let is_key = number == 0 || random.one_in(5);
            let has_colors = random.one_in(3);
            let mut packet = vec![u8::from(is_key) | u8::from(has_colors) << 1];
            let mut data = Vec::new();
            if is_key {
                let side = [20, 255][random.below(2) as usize];
                block = (4 + random.below(side - 3), 4 + random.below(side - 3));
                is_packed = random.below(4) > 0;
                packet.extend([0, 1, is_packed.into(), format, block.0 as u8, block.1 as u8]);
                packer = Packer::default();
                if is_packed {
                    packer.header();
                }
                data.extend(bytes(random, if format == 4 { 768 } else { 0 }));
                data.extend(contents(random, size.0 * size.1 * pixel));
            } else {
                if has_colors && format == 4 {
                    data.extend(contents(random, 768));
                }
                let (mut vectors, mut changes) = (Vec::new(), Vec::new());
                for y in (0..size.1).step_by(block.1 as usize) {
                    for x in (0..size.0).step_by(block.0 as usize) {
                        let range = [3, 63][random.below(2) as usize];
                        let changed = random.one_in(2);
                        let [across, down] = [0; 2].map(|_| (2 * random.signed(range)) as u8);
                        vectors.extend([across | u8::from(changed), down]);
                        if changed {
                            let across = (size.0 - x).min(block.0 as usize);
                            let down = (size.1 - y).min(block.1 as usize);
                            changes.extend(contents(random, across * down * pixel));
                        }
                    }
                }
                vectors.resize(vectors.len().next_multiple_of(4), 0);
                data.extend(vectors);
                data.extend(changes);
            }
            if is_packed {
                packer.pack(random, &data, false);
                packer.store(&[], false);
                packet.append(&mut packer.packed);
            } else {
                packet.extend(data);
            }
            packets.push(packet);
        }
        let file = avi_with_depth(*b"ZMBV", 8 * pixel, size, &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, kind);
        (decode_avi(Codec::Zmbv, &file), expected)
    });
}

/// An FLV file. Each packet starts with its first byte there.
fn flv(packets: &[Vec<u8>]) -> Vec<u8> {
    let mut file = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
    for (number, packet) in packets.iter().enumerate() {
        file.push(9);
        file.extend(&(packet.len() as u32).to_be_bytes()[1..]);
        file.extend([0, 0, 40 * number as u8, 0, 0, 0, 0]);
        file.extend(packet);
        file.extend((packet.len() as u32 + 11).to_be_bytes());
    }
    file
}

fn compare_flash(codec: Codec, name: &str) {
    let is_second = codec == Codec::FlashScreen2;
    for_each_seed(name, |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (4 + random.below(90) as usize, 4 + random.below(90) as usize);
        let sides = [
            16 * (1 + random.below(3) as usize),
            16 * (1 + random.below(3) as usize),
        ];
        // What was packed in each block of the last key frame.
        let mut known: Vec<Vec<u8>> = Vec::new();
        let mut packets = Vec::new();
        for number in 0..1 + random.below(6) {
            let is_first = number == 0;
            let is_key = is_first || random.one_in(5);
            let mut packet = match (is_second, is_key) {
                (true, true) => vec![0x16],
                (true, false) => vec![0x26],
                _ => Vec::new(),
            };
            for (side, all) in sides.into_iter().zip([size.0, size.1]) {
                packet.extend(((side / 16 - 1) << 12 | all).to_be_bytes().split_at(6).1);
            }
            if is_second {
                packet.push(0);
            }
            let (mut unpacked, mut place) = (Vec::new(), 0);
            for below in (0..size.1).step_by(sides[1]) {
                for x in (0..size.0).step_by(sides[0]) {
                    place += 1;
                    let width = sides[0].min(size.0 - x);
                    let mut rows = sides[1].min(size.1 - below);
                    if !is_key && random.one_in(3) {
                        packet.extend([0, 0]);
                        continue;
                    }
                    let mut block = Vec::new();
                    let (mut is_small, mut goes_on) = (false, false);
                    if is_second {
                        is_small = random.one_in(2);
                        goes_on = !is_key && random.one_in(2);
                        let has_rows = !is_first && random.one_in(2);
                        let flags = u8::from(is_small) << 4 | u8::from(has_rows) << 2;
                        block.push(flags | u8::from(goes_on));
                        if has_rows {
                            let first = random.below(rows as u32) as usize;
                            rows = 1 + random.below((rows - first) as u32) as usize;
                            block.extend([first as u8, rows as u8]);
                        }
                    }
                    let data: Vec<u8> = if is_small {
                        let pixels = contents(random, width * rows).into_iter();
                        pixels
                            .flat_map(|first| {
                                let second = (first > 127).then(|| random.below(256) as u8);
                                [Some(first), second].into_iter().flatten()
                            })
                            .collect()
                    } else {
                        contents(random, 3 * width * rows)
                    };
                    if goes_on {
                        let known = known[place - 1].clone();
                        let mut packer = Packer {
                            history: known.clone(),
                            ..Packer::default()
                        };
                        packer.pack(random, &data, true);
                        block.extend(packer.finish(&[known, data.clone()].concat()));
                    } else {
                        block.extend(zlib(random, &data));
                    }
                    packet.extend((block.len() as u16).to_be_bytes());
                    packet.extend(block);
                    unpacked.push(data);
                }
            }
            if is_key {
                known = unpacked;
            }
            packets.push(packet);
        }
        let file = avi_with_depth(*b"FSV1", 24, size, &[], &packets);
        // Only FLV files can have the second version.
        fs::write(
            path,
            if is_second {
                flv(&packets)
            } else {
                file.clone()
            },
        )
        .unwrap();
        let options: &[&str] = if is_second { &["-f", "flv"] } else { &[] };
        let expected = unpack(&ffmpeg(path, options), size.0 * size.1, "bgr24");
        fs::write(path, &file).unwrap();
        (decode_avi(codec, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_flash_screen_1_matches_ffmpeg() {
    compare_flash(Codec::FlashScreen1, "screen1.avi");
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_flash_screen_2_matches_ffmpeg() {
    compare_flash(Codec::FlashScreen2, "screen2.avi");
}
