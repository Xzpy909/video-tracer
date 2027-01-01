//! The same for formats with blocks, and for the newer ones with many codes.

use super::random::{Video, any_size, below, colors, compare, packets, word};
use crate::Codec;
use crate::old::bytes;
use crate::random::{BitWriter, Random};

#[test]
#[ignore = "needs FFmpeg"]
fn random_avs_matches_ffmpeg() {
    compare(Codec::GameAvs, "avs", |random| {
        let list = packets(random, |random, number| {
            let mut packet = Vec::new();
            if number == 0 || random.one_in(3) {
                let first = random.below(256) as usize;
                let count = random.below(257 - first as u32) as usize;
                packet.extend([0, 3, 0, 0]);
                packet.extend([word(first), word(count)].concat());
                packet.extend(colors(random, count));
            }
            let kind = random.below(4) as u8;
            packet.extend([kind, 1, 0, 0]);
            let (width, height) = [(3, 3), (3, 3), (2, 2), (2, 3)][usize::from(kind)];
            packet.extend(bytes(random, 256 * width * height));
            let (columns, rows) = (318 / width, 198 / height);
            let mut count = columns * rows;
            if kind > 0 {
                count = 0;
                for _ in 0..rows {
                    let row = bytes(random, columns.div_ceil(8));
                    let is_set = |x: usize| row[x / 8] << (x % 8) & 0x80 != 0;
                    count += (0..columns).filter(|&x| is_set(x)).count();
                    packet.extend(row);
                }
            }
            packet.extend(bytes(random, count));
            packet
        });
        Video::new((318, 198), list)
    });
}

/// Writes a block of JV.
fn write_block(random: &mut Random, bits: &mut BitWriter, size: u32) {
    let kind = random.below(4);
    bits.put(kind, 2);
    let (values, count) = match kind {
        0 => (0, 0),
        1 => (1, 0),
        2 => (2, size * size),
        _ if size == 2 => (4, 0),
        _ => {
            (0..4).for_each(|_| write_block(random, bits, size / 2));
            return;
        }
    };
    (0..values).for_each(|_| bits.put(random.below(256), 8));
    (0..count).for_each(|_| bits.flag(random.one_in(2)));
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_jv_matches_ffmpeg() {
    compare(Codec::Jv, "jv", |random| {
        let size = any_size(random, 8, 96);
        let list = packets(random, |random, number| {
            let kind = random.below(3) as u8;
            let data = match kind {
                2 => bytes(random, 1),
                _ => {
                    let mut bits = BitWriter::default();
                    (0..size.0 * size.1 / 64).for_each(|_| write_block(random, &mut bits, 8));
                    bits.bytes
                }
            };
            let mut packet = (data.len() as u32).to_le_bytes().to_vec();
            packet.push(kind);
            packet.extend(data);
            if number == 0 || random.one_in(3) {
                packet.extend(colors(random, 256));
            }
            // FFmpeg wants 6 bytes.
            packet.push(0);
            packet
        });
        Video::new(size, list)
    });
}

/// Writes bits in words of 16, in between other data.
#[derive(Default)]
struct Words {
    data: Vec<u8>,
    place: usize,
    used: u32,
}

impl Words {
    /// The bits of one step all have to fit in a word.
    fn step(&mut self, bits: &[bool]) {
        if self.used.is_multiple_of(16) {
            self.place = self.data.len();
            self.data.extend([0; 2]);
        }
        for &bit in bits {
            let at = self.used % 16;
            self.data[self.place + at as usize / 8] |= u8::from(bit) << (at % 8);
            self.used += 1;
        }
    }
}

/// One of the chunks that change a picture of DFA.
fn write_dfa(random: &mut Random, kind: u32, (width, height): (usize, usize)) -> Vec<u8> {
    let all = width * height;
    let mut at = 0;
    let mut steps = 0;
    let mut words = Words::default();
    match kind {
        2 => return bytes(random, all),
        3 | 7 | 9 => {
            let start = if kind == 3 { below(random, all - 1) } else { 0 };
            at += start;
            // In the last of these, each pixel is two wide and two high.
            let unit = if kind == 9 { 2 } else { 1 };
            let room = if kind == 9 { width } else { 0 };
            while at + 4 * unit + room <= all && !random.one_in(200) {
                steps += 1;
                if random.one_in(3) {
                    words.step(&[true, random.one_in(2)][..if kind == 3 { 1 } else { 2 }]);
                    let most = ((all - at - room) / (2 * unit)).min(9);
                    let count = 2 + random.below(most as u32 - 1) as usize;
                    let distance = below(random, (at / (2 * unit) + 1).min(0x2000));
                    words.data.extend(word((count - 2) << 13 | distance));
                    at += 2 * unit * count;
                    continue;
                }
                // FFmpeg takes any skip for an error if pixels are large.
                let is_skip = kind == 7 && random.one_in(3);
                words.step(&[false, is_skip][..if kind == 3 { 1 } else { 2 }]);
                if is_skip {
                    let skip = below(random, all - at);
                    words.data.extend(word(skip));
                    at += skip;
                } else {
                    words.data.extend(bytes(random, 2));
                    at += 2 * unit;
                }
            }
            return match kind {
                3 => [
                    &(steps as u32).to_le_bytes()[..],
                    &(start as u32).to_le_bytes(),
                    &words.data,
                ]
                .concat(),
                _ => [&word(steps)[..], &words.data].concat(),
            };
        }
        8 => return Vec::new(),
        _ => {}
    }
    let mut data = Vec::new();
    if kind == 6 {
        while at < all && !random.one_in(100) {
            let skip = below(random, ((all - at) / 2 + 1).min(256));
            let count = below(random, ((all - at) / 2 - skip + 1).min(256));
            data.extend([count as u8, skip as u8]);
            data.extend(bytes(random, 2 * count));
            at += 2 * (count + skip);
            steps += 1;
        }
        return [&(steps as u32).to_le_bytes()[..], &data].concat();
    }

    // Rows with runs.
    let unit = if kind == 4 { 1 } else { 2 };
    let first = random.below(height as u32) as usize;
    let count = match kind {
        4 => random.below((height - first) as u32 + 1) as usize,
        _ => 1 + random.below(height as u32) as usize,
    };
    let mut left = height - count;
    for _ in 0..count {
        let mut row = Vec::new();
        let (mut x, mut steps) = (0, 0);
        while x + unit < width && steps < 200 && !random.one_in(10) {
            let skip = below(random, (width - x - unit).min(256));
            x += skip;
            let count = below(random, ((width - x) / unit + 1).min(128));
            let is_run = count > 0 && random.one_in(2);
            row.push(skip as u8);
            match is_run {
                true => row.push((count as u8).wrapping_neg()),
                false => row.push(count as u8),
            }
            row.extend(bytes(random, if is_run { unit } else { count * unit }));
            x += count * unit;
            steps += 1;
        }
        if kind == 5 {
            while left > 0 && random.one_in(4) {
                let skip = 1 + random.below(left as u32) as usize;
                left -= skip;
                data.extend((skip as u16).wrapping_neg().to_le_bytes());
            }
            if random.one_in(3) {
                data.extend([random.below(256) as u8, 0x80]);
            }
            data.extend(word(steps));
        } else {
            data.push(steps as u8);
        }
        data.extend(row);
    }
    match kind {
        4 => [&word(first)[..], &word(count), &data].concat(),
        _ => [&word(count)[..], &data].concat(),
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dfa_matches_ffmpeg() {
    compare(Codec::Dfa, "dfa", |random| {
        let size = any_size(random, 4, 88);
        let list = packets(random, |random, number| {
            let mut packet = Vec::new();
            let count = 1 + random.below(3);
            for step in 0..count {
                let kind = if (number, step) == (0, 0) {
                    1
                } else {
                    random.below(10)
                };
                let data = match kind {
                    0 if step + 1 < count => continue,
                    0 => Vec::new(),
                    1 => {
                        let count = random.below(257) as usize;
                        colors(random, count)
                    }
                    _ => write_dfa(random, kind, size),
                };
                packet.extend([0; 4]);
                packet.extend((data.len() as u32).to_le_bytes());
                packet.extend(kind.to_le_bytes());
                packet.extend(data);
            }
            packet
        });
        let list = list
            .into_iter()
            .filter(|packet| !packet.is_empty())
            .collect();
        Video {
            config: if random.one_in(2) {
                vec![0, 1]
            } else {
                Vec::new()
            },
            ..Video::new(size, list)
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_paf_video_matches_ffmpeg() {
    compare(Codec::AmazingStudioPaf, "paf_video", |random| {
        let size = any_size(random, 8, 256);
        let size = (size.0, size.1.next_multiple_of(4).min(64));
        let list = packets(random, |random, number| {
            write_paf(random, size, number == 0)
        });
        Video::new(size, list)
    });
}

fn write_paf(random: &mut Random, (width, height): (usize, usize), is_first: bool) -> Vec<u8> {
    let all = width * height;
    let page = width * 256;
    let kind = [0, 0, 1, 2, 4][random.below(5) as usize];
    let mut code = kind | random.below(2) << 4;
    let has_palette = is_first || random.one_in(3);
    code |= u32::from(is_first || random.one_in(6)) << 5 | u32::from(has_palette) << 6;
    let mut packet = vec![code as u8];
    if has_palette {
        let first = random.below(256) as usize;
        let count = 1 + random.below(256 - first as u32) as usize;
        packet.extend([first as u8, count as u8 - 1]);
        packet.extend(colors(random, count));
    }
    match kind {
        1 => {
            packet.extend([0; 2]);
            packet.extend(bytes(random, all));
            return packet;
        }
        2 => {
            packet.push(random.below(4) as u8);
            return packet;
        }
        4 => {
            packet.extend([0; 2]);
            let mut left = all;
            while left > 0 {
                let is_run = left > 1 && random.one_in(2);
                let count = 1 + below(random, left.min(128));
                match is_run && count > 1 {
                    true => packet.extend([(count as u8 - 1).wrapping_neg(), 7]),
                    false => {
                        packet.push(count as u8 - 1);
                        packet.extend(bytes(random, count));
                    }
                }
                left -= count;
            }
            return packet;
        }
        _ => {}
    }
    // A place with this many rows after it.
    let place = |random: &mut Random, rows: usize| loop {
        let word = random.below(0x10000);
        let (x, y) = ((word & 0x7f) as usize * 2, (word >> 7 & 0x7f) as usize * 2);
        if y * width + x + (rows - 1) * width + 4 <= page {
            return word as u16;
        }
    };
    let parts = random.below(4);
    packet.push(parts as u8);
    if parts > 0 && code & 0x10 != 0 {
        packet.resize(packet.len().next_multiple_of(4), 0);
    }
    for _ in 0..parts {
        // Not too near to the end of the page.
        let word = place(random, 4) & 0xdfff;
        packet.extend(word.to_be_bytes());
        let at = usize::from(word >> 7 & 0x7f) * 2 * width + 2 * usize::from(word & 0x7f);
        let count = 1 + random.below(((page - at) / (16 * width).max(256) * 4 + 1) as u32);
        packet.extend((count as u16).to_le_bytes());
        packet.extend(bytes(random, 16 * count as usize));
    }
    for _ in 0..all / 16 {
        packet.extend(place(random, 4).to_be_bytes());
    }
    let codes = bytes(random, all / 32);
    packet.extend(word(codes.len()));
    packet.extend([0; 2]);
    packet.extend(&codes);
    let steps: [&[u8]; 16] = [
        b"",
        b"cm",
        b"pmm",
        b"pm",
        b"pm",
        b"pmmpmm",
        b"pmmpm",
        b"pmmpm",
        b"pmpm",
        b"cm",
        b"pmpm",
        b"cmm",
        b"cmmpmm",
        b"cmmpm",
        b"cmmpm",
        b"cmmpmmpmm",
    ];
    for code in codes.iter().flat_map(|code| [code >> 4, code & 15]) {
        for step in steps[usize::from(code)] {
            match step {
                b'p' => packet.extend(place(random, 4).to_be_bytes()),
                _ => packet.push(random.below(256) as u8),
            }
        }
    }
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vb_matches_ffmpeg() {
    compare(Codec::BeamVb, "vb", |random| {
        let size = any_size(random, 4, 96);
        let list = packets(random, |random, number| {
            let has_vector = random.one_in(2);
            let has_palette = number == 0 || random.one_in(3);
            let flags = 8 | u8::from(has_vector) | u8::from(has_palette) << 4;
            let mut packet = vec![flags, 0];
            if has_vector {
                let x = random.below(41) as i16 - 20;
                let y = random.below(2 * size.1 as u32 + 1) as i16 - size.1 as i16;
                packet.extend([x.to_le_bytes(), y.to_le_bytes()].concat());
            }
            let mut data = Vec::new();
            let mut place = 0;
            for block in 0..size.0 * size.1 / 16 {
                if block % 4 == 0 {
                    place = data.len();
                    data.push(0);
                }
                let kind = random.below(4);
                data[place] |= (kind << (6 - 2 * (block % 4))) as u8;
                match kind {
                    0 => {}
                    1 if random.one_in(2) => {
                        data.push(0);
                        data.extend(bytes(random, 16));
                    }
                    1 => data.push(1 + random.below(255) as u8),
                    2 => data.push(random.below(256) as u8),
                    _ => {
                        let code = random.below(3 << 6) as u8;
                        data.push(code);
                        data.extend(bytes(random, if code < 64 { 2 } else { 1 }));
                    }
                }
            }
            packet.extend((data.len() as u32 + 4).to_le_bytes());
            packet.extend(data);
            if has_palette {
                let first = random.below(256) as usize;
                let count = 1 + random.below(256 - first as u32) as usize;
                packet.extend((3 * count as u32 + 6).to_le_bytes());
                packet.extend([first as u8, count as u8]);
                packet.extend(bytes(random, 3 * count));
            }
            packet
        });
        Video::new(size, list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_yop_matches_ffmpeg() {
    compare(Codec::PsygnosisYop, "yop", |random| {
        let size = any_size(random, 2, 90);
        let count = random.below(256) as usize;
        let mut first = || random.below(257 - count as u32) as u8;
        let config = vec![count as u8, first(), first()];
        // How many new pixels there are, by the code.
        const COUNTS: [u8; 15] = [4, 3, 3, 3, 3, 2, 2, 3, 3, 2, 2, 2, 2, 1, 2];
        const VECTORS: [[isize; 2]; 16] = [
            [-4, -4],
            [-2, -4],
            [0, -4],
            [2, -4],
            [-4, -2],
            [-4, 0],
            [-3, -3],
            [-1, -3],
            [1, -3],
            [3, -3],
            [-3, -1],
            [-2, -2],
            [0, -2],
            [2, -2],
            [4, -2],
            [-2, 0],
        ];
        let list = packets(random, |random, _| {
            let mut packet = vec![random.below(2) as u8, 0, 0, 0];
            packet.extend(colors(random, count));
            let mut open = None;
            let mut half = |packet: &mut Vec<u8>, half: u8| match open.take() {
                Some(place) => packet[place] |= half,
                None => {
                    open = Some(packet.len());
                    packet.push(half << 4);
                }
            };
            for y in (0..size.1 as isize).step_by(2) {
                for x in (0..size.0 as isize).step_by(2) {
                    let vector = random.below(16) as usize;
                    let [right, down] = VECTORS[vector];
                    let is_inside =
                        (0..size.0 as isize - 1).contains(&(x + right)) && y + down >= 0;
                    if is_inside && random.one_in(2) {
                        half(&mut packet, 15);
                        half(&mut packet, vector as u8);
                    } else {
                        let code = random.below(15) as u8;
                        half(&mut packet, code);
                        packet.extend(bytes(random, COUNTS[usize::from(code)].into()));
                    }
                }
            }
            // FFmpeg wants a byte more.
            packet.push(0);
            packet
        });
        Video {
            config,
            ..Video::new(size, list)
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tiertexseqvideo_matches_ffmpeg() {
    compare(Codec::TiertexSeq, "tiertexseqvideo", |random| {
        let list = packets(random, |random, number| {
            let flags = if number == 0 { 3 } else { random.below(4) };
            let mut packet = vec![flags as u8];
            if flags & 1 != 0 {
                packet.extend(colors(random, 256));
            }
            if flags & 2 == 0 {
                return packet;
            }
            let kinds = bytes(random, 128);
            packet.extend(&kinds);
            for block in 0..512 {
                match kinds[block / 4] >> (2 * (block % 4)) & 3 {
                    0 => {}
                    1 => write_seq_block(random, &mut packet),
                    2 => packet.extend(bytes(random, 64)),
                    _ => {
                        for _ in 0..random.below(8) {
                            packet.extend([random.below(128) as u8, random.below(256) as u8]);
                        }
                        packet.extend([0x80 | random.below(128) as u8, random.below(256) as u8]);
                    }
                }
            }
            packet
        });
        Video::new((256, 128), list)
    });
}

fn write_seq_block(random: &mut Random, packet: &mut Vec<u8>) {
    if random.one_in(2) {
        let code = random.below(128) as u8 | 0x80;
        packet.push(code);
        if !matches!(code & 3, 1 | 2) {
            return;
        }
        let mut counts = Vec::new();
        let mut pixels = Vec::new();
        let mut size = 0;
        while size < 64 {
            let count = match random.one_in(2) {
                true => 1 + random.below(7) as i32,
                false => -1 - random.below(8) as i32,
            };
            counts.push((count & 15) as u8);
            pixels.extend(bytes(random, count.max(1) as usize));
            size += count.abs();
        }
        if counts.len() % 2 == 1 {
            counts.push(0);
        }
        let pairs = counts.as_chunks::<2>().0;
        packet.extend(pairs.iter().map(|[low, high]| high << 4 | low));
        packet.extend(pixels);
        return;
    }
    let count = 1 + random.below(127);
    packet.push(count as u8);
    packet.extend(bytes(random, count as usize));
    let bits = (1..).find(|&bits| 1 << bits >= count).unwrap();
    for _ in 0..8 {
        let row = (0..8).fold(0u64, |row, x| {
            row | u64::from(random.below(count)) << (bits * x)
        });
        packet.extend(&row.to_le_bytes()[..bits]);
    }
}

/// Writes the codes of GDV, in between whole bytes.
struct Codes {
    data: Vec<u8>,
    /// The places of the bytes with codes that are not full yet.
    places: std::collections::VecDeque<usize>,
    /// How many bits there are in the first of these.
    used: u32,
    is_newer: bool,
}

impl Codes {
    fn new(is_newer: bool) -> Codes {
        let count = if is_newer { 4 } else { 0 };
        Codes {
            data: vec![0; count],
            places: (0..count).collect(),
            used: 0,
            is_newer,
        }
    }

    fn put(&mut self, value: u32, count: u32) {
        if !self.is_newer {
            // Two bits at a time, the upper ones first.
            if self.places.is_empty() {
                self.places.push_back(self.data.len());
                self.data.push(0);
            }
            self.data[self.places[0]] |= (value << (6 - self.used)) as u8;
            self.used += 2;
            if self.used == 8 {
                self.places.pop_front();
                self.used = 0;
            }
            return;
        }
        for bit in 0..count {
            self.data[self.places[0]] |= ((value >> bit & 1) << self.used) as u8;
            self.used += 1;
            if self.used == 8 {
                self.places.pop_front();
                self.used = 0;
            }
        }
        // Two more bytes come as soon as there is room.
        if 8 * self.places.len() as u32 - self.used <= 16 {
            self.places.extend([self.data.len(), self.data.len() + 1]);
            self.data.extend([0; 2]);
        }
    }

    fn bytes(&mut self, random: &mut Random, count: usize) {
        self.data.extend(bytes(random, count));
    }
}

fn write_gdv(random: &mut Random, kind: u32, all: usize, skip: usize) -> Vec<u8> {
    let mut codes = Codes::new(kind >= 6);
    let mut at = skip;
    while at < all {
        let code = random.below(4);
        if !codes.is_newer {
            if kind == 2 && code == 3 {
                continue;
            }
            codes.put(code, 2);
            let byte = random.below(256) as usize;
            at += match (code, kind) {
                (0, _) => 1,
                (1, _) => (byte & 15) + 3,
                (2, 2) => byte + 2,
                (2, _) => byte + 1,
                _ => (byte & 3) + 2,
            };
            if (kind, code) == (5, 2) {
                // The end, or a long one.
                if byte == 0 {
                    codes.data.push(0);
                    break;
                }
                if byte == 255 {
                    let count = below(random, 300);
                    codes.data.push(255);
                    codes.data.extend(word(count));
                    at = at - 256 + count + 1;
                    continue;
                }
            }
            codes.data.push(byte as u8);
            if code == 1 {
                codes.bytes(random, 1);
            }
            continue;
        }
        codes.put(code, 2);
        match code {
            0 => {
                let mut left = below(random, 100) as u32;
                let count = left as usize + 2;
                if random.one_in(2) {
                    codes.put(0, 1);
                    codes.bytes(random, 1);
                    at += 1;
                    continue;
                }
                codes.put(1, 1);
                for size in 1.. {
                    let most = (1 << size) - 1;
                    codes.put(left.min(most), size);
                    if left < most {
                        break;
                    }
                    left -= most;
                }
                codes.bytes(random, count);
                at += count;
            }
            1 => match random.below(3) {
                0 => {
                    let count = random.below(16);
                    codes.put(0, 1);
                    codes.put(count, 4);
                    at += count as usize + 2;
                }
                size => {
                    let count = below(random, 128) as u32;
                    codes.put(1, 1);
                    codes.data.push((count | (size - 1) << 7) as u8);
                    at += count as usize + 18;
                    if size == 2 {
                        let more = random.below(256) as u8;
                        codes.data.push(more);
                        at += (count as usize) * 255 + usize::from(more) + 128;
                    }
                }
            },
            2 => {
                let kind = random.below(4);
                codes.put(kind, 2);
                if kind == 3 {
                    let byte = random.below(256);
                    codes.data.push(byte as u8);
                    at += 2 + (byte >> 7) as usize;
                    continue;
                }
                let is_pair = kind == 0 && random.one_in(2);
                let place = if is_pair {
                    0xf81 + random.below(0x7f)
                } else {
                    random.below(0xf81)
                };
                codes.put(place >> 8, 4);
                codes.data.push(place as u8);
                if place == 0xfff {
                    break;
                }
                at += match is_pair {
                    true => 2 * ((place as usize & 15) + 2),
                    false => kind as usize + 3,
                };
            }
            _ => {
                let byte = random.below(256) as usize;
                codes.data.push(byte as u8);
                at += match (kind, byte >> 4) {
                    (6, 15) => {
                        let more = random.below(256) as u8;
                        codes.data.push(more);
                        usize::from(more) + 21
                    }
                    (6, count) | (8, count @ 0..8) => count + 6,
                    (_, upper) => {
                        codes.put(random.below(16), 4);
                        (byte & 63) + if upper < 12 { 14 } else { 8 }
                    }
                };
                codes.bytes(random, 1);
            }
        }
    }
    // FFmpeg stops if there is no data, also if it needs none.
    codes.data.extend([0; 4]);
    codes.data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_gdv_matches_ffmpeg() {
    compare(Codec::GremlinGdv, "gdv", |random| {
        let size = any_size(random, 1, 90);
        let all = size.0 * size.1;
        let list = packets(random, |random, number| {
            let kinds = [1, 0, 2, 3, 5, 6, 8, 5, 6, 8];
            let kind = if number == 0 {
                1
            } else {
                kinds[random.below(10) as usize]
            };
            // FFmpeg leaves gaps between the rows if only the columns are halved.
            let scale = [0, 2, 3][random.below(3) as usize];
            let skip = match kind {
                5..=8 if random.one_in(3) => random.below(all as u32) as usize,
                _ => 0,
            };
            let mut packet = (kind | scale << 4 | (skip as u32) << 8)
                .to_le_bytes()
                .to_vec();
            packet.extend(match kind {
                0 | 1 => colors(random, 256),
                3 => Vec::new(),
                _ => write_gdv(random, kind, all, skip),
            });
            packet
        });
        Video::new(size, list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_argo_matches_ffmpeg() {
    compare(Codec::ArgonautVideo, "argo", |random| {
        let is_deep = random.one_in(2);
        let size = match is_deep {
            // FFmpeg counts the gaps between its rows too.
            true => (
                64 * (1 + random.below(2)) as usize,
                2 * (2 + random.below(40)) as usize,
            ),
            false => any_size(random, 8, 96),
        };
        let list = packets(random, |random, number| {
            if !is_deep && (number == 0 || random.one_in(5)) {
                let first = random.below(256) as usize;
                let count = random.below(257 - first as u32) as usize;
                let head = [&b"PAL8"[..], &word(first), &word(count)].concat();
                return [head, bytes(random, 3 * count)].concat();
            }
            let kind = if is_deep { 4 } else { random.below(5) };
            let blocks = size.0 * size.1 / 4;
            match kind {
                0 => [b"AVCF".to_vec(), bytes(random, 1024 + blocks)].concat(),
                1 => {
                    let map = bytes(random, blocks.div_ceil(8));
                    let is_set = |at: usize| map[at / 8] << (at % 8) & 0x80 != 0;
                    let count = (0..blocks).filter(|&at| is_set(at)).count();
                    let table = bytes(random, 1024);
                    [b"ALCD".to_vec(), table, map, bytes(random, count)].concat()
                }
                2 | 3 => {
                    let mut packet = if kind == 2 { b"RLEF" } else { b"RLED" }.to_vec();
                    for _ in 0..random.below(60) {
                        let count = random.below(3).min(1) * random.below(256);
                        packet.extend([count as u8, random.below(256) as u8]);
                    }
                    packet
                }
                _ => {
                    let mut packet = b"MAD1".to_vec();
                    for _ in 0..1 + random.below(3) {
                        write_step(random, &mut packet, size, is_deep);
                    }
                    packet.push(0xff);
                    packet
                }
            }
        });
        Video {
            bits: if is_deep { 24 } else { 8 },
            ..Video::new(size, list)
        }
    });
}

/// Writes a step of MAD1.
fn write_step(random: &mut Random, packet: &mut Vec<u8>, size: (usize, usize), is_deep: bool) {
    let (width, height) = size;
    let kinds = if is_deep {
        [7, 8, 12, 12, 12, 12]
    } else {
        [2, 2, 5, 6, 7, 8]
    };
    let kind = kinds[random.below(6) as usize];
    packet.push(kind);
    match kind {
        2 => {
            let mut at = 0;
            let all = width * height;
            while at < all {
                let code = random.below(256) as usize;
                packet.push(code as u8);
                if code & 63 == 63 {
                    at += 62;
                    continue;
                }
                at += code & 63;
                for _ in 0..=code >> 6 {
                    if at >= all {
                        break;
                    }
                    let place = packet.len();
                    packet.push(0);
                    for shift in [0, 2, 4, 6] {
                        if at >= all {
                            break;
                        }
                        let kind = match random.below(4) {
                            1 if at == 0 => 3,
                            2 if at < width => 3,
                            kind => kind,
                        };
                        packet[place] |= (kind << shift) as u8;
                        if kind == 3 {
                            packet.push(random.below(256) as u8);
                        }
                        at += 1;
                    }
                }
            }
        }
        5 => packet.extend(bytes(random, width * height / 4)),
        6 => packet.extend(bytes(random, width * height)),
        7 => {
            for _ in 0..random.below(4) {
                let size = 1 + random.below(20) as usize;
                let count = 1 + random.below(20);
                packet.push(size as u8);
                packet.extend((count as u16).to_be_bytes());
                for _ in 0..count {
                    let x = random.below(width.div_ceil(size) as u32) as usize;
                    let y = random.below(height.div_ceil(size) as u32) as usize;
                    let vector = loop {
                        let vector = random.below(0x4000) as usize;
                        let from_x = (x * size + (vector & 0x7f)).wrapping_sub(64);
                        let from_y = (y * size + (vector >> 7)).wrapping_sub(64);
                        if from_x < width && from_y < height {
                            break vector;
                        }
                    };
                    packet.extend([x as u8, y as u8, (vector >> 8) as u8, vector as u8]);
                }
            }
            packet.push(0);
        }
        8 if is_deep => packet.extend(bytes(random, width / 12 * (height / 12) * 3)),
        8 => packet.extend(bytes(random, width * height / 64)),
        _ => write_deep(random, packet, size),
    }
}

/// Writes blocks with 24 bits for each pixel.
fn write_deep(random: &mut Random, packet: &mut Vec<u8>, (width, height): (usize, usize)) {
    let rows = height.div_ceil(4);
    let blocks = width / 4 * rows;
    let map = bytes(random, blocks.div_ceil(8));
    packet.extend(&map);
    let mut kept = 0;
    for block in 0..blocks {
        if map[block / 8] >> (block % 8) & 1 == 0 {
            continue;
        }
        let y = block % rows * 4;
        let mut codes = random.below(256) as u8;
        if y == 0 {
            // No row here may take the kinds of pixels from another one.
            codes |= codes >> 1 & 0x55;
        }
        packet.push(codes);
        let mut half = 0;
        for row in 0..4 {
            let code = codes >> (2 * row) & 3;
            let mut kinds = kept;
            if code % 2 == 1 {
                // The first row can only have new pixels.
                kinds = if y == 0 {
                    0xff
                } else {
                    random.below(256) as u8
                };
                packet.push(kinds);
            }
            if code == 1 {
                kept = kinds;
            }
            if code == 0 {
                continue;
            }
            for column in 0..4 {
                match (kinds >> (2 * column) & 3, code) {
                    (3, 3) => {
                        if half % 2 == 0 {
                            packet.push(random.below(256) as u8);
                        }
                        half += 1;
                    }
                    (3, _) => {
                        let first = random.below(256) as u8;
                        packet.push(first);
                        if first & 0x80 != 0 {
                            packet.extend(bytes(random, 2));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
