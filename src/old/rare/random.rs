//! Writes videos with random contents.

use std::fs;

use super::super::{SmallBits, bytes, unpack, zlib};
use super::qpeg::{HEIGHTS, WIDTHS};
use super::{clearvideo, midivid_archive, midivid3, vqc};
use crate::Codec;
use crate::mjpeg::{usual_codes, usual_first_codes};
use crate::random::{BitWriter, Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

pub(crate) type Size = (usize, usize);

pub(crate) struct Video {
    pub(crate) fourcc: [u8; 4],
    pub(crate) bits: usize,
    pub(crate) size: Size,
    pub(crate) config: Vec<u8>,
    pub(crate) packets: Vec<Vec<u8>>,
    /// The name of FFmpeg for the pixels.
    pub(crate) kind: &'static str,
}

impl Video {
    pub(crate) fn new(size: Size, packets: Vec<Vec<u8>>, kind: &'static str) -> Video {
        Video {
            fourcc: *b"RARE",
            bits: 24,
            size,
            config: Vec::new(),
            packets,
            kind,
        }
    }
}

pub(crate) fn compare(codec: Codec, name: &str, write: fn(&mut Random) -> Video) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let video = write(&mut Random::new(seed));
        let file = avi_with_depth(
            video.fourcc,
            video.bits,
            video.size,
            &video.config,
            &video.packets,
        );
        fs::write(path, &file).unwrap();
        let options = [
            "-cpuflags",
            "0",
            "-r",
            "15",
            "-c:v",
            name,
            "-idct",
            "simple",
        ];
        let mut expected = ffmpeg(path, &options);
        if !video.kind.starts_with("yuv") {
            expected = unpack(&expected, video.size.0 * video.size.1, video.kind);
        }
        (decode_avi(codec, &file), expected)
    });
}

/// A size with sides that are a multiple of `multiple`.
pub(crate) fn size(random: &mut Random, multiple: usize) -> Size {
    let most = (100 / multiple) as u32;
    let mut side = || multiple * (1 + random.below(most) as usize);
    (side(), side())
}

pub(crate) fn word(value: usize) -> [u8; 2] {
    (value as u16).to_le_bytes()
}

/// How many pixels come next.
pub(crate) fn some(random: &mut Random, most: usize) -> usize {
    1 + random.below(most as u32) as usize
}

/// Bytes as Microsoft RLE has them. Without `can_skip` all rows are whole.
fn runs(random: &mut Random, width: usize, height: usize, can_skip: bool) -> Vec<u8> {
    let mut data = Vec::new();
    let mut row = 0;
    while row < height {
        let mut x = 0;
        while x < width {
            let count = some(random, (width - x).min(255));
            match random.below(if can_skip { 4 } else { 2 }) {
                0 => data.extend([count as u8, random.below(256) as u8]),
                1 if count > 2 => {
                    data.extend([0, count as u8]);
                    data.extend(bytes(random, count.next_multiple_of(2)));
                }
                1 => (0..count).for_each(|_| data.extend([1, random.below(256) as u8])),
                2 if x + count < width => {
                    let up = random.below(3).min((height - 1 - row) as u32);
                    data.extend([0, 2, count as u8, up as u8]);
                    row += up as usize;
                }
                _ => break,
            }
            x += count;
        }
        row += 1;
        if row < height {
            data.extend([0, 0]);
        }
    }
    data.extend([0, 1]);
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_autodesk_matches_ffmpeg() {
    compare(Codec::AutodeskRle, "aasc", |random| {
        let (width, height) = size(random, 1);
        let count = some(random, 3);
        let row = width * count;
        let is_bare = random.one_in(3);
        let packets = (0..some(random, 4)).map(|number| {
            let can_skip = number > 0;
            if is_bare {
                // FFmpeg wants four bytes.
                let mut data = runs(random, row, height, can_skip);
                data.resize(data.len().max(4), 0);
                return data;
            }
            if random.one_in(3) {
                let stride = row.next_multiple_of(if count == 1 { 2 } else { 4 });
                return [vec![0; 4], bytes(random, stride * height)].concat();
            }
            [vec![1, 0, 0, 0], runs(random, row, height, can_skip)].concat()
        });
        let packets = packets.collect();
        Video {
            fourcc: if is_bare { *b"AAS4" } else { *b"AASC" },
            bits: 8 * count,
            config: if count == 1 {
                bytes(random, 1024)
            } else {
                Vec::new()
            },
            ..Video::new(
                (width, height),
                packets,
                ["pal8", "rgb555", "bgr24"][count - 1],
            )
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_arbc_matches_ffmpeg() {
    compare(Codec::Arbc, "arbc", |random| {
        let (width, height) = match random.one_in(8) {
            true => (300 + some(random, 300), 300 + some(random, 300)),
            false => size(random, 1),
        };
        let packets = (0..some(random, 4)).map(|number| {
            let segments = some(random, 6);
            let mut data = bytes(random, 8);
            data.extend(word(segments));
            for segment in 0..segments {
                data.extend(bytes(random, 6));
                // The first color is everywhere.
                let is_first = number == 0 && segment == 0;
                let sides = if is_first { 16 } else { random.below(32) };
                data.push(sides as u8);
                for (bit, side) in [(4, 1024), (3, 256), (2, 64), (1, 16), (0, 4)] {
                    if sides >> bit & 1 == 0 {
                        continue;
                    }
                    let tiles = [width, height].map(|size| size / side + 1);
                    let count = match is_first {
                        true => 1,
                        false => random.below((tiles[0] * tiles[1]).min(20) as u32),
                    };
                    data.extend(word(count as usize));
                    for _ in 0..count {
                        let [x, y] = tiles.map(|count| random.below(count as u32) as u8);
                        data.extend([y, x]);
                        data.extend(if is_first {
                            vec![255; 2]
                        } else {
                            bytes(random, 2)
                        });
                    }
                }
            }
            data
        });
        Video::new((width, height), packets.collect(), "rgb24")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_deluxe_paint_matches_ffmpeg() {
    compare(Codec::DeluxePaint, "anm", |random| {
        let (width, height) = size(random, 1);
        let packets = (0..some(random, 4)).map(|number| {
            let mut data = vec![0x42, 0, 0, 0];
            let mut left = width * height;
            let kinds = if number == 0 { 4 } else { 7 };
            while left > 0 {
                let count = match random.one_in(4) {
                    true => some(random, left.min(0x3fff)),
                    false => some(random, left.min(127)),
                };
                let short = count.min(127);
                let color = random.below(256) as u8;
                let done = match random.below(kinds) {
                    0 => {
                        data.extend([0, short as u8, color]);
                        short
                    }
                    1 => {
                        data.push(short as u8);
                        data.extend(bytes(random, short));
                        short
                    }
                    2 => {
                        data.push(0x80);
                        data.extend(word(3 << 14 | count));
                        data.push(color);
                        count
                    }
                    3 => {
                        data.push(0x80);
                        data.extend(word(2 << 14 | count));
                        data.extend(bytes(random, count));
                        count
                    }
                    4 => {
                        data.push(0x80 | short as u8);
                        short
                    }
                    5 => {
                        data.push(0x80);
                        data.extend(word(count));
                        count
                    }
                    _ if random.one_in(5) => {
                        data.extend([0x80, 0, 0]);
                        break;
                    }
                    _ => 0,
                };
                left -= done;
            }
            data.resize(data.len().max(7), 0);
            data
        });
        let packets = packets.collect();
        Video {
            config: bytes(random, 128 + 1024),
            ..Video::new((width, height), packets, "pal8")
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_escape_124_matches_ffmpeg() {
    compare(Codec::Escape124, "escape124", |random| {
        let (width, height) = size(random, 8);
        let count = width * height / 64;
        let packets = (0..some(random, 4)).map(|number| {
            let mut bits = SmallBits::default();
            let lists = if number == 0 { 7 } else { random.below(8) };
            let is_same = number > 0 && random.one_in(6);
            let flags = lists << 17 | random.below(2) << 16 | 0x80_0000;
            bits.put(if is_same { flags } else { flags | 4 }, 32);
            bits.put(0, 32);
            for list in (0..3).filter(|list| lists >> list & 1 == 1) {
                let length = if list == 2 {
                    let length = some(random, 300);
                    bits.put(length as u32, 20);
                    length
                } else {
                    let size = random.below([6, 3][list]);
                    bits.put(size, 4);
                    [1, count][list] << size
                };
                for _ in 0..length {
                    bits.put(random.below(1 << 17), 17);
                    bits.put(random.below(1 << 17), 17);
                }
            }
            // Any bits have a meaning.
            (0..count * 100 + 100).for_each(|_| bits.put(random.below(256), 8));
            bits.bytes
        });
        Video::new((width, height), packets.collect(), "rgb555")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_escape_130_matches_ffmpeg() {
    compare(Codec::Escape130, "escape130", |random| {
        let (width, height) = size(random, 2);
        let count = width * height / 4;
        let packets = (0..some(random, 4)).map(|number| {
            let mut bits = SmallBits::default();
            (0..4).for_each(|_| bits.put(random.below(1 << 30), 32));
            let can_skip = number > 0 && !random.one_in(4);
            let mut at = 0;
            while at < count {
                if can_skip && random.one_in(3) {
                    let most = if random.one_in(4) { 600 } else { 9 };
                    let skip = some(random, (count - at).min(most));
                    bits.put(0, 1);
                    match skip {
                        ..8 => bits.put(skip as u32, 3),
                        8..263 => bits.put((skip as u32 - 7) << 3, 11),
                        _ => bits.put((skip as u32 - 262) << 11, 26),
                    }
                    at += skip;
                    if at == count {
                        break;
                    }
                } else {
                    bits.put(1, 1);
                }
                at += 1;
                match random.below(4) {
                    0 => {
                        bits.put(1, 1);
                        bits.put(random.below(54), 6);
                        bits.put(random.below(128), 7);
                    }
                    1 => bits.put(6 | random.below(64) << 3, 9),
                    2 => bits.put(2 | random.below(8) << 3, 6),
                    _ => bits.put(0, 2),
                }
                match random.below(3) {
                    0 => bits.put(3 | random.below(1 << 10) << 2, 12),
                    1 => bits.put(1 | random.below(8) << 2, 5),
                    _ => bits.put(0, 1),
                }
            }
            // FFmpeg wants some bits behind the last block.
            bits.bytes.push(0);
            bits.bytes
        });
        Video::new((width, height), packets.collect(), "yuv420p")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_ultimotion_matches_ffmpeg() {
    compare(Codec::UltiMotion, "ultimotion", |random| {
        let (width, height) = size(random, 8);
        let count = width * height / 64;
        let packets = (0..some(random, 4)).map(|number| {
            let mut data = Vec::new();
            let (mut is_exact, mut has_colors, mut once, mut at) = (false, false, false, 0);
            while at < count {
                match random.below(30) {
                    0 => {
                        is_exact = !is_exact;
                        data.extend([0x70, u8::from(is_exact)]);
                    }
                    1 => {
                        once = true;
                        data.push(0x71);
                    }
                    2 => {
                        has_colors = !has_colors;
                        data.push(0x72);
                    }
                    3 if number > 0 => {
                        let skip = random.below(20);
                        data.extend([0x74, skip as u8]);
                        if at + (skip as usize) < count {
                            at += skip as usize;
                        }
                    }
                    4 if number > 0 && random.one_in(4) => break,
                    _ => {
                        let code = loop {
                            let code = random.below(256) as u8;
                            let parts = [6, 4, 2, 0].map(|shift| code >> shift & 3);
                            if code & 0xf8 != 0x70 && (number > 0 || !parts.contains(&0)) {
                                break code;
                            }
                        };
                        data.push(code);
                        let has_own = has_colors || once;
                        once = false;
                        if !has_own && code != 0 {
                            data.push(random.below(256) as u8);
                        }
                        for shift in [6, 4, 2, 0] {
                            let size = match (code >> shift & 3, is_exact) {
                                (0, _) => continue,
                                (1, _) => 1,
                                (2, true) => 3,
                                (2, false) => 2,
                                (_, true) => 12,
                                _ => 4,
                            };
                            data.extend(bytes(random, size + usize::from(has_own)));
                        }
                        at += 1;
                    }
                }
            }
            data.push(0x73);
            data
        });
        Video::new((width, height), packets.collect(), "yuv410p")
    });
}

/// Bits of KMVC between the bytes.
struct Flags {
    data: Vec<u8>,
    place: usize,
    left: u32,
}

impl Flags {
    fn load(&mut self) {
        self.place = self.data.len();
        self.data.push(0);
        self.left = 8;
    }

    fn put(&mut self, flag: bool) {
        self.left -= 1;
        self.data[self.place] |= u8::from(flag) << self.left;
        if self.left == 0 {
            self.load();
        }
    }

    /// Writes a square of 4x4 or 2x2 pixels at a place.
    fn part(&mut self, random: &mut Random, is_intra: bool, x: usize, y: usize, side: usize) {
        if random.one_in(3) {
            self.put(true);
            if side == 2 {
                self.data.extend(bytes(random, 4));
                return;
            }
            for part in 0..4 {
                self.part(random, is_intra, x + part % 2 * 2, y + part / 2 * 2, 2);
            }
            return;
        }
        self.put(false);
        let value = random.below(256) as u8;
        let (right, down) = (i32::from(value & 15), i32::from(value >> 4));
        let (right, down) = match is_intra {
            true => (-right, -down),
            false => (right - 8, down - 8),
        };
        let from = (y as i32 + down) * 320 + x as i32 + right;
        let most = 320 * (201 - side as i32) - side as i32;
        let is_copy = random.one_in(2) && (0..=most).contains(&from);
        self.put(is_copy);
        self.data.push(value);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_kmvc_matches_ffmpeg() {
    compare(Codec::Kmvc, "kmvc", |random| {
        let (width, height) = match random.one_in(8) {
            true => (320, 200),
            false => size(random, 1),
        };
        let mut config = bytes(random, 12);
        let colors = random.below(256) as usize;
        config[10..].copy_from_slice(&word(colors));
        if random.one_in(2) {
            config.extend(bytes(random, 1024));
        }
        let packets = (0..some(random, 5)).map(|_| {
            let kind = [0, 1, 3, 4, 4][random.below(5) as usize];
            let has_palette = random.one_in(3);
            let header = (random.below(2) as u8) << 7 | u8::from(has_palette) << 6 | kind;
            let mut data = vec![header];
            if has_palette {
                // A 127 here would mean something else.
                data.push(random.below(127) as u8);
                let rest = 3 * colors;
                data.extend(bytes(random, rest.saturating_sub(1)));
                data.truncate(1 + rest);
            } else if kind < 2 && random.one_in(2) {
                data.extend([127, 0, 0]);
                data.extend(bytes(random, 127 * 4));
                return data;
            }
            data.push(8);
            if kind < 2 {
                return data;
            }
            let (is_intra, left) = (kind == 3, 8);
            let mut flags = Flags {
                data,
                place: 0,
                left,
            };
            flags.load();
            for y in (0..height).step_by(8) {
                for x in (0..width).step_by(8) {
                    if random.one_in(2) {
                        flags.put(true);
                        for part in 0..4 {
                            flags.part(random, is_intra, x + part % 2 * 4, y + part / 2 * 4, 4);
                        }
                        continue;
                    }
                    flags.put(false);
                    let is_copy = !is_intra && random.one_in(2);
                    if !is_intra {
                        flags.put(is_copy);
                    }
                    if !is_copy {
                        flags.data.push(random.below(256) as u8);
                    }
                }
            }
            // FFmpeg wants something behind the last block.
            flags.data.push(0);
            flags.data
        });
        let packets = packets.collect();
        Video {
            config,
            ..Video::new((width, height), packets, "pal8")
        }
    });
}

/// Writes a number that is not 0 as JPEG does.
fn put_number(bits: &mut BitWriter, value: i32, size: u32) {
    let value = if value < 0 { value - 1 } else { value };
    bits.put(value as u32 & ((1 << size) - 1), size);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_lead_matches_ffmpeg() {
    compare(Codec::Lead, "lead", |random| {
        // The kind without numbers is left out, because FFmpeg makes a mistake in the last rows.
        let kinds = [6, 0x8000, 0x1000, 0x1006, 0x2000, 0x2006];
        let kind = kinds[random.below(6) as usize];
        let (is_small, has_fields) = (kind & 0x2000 != 0, kind & 0x1006 > 0x1000);
        let (width, height) = match has_fields || kind == 0x2006 {
            true => size(random, 32),
            false => size(random, 1),
        };
        let side = if is_small { 8 } else { 16 };
        let blocks: &[usize] = match kind {
            0x2000 | 0x2006 => &[0, 1, 2],
            0x1000 | 0x1006 => &[0, 0, 0, 0, 1, 2],
            _ => &[0, 0, 1, 2],
        };
        let codes = [false, true].map(|is_chroma| {
            [
                usual_first_codes(is_chroma).unwrap(),
                usual_codes(is_chroma).unwrap(),
            ]
        });
        let packets = (0..some(random, 2)).map(|_| {
            let mut bits = BitWriter::default();
            let mut last = [0; 3];
            for _ in 0..width.div_ceil(side) * height.div_ceil(side) {
                for &index in blocks {
                    let [first, others] = &codes[index.min(1)];
                    let new = random.signed(100);
                    let change: i32 = new - last[index];
                    last[index] = new;
                    let size = 32 - change.unsigned_abs().leading_zeros();
                    bits.code(first, size as u16);
                    if size > 0 {
                        put_number(&mut bits, change, size);
                    }
                    let mut at = 1;
                    while at < 64 {
                        if random.one_in(5) {
                            bits.code(others, 0);
                            break;
                        }
                        let zeros = random.below(16.min(64 - at));
                        let value = match zeros {
                            15 if random.one_in(2) => 0,
                            _ => [1, -1][random.below(2) as usize] * some(random, 30) as i32,
                        };
                        let size = 32 - value.unsigned_abs().leading_zeros();
                        bits.code(others, (zeros << 4 | size) as u16);
                        if size > 0 {
                            put_number(&mut bits, value, size);
                        }
                        at += zeros + 1;
                    }
                }
            }
            while !bits.is_aligned() {
                bits.flag(true);
            }
            let mut data = bytes(random, 4);
            data.extend(word(kind));
            data.extend(word(some(random, 150)));
            for byte in bits.bytes {
                data.push(byte ^ 0x80);
                if byte == 255 {
                    data.push(0x80);
                }
            }
            data
        });
        let packets = packets.collect();
        Video {
            config: vec![0; 20],
            ..Video::new(
                (width, height),
                packets,
                if is_small { "yuv444p" } else { "yuv420p" },
            )
        }
    });
}

/// Compresses data as MidiVid does.
fn shrink(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let (mut all, mut at) = (Vec::new(), 0);
    while at < data.len() {
        let place = all.len();
        all.extend([0; 2]);
        for bit in 0..16 {
            if at == data.len() {
                break;
            }
            let tries = (0..20).map(|_| {
                let distance = some(random, at.clamp(1, 4095));
                let Some(start) = at.checked_sub(distance) else {
                    return (0, 0);
                };
                let pairs = data[at..].iter().zip(&data[start..]);
                (pairs.take(18).take_while(|(a, b)| a == b).count(), distance)
            });
            let (count, distance) = tries.max().unwrap();
            if count < 3 {
                all.push(data[at]);
                at += 1;
                continue;
            }
            all[place + bit / 8] |= 1 << (bit % 8);
            all.extend([
                (distance >> 4 & 0xf0) as u8 | (count - 3) as u8,
                distance as u8,
            ]);
            at += count;
        }
    }
    // FFmpeg stops if there are fewer than three bytes, and what comes behind does not matter.
    all.extend([0; 3]);
    all
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_midivid_matches_ffmpeg() {
    compare(Codec::MidiVid, "mvdv", |random| {
        let size @ (width, height) = size(random, 4);
        let packets = (0..some(random, 4)).map(|number| {
            let is_whole = number == 0 || random.one_in(4);
            let most = if random.one_in(2) { 512 } else { 30 };
            let count = some(random, most);
            let mut data = Vec::new();
            data.extend(word(count));
            data.extend(word(usize::from(is_whole)));
            let mut blocks = width * height / 4;
            if !is_whole {
                let stride = width.next_multiple_of(32) / 4;
                let mut mask = bytes(random, stride * (height / 4) / 8);
                // Only what stands for a block counts.
                let all = (0..height / 4 * width / 4)
                    .map(|at| at / (width / 4) * stride + at % (width / 4));
                blocks = 4 * all.filter(|at| mask[at / 8] >> (at % 8) & 1 == 1).count();
                data.extend((blocks as u32).to_le_bytes());
                data.append(&mut mask);
            }
            data.extend(bytes(random, 12 * count));
            let mut number = || random.below(count as u32);
            let numbers: Vec<_> = (0..blocks).map(|_| number()).collect();
            if count > 256 {
                // The last bits can be missing, and then they are 0.
                let size = (blocks + if is_whole { 0 } else { 7 }) / 8;
                let bits = (0..size).map(|at| {
                    let eight =
                        (0..8).map(|bit| numbers.get(8 * at + 7 - bit).map_or(0, |n| n >> 8));
                    eight.fold(0, |byte, bit| byte << 1 | bit as u8)
                });
                data.extend(bits);
            }
            data.extend(numbers.iter().map(|&number| number as u8));
            let is_small = random.one_in(2);
            let header = [vec![0; 8], vec![u8::from(!is_small), 0, 0, 0]].concat();
            let data = match is_small {
                true => shrink(random, &data),
                false => data,
            };
            [header, data].concat()
        });
        Video::new(size, packets.collect(), "yuv444p")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_qpeg_matches_ffmpeg() {
    compare(Codec::Qpeg, "qpeg", |random| {
        let size @ (width, height) = size(random, 1);
        let packets = (0..some(random, 5)).map(|number| {
            let is_whole = number == 0 || random.one_in(4);
            let kind = if is_whole { 16 } else { random.below(3) as u8 };
            let mut data = bytes(random, 4 + 128 + 1);
            data.push(kind);
            let mut left = width * height;
            while left > 0 {
                let count = match random.one_in(4) {
                    true => some(random, left),
                    false => some(random, left.min(32)),
                };
                let long = count.to_be_bytes();
                let less = |by: usize| (count - by).to_be_bytes();
                if is_whole {
                    let is_run = random.one_in(2) && count > 1;
                    let code = match (is_run, count) {
                        (true, ..18) => vec![0xe0 | less(2)[7]],
                        (true, ..2050) => vec![0xf0 | less(2)[6], less(2)[7]],
                        (true, _) => vec![0xf8, less(2)[6], less(2)[7]],
                        (_, ..129) => vec![less(1)[7]],
                        _ => vec![0x80 | less(1)[6], less(1)[7]],
                    };
                    data.extend(code);
                    data.extend(bytes(random, if is_run { 1 } else { count }));
                    left -= count;
                    continue;
                }
                if kind > 0 && random.one_in(4) {
                    let code = random.below(16) as usize;
                    let (x, y) = (random.signed(7), random.signed(7));
                    // FFmpeg leaves out blocks from outside the picture, and warns about them.
                    let place = [(width * height - left) % width, (left - 1) / width];
                    let [column, row] = place.map(|at| at as i32);
                    let (wide, high) = (WIDTHS[code] as i32, HEIGHTS[code] as i32);
                    let is_inside = column + x.min(0) >= 0
                        && column + x.max(0) + wide <= width as i32
                        && row - y.max(0) - high >= 0
                        && row - y < height as i32;
                    if kind == 2 || is_inside {
                        data.push(0xf0 | code as u8);
                    }
                    if kind == 1 && is_inside {
                        data.push(((x & 15) << 4 | y & 15) as u8);
                    }
                }
                let most = if kind > 0 { 16 } else { 32 };
                let done = match random.below(6) {
                    0 if (2..=most).contains(&count) => {
                        data.extend([0xe0 | (count - 1) as u8, random.below(256) as u8]);
                        count
                    }
                    1 if count <= 32 => {
                        data.push(0xc0 | (count - 1) as u8);
                        data.extend(bytes(random, count));
                        count
                    }
                    2 if (320..576).contains(&count) => {
                        data.extend([0x81, (count - 320) as u8]);
                        count
                    }
                    3 if (64..320).contains(&count) => {
                        data.extend([0x80, (count - 64) as u8]);
                        count
                    }
                    4 if (2..64).contains(&count) => {
                        data.push(0x80 | long[7]);
                        count
                    }
                    _ => {
                        data.push(random.below(128) as u8);
                        1
                    }
                };
                left -= done;
            }
            data.push(if is_whole { 0xfc } else { 0xe0 });
            data
        });
        let packets = packets.collect();
        Video {
            config: bytes(random, 1024),
            ..Video::new(size, packets, "pal8")
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_rivatuner_matches_ffmpeg() {
    compare(Codec::RivaTuner, "rtv1", |random| {
        let (width, height) = size(random, 1);
        let count = width.div_ceil(4) * height.div_ceil(4);
        let packets = (0..some(random, 3)).map(|_| {
            let has_short = random.one_in(2);
            let mut data = b"DXT1".to_vec();
            for value in [usize::from(has_short), width, height] {
                data.extend((value as u32).to_le_bytes());
            }
            let mut at = 0;
            while at < count {
                at += 1;
                match random.below(4) {
                    0 => data.extend([1, 0, 255, 255].into_iter().chain(bytes(random, 48))),
                    1 => {
                        let run = some(random, 20);
                        data.extend([0; 2]);
                        data.extend(word(run));
                        at += run - 1;
                    }
                    2 => {
                        let color = bytes(random, 2);
                        data.extend([&color[..], &color].concat());
                        if !has_short {
                            data.extend(bytes(random, 4));
                        }
                    }
                    _ => {
                        // The first color is odd and the second one even, so this is nothing else.
                        let mut block = bytes(random, 8);
                        block[0] |= 1;
                        block[2] &= 0xfe;
                        data.extend(block);
                    }
                }
            }
            data.resize(data.len().max(22), 0);
            data
        });
        Video::new((width, height), packets.collect(), "bgr0")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vqc_matches_ffmpeg() {
    compare(Codec::Vqc, "vqc", |random| {
        // With other widths, FFmpeg leaves old values at the end of the chroma rows.
        let (width, height) = (size(random, 32).0, size(random, 4).1);
        let packets = (0..some(random, 3)).map(|_| {
            let mut bits = BitWriter::default();
            for byte in [10, 0, 0, 0] {
                bits.put(byte, 8);
            }
            bits.put(random.below(1 << 24), 24);
            for _ in 0..width * height * 3 / 64 {
                bits.put(random.below(1 << 16), 16);
                let mut left = 30;
                while left > 0 && !random.one_in(20) {
                    let (code, length, value) = vqc::CODES[random.below(16) as usize];
                    if value == 0x106 {
                        continue;
                    }
                    bits.put(code, length.into());
                    match value {
                        0x104 => bits.put(random.below(256), 8),
                        0x105 => bits.put(random.below(64), 6),
                        _ => {}
                    }
                    left -= match value {
                        0x100..0x104 => i32::from(value) - 0xfd,
                        _ => 1,
                    };
                }
                bits.put(2, 2);
            }
            bits.put(0, 8);
            bits.bytes
        });
        Video::new((width, height), packets.collect(), "yuv420p")
    });
}

/// Writes a random tree, and returns how long its codes are.
fn put_tree(random: &mut Random, bits: &mut BitWriter, depth: u32, leaves: usize) -> u32 {
    bits.flag(leaves > 1);
    if leaves == 1 {
        return depth;
    }
    let left = some(random, leaves - 1);
    let sides = [left, leaves - left].map(|leaves| put_tree(random, bits, depth + 1, leaves));
    sides[0].max(sides[1])
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_motion_pixels_matches_ffmpeg() {
    compare(Codec::MotionPixels, "motionpixels", |random| {
        let (width, height) = match random.one_in(20) {
            true => (300 + some(random, 100), 300),
            false => size(random, 1),
        };
        let config = vec![4 + random.below(2) as u8, 2 * random.below(2) as u8];
        let place_bits = (width * height).ilog2() + 1;
        let packets = (0..some(random, 5)).map(|number| {
            let mut bits = BitWriter::default();
            let mut has_first = false;
            for has_color in [false, true] {
                if !has_color && config[1] == 0 {
                    continue;
                }
                // There is nothing to keep at the start.
                let most = if has_color || number > 0 { 8 } else { 1 };
                let counts = [random.below(most), random.below(most)];
                counts.iter().for_each(|&count| bits.put(count, 12));
                for (count, side) in counts.into_iter().zip([8, 4]) {
                    for _ in 0..count {
                        let place = random.below((width * height) as u32);
                        bits.put(place, place_bits);
                        let most = if random.one_in(2) { 1 << side } else { 8 };
                        let wide = random.below(most);
                        if place == 0 {
                            // FFmpeg keeps a byte of this.
                            has_first = (wide as usize + 1).min(width) != 256;
                        }
                        bits.put(wide, side);
                        bits.put(random.below(most), side);
                        if has_color {
                            bits.put(random.below(1 << 15), 15);
                        }
                    }
                }
            }
            let count = if number == 0 {
                1 + random.below(15)
            } else {
                random.below(16)
            };
            bits.put(count, 4);
            if count > 0 {
                if !has_first {
                    bits.put(random.below(1 << 15), 15);
                }
                let mut tree = BitWriter::default();
                let depth = put_tree(random, &mut tree, 0, count as usize);
                if count > 1 {
                    bits.put(depth, 4);
                }
                (0..count).for_each(|_| bits.put(random.below(15), 4));
                if count > 1 {
                    let length = tree.len();
                    for at in 0..length {
                        bits.flag(tree.bytes[at / 8] >> (7 - at % 8) & 1 == 1);
                    }
                }
                bits.put(1, 18);
                bits.put(0, 18);
            }
            // Any bits are codes.
            (0..width * height * 2 + 500).for_each(|_| bits.put(random.below(256), 8));
            while !bits.len().is_multiple_of(32) {
                bits.flag(false);
            }
            let words = bits.bytes.as_chunks().0.iter();
            words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect()
        });
        let packets = packets.collect();
        Video {
            config,
            ..Video::new((width, height), packets, "rgb555")
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_midivid_archive_matches_ffmpeg() {
    compare(Codec::MidiVidArchive, "mvha", |random| {
        let (width, height) = (size(random, 2).0, size(random, 1).1);
        let count = 2 * width * height;
        let packets = (0..some(random, 3)).map(|_| {
            if random.one_in(3) {
                let samples = bytes(random, count);
                let data = zlib(random, &samples);
                return [&b"VYZL"[..], &[1, 0, 0, 0], &data].concat();
            }
            let mut bits = BitWriter::default();
            bits.put(random.below(1 << 24), 24);
            let most = if random.one_in(2) { 255 } else { 6 };
            let first = random.below(256) as u8;
            let values = some(random, most);
            bits.put(first.into(), 8);
            bits.put(values as u32 - 1, 8);
            let mut counts = Vec::new();
            let mut value = first;
            while counts.len() < values {
                // Many are the same.
                let count = match random.below(3) {
                    0 if values < 200 => 0,
                    1 => random.below(4096),
                    _ => random.below(8),
                };
                bits.flag(count > 7);
                bits.put(count, if count > 7 { 12 } else { 3 });
                if count > 0 {
                    counts.push((value, count));
                }
                value = value.wrapping_add(1);
            }
            let codes = midivid_archive::codes(&counts);
            for _ in 0..count {
                let (code, length, _) = codes[random.below(codes.len() as u32) as usize];
                bits.put(code, length.into());
            }
            // FFmpeg wants a bit for each sample, and this is always enough.
            (0..16).for_each(|_| bits.put(0, 8));
            [&b"YFUH"[..], &[1, 0, 0, 0], &bits.bytes].concat()
        });
        Video::new((width, height), packets.collect(), "yuv422p")
    });
}

/// Writes numbers as MidiVid 3.0 has them.
fn put_numbers(random: &mut Random, bits: &mut BitWriter, numbers: &[i32]) {
    let codes = midivid3::codes();
    let mut at = 0;
    while at < numbers.len() {
        let zeros = numbers[at..].iter().take_while(|number| **number == 0);
        let zeros = zeros.count().min(some(random, 72));
        if zeros > 0 {
            bits.code(&codes, 0);
            bits.flag(zeros > 8);
            match zeros {
                9.. => bits.put(zeros as u32 - 9, 6),
                _ => bits.put(zeros as u32 - 1, 3),
            }
            at += zeros;
            continue;
        }
        let value = numbers[at].unsigned_abs();
        let size = value.ilog2();
        bits.code(&codes, size as u16 + 1);
        bits.flag(numbers[at] < 0);
        bits.put(value - (1 << size), size);
        at += 1;
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_midivid_3_matches_ffmpeg() {
    compare(Codec::MidiVid3, "mv30", |random| {
        let (width, height) = size(random, 16);
        let packets = (0..some(random, 4)).map(|number| {
            let is_key = number == 0 || random.one_in(4);
            let quality = some(random, 100) as i32;
            let more = random.signed(20);
            // FFmpeg does not limit blocks with a single value, so they stay in the range.
            let weight = [quality, quality + more].map(|quality| midivid3::weights(quality)[0][0]);
            let most = 4000 / weight[0].max(weight[1]);
            let (mut flags, mut kinds) =
                (vec![0u8; (width * height / 1024).div_ceil(1)], Vec::new());
            flags.resize((width * height / 256).div_ceil(4), 0);
            let (mut vectors, mut rows) = (Vec::new(), Vec::new());
            for block in 0..width * height / 256 {
                let (x, y) = (block % (width / 16) * 16, block / (width / 16) * 16);
                if x == 0 {
                    rows.push((Vec::new(), [0; 3]));
                }
                let (numbers, firsts) = rows.last_mut().unwrap();
                let flag = if is_key { 0 } else { random.below(4) as u8 };
                flags[block / 4] |= (flag & 1 | flag << 3 & 16) << (block % 4);
                if flag & 1 == 1 {
                    for (at, size) in [(x, width), (y, height)] {
                        let to = random.below((size - 15) as u32) as i32;
                        vectors.push(if random.one_in(3) { 0 } else { to - at as i32 });
                    }
                }
                if flag == 3 {
                    continue;
                }
                for part in 0..6usize {
                    let kind = random.below(4) as u8;
                    kinds.push(kind);
                    if kind == 0 {
                        continue;
                    }
                    let first = &mut firsts[part.saturating_sub(3)];
                    let new = random.signed(most);
                    numbers.push(new - *first);
                    *first = new;
                    for _ in 0..[0, 0, 3, 63][usize::from(kind)] {
                        numbers.push(if random.one_in(3) {
                            random.signed(20)
                        } else {
                            0
                        });
                    }
                }
            }
            let mut data = vec![quality as u8, more as u8];
            data.extend(word(usize::from(!is_key)));
            data.extend(word(kinds.len().div_ceil(4)));
            if !is_key {
                data.extend(word(vectors.len() / 2));
                data.extend(flags);
            }
            data.extend(
                kinds
                    .chunks(4)
                    .map(|kinds| (kinds.iter().rev()).fold(0, |byte, kind| byte << 2 | kind)),
            );
            let mut bits = BitWriter::default();
            put_numbers(random, &mut bits, &vectors);
            for (numbers, _) in &rows {
                bits.put(numbers.len() as u32, 16);
                if !is_key {
                    bits.put(random.below(256), 8);
                }
                put_numbers(random, &mut bits, numbers);
            }
            [data, bits.bytes].concat()
        });
        Video::new((width, height), packets.collect(), "yuvj420p")
    });
}

/// Writes tiles of ClearVideo.
struct Tiles<'a> {
    lists: &'a [Vec<clearvideo::Lists>; 3],
    bits: BitWriter,
}

impl Tiles<'_> {
    /// Writes a tile that is at a place in a plane of a size, and returns the vector.
    fn put(
        &mut self,
        random: &mut Random,
        (index, level): (usize, usize),
        (place, side): ([usize; 2], usize),
        most: [usize; 2],
        vector: clearvideo::Vector,
    ) -> clearvideo::Vector {
        let lists = &self.lists[index][level];
        let split = match &lists.split {
            Some(_) if random.one_in(2) => 0,
            Some(_) => random.below(16) as u16,
            None => 0,
        };
        if let Some(codes) = &lists.split {
            self.bits.code(codes, split);
        }
        let mut own = [0; 2];
        if let Some(codes) = &lists.vector {
            let is_inside = |own: [i16; 2]| {
                (0..2).all(|at| {
                    let from = place[at] as i32 + i32::from(vector[at]) + i32::from(own[at]);
                    from >= 0 && from as usize + side <= most[at]
                })
            };
            let tries = (0..20).map(|_| codes[random.below(codes.len() as u32) as usize]);
            let found = tries
                .filter(|code| code.2 != 0x13)
                .map(|code| {
                    (
                        code,
                        code.2.to_le_bytes().map(|value| i16::from(value as i8)),
                    )
                })
                .find(|(_, own)| is_inside(*own));
            if let Some(((code, length, _), found)) = found {
                own = found;
                self.bits.put(code, length.into());
            } else {
                let new = [(); 2].map(|()| random.signed(30) as i16);
                own = if is_inside(new) { new } else { own };
                self.bits.code(codes, 0x13);
                own.iter()
                    .for_each(|&value| self.bits.put(value as u32 & 255, 8));
            }
        }
        if let Some(codes) = &lists.change {
            let (code, length, value) = codes[random.below(codes.len() as u32) as usize];
            self.bits.put(code, length.into());
            if value == 1 {
                self.bits.put(random.signed(300) as u32 & 0xffff, 16);
            }
        }
        for part in (0..4).filter(|part| split >> part & 1 == 1) {
            let side = side / 2;
            let place = [place[0] + part / 2 * side, place[1] + part % 2 * side];
            self.put(random, (index, level + 1), (place, side), most, vector);
        }
        own
    }

    /// Writes a block of a key frame.
    fn put_block(
        &mut self,
        random: &mut Random,
        has_others: bool,
        codes: &[Vec<(u32, u8, u16)>; 2],
    ) {
        let [firsts, others] = codes;
        let first = match random.one_in(4) {
            true => random.below(127) as u16,
            false => 53 + random.below(21) as u16,
        };
        self.bits.code(firsts, first);
        let mut at = 1;
        if !has_others {
            return;
        }
        loop {
            let (code, length, value) = others[random.below(others.len() as u32) as usize];
            let is_last = random.one_in(8) || at > 50;
            if value == 0x1bff || at > 50 {
                let zeros = random.below((64 - at).min(10));
                self.bits.code(others, 0x1bff);
                self.bits.flag(is_last);
                self.bits.put(zeros, 6);
                self.bits.put(random.below(256), 8);
                at += zeros + 1;
                if is_last {
                    break;
                }
                continue;
            }
            let zeros = u32::from(value >> 4 & 255);
            if at + zeros > 50 {
                continue;
            }
            self.bits.put(code, length.into());
            self.bits.flag(random.one_in(2));
            at += zeros + 1;
            if value >> 12 == 1 {
                break;
            }
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_clearvideo_matches_ffmpeg() {
    compare(Codec::ClearVideo, "clearvideo", |random| {
        let (width, height) = size(random, 2);
        let has_start = random.one_in(2);
        let tile = if random.one_in(3) { 32 } else { 16 };
        let mut config = Vec::new();
        if tile > 16 || random.one_in(2) {
            config = vec![0; if random.one_in(2) { 110 } else { 150 }];
            match config.len() {
                110 => config[94] = tile as u8,
                _ => config[137] = tile as u8,
            }
        }
        let codes = [clearvideo::first_codes(), clearvideo::other_codes()];
        let lists = clearvideo::lists();
        let packets = (0..some(random, 5)).map(|number| {
            let mut data = Vec::new();
            if has_start {
                let count = random.below(3);
                data.push(count as u8);
                data.extend(bytes(random, 8 * (count as usize + 1)));
            }
            let mut tiles = Tiles {
                lists: &lists,
                bits: BitWriter::default(),
            };
            if number == 0 || random.one_in(5) {
                data.extend([2, 0, 0, 0, 0, some(random, 31) as u8]);
                for _ in 0..width.div_ceil(16) * height.div_ceil(16) {
                    let flags: [bool; 6] = std::array::from_fn(|_| random.one_in(2));
                    flags.iter().for_each(|&flag| tiles.bits.flag(flag));
                    for flag in flags {
                        tiles.put_block(random, flag, &codes);
                    }
                }
            } else {
                data.push(0);
                let (across, down) = (width.div_ceil(tile), height.div_ceil(tile));
                let mut above = vec![[0; 2]; across];
                for row in 0..down {
                    let mut vectors = Vec::new();
                    for column in 0..across {
                        let size = (across, down);
                        let place = (column, row);
                        let mut vector = clearvideo::guess(&vectors, &above, place, size, tile);
                        let is_copy = random.one_in(4);
                        tiles.bits.flag(is_copy);
                        for index in 0..if is_copy { 0 } else { 3 } {
                            let side = if index == 0 { tile } else { tile / 2 };
                            let place = [column * side, row * side];
                            let most = [across * side, down * side];
                            let used = match index {
                                0 => vector,
                                _ => vector.map(|value| value / 2),
                            };
                            let own = tiles.put(random, (index, 0), (place, side), most, used);
                            if index == 0 {
                                vector = [vector[0] + own[0], vector[1] + own[1]];
                            }
                        }
                        vectors.push(vector);
                    }
                    above = vectors;
                }
            }
            data.extend(tiles.bits.bytes);
            // FFmpeg wants a byte for each block.
            data.resize(data.len() + width * height / 256 + 4, 0);
            data
        });
        let packets = packets.collect();
        Video {
            fourcc: if has_start { *b"CLV1" } else { *b"UCOD" },
            config,
            ..Video::new((width, height), packets, "yuv420p")
        }
    });
}
