//! Writes videos in Sorenson Video 3 with random contents.

use super::tables::*;
use super::{Kind, MEAN, PARTS};
use crate::Codec;
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

fn put_number(bits: &mut BitWriter, value: u32) {
    let value = value + 1;
    for bit in (0..value.ilog2()).rev() {
        bits.put(value >> bit & 1, 2);
    }
    bits.flag(true);
}

fn put_signed(bits: &mut BitWriter, value: i32) {
    let size = 2 * value.unsigned_abs();
    put_number(bits, if value > 0 { size - 1 } else { size });
}

fn put_coefficients(random: &mut Random, bits: &mut BitWriter, mut left: u32, most_zeros: u32) {
    while left > 0 && !random.one_in(4) {
        let value = match random.below(12) {
            0 => 1 + random.below(600),
            1..4 => 1 + random.below(60),
            _ => 1 + random.below(12),
        };
        // More zeros than there is place for are not allowed, and 15 are the most.
        if left <= most_zeros && value > 2 {
            put_number(bits, 1 + random.below(2));
            left -= 1;
            continue;
        }
        put_number(bits, value);
        left = left.saturating_sub(most_zeros + 1);
    }
    put_number(bits, 0);
}

/// What is the same for the whole video.
struct Video {
    size: (u32, u32),
    has_halves: bool,
    has_thirds: bool,
    low_delay: bool,
    watermark: Option<[u8; 2]>,
}

impl Video {
    fn macroblocks(&self) -> (usize, usize) {
        let (width, height) = self.size;
        (width.div_ceil(16) as usize, height.div_ceil(16) as usize)
    }

    /// Writes the header in the container.
    fn header(random: &mut Random) -> (Video, Vec<u8>) {
        let mut video = Video {
            size: (1 + random.below(90), 1 + random.below(90)),
            has_halves: !random.one_in(4),
            has_thirds: !random.one_in(4),
            low_delay: random.one_in(3),
            watermark: None,
        };
        let mut bits = BitWriter::default();
        if random.one_in(8) {
            let code = 1 + random.below(2);
            bits.put(code, 3);
            let (width, height) = SIZES[code as usize];
            video.size = (width as u32, height as u32);
        } else {
            bits.put(7, 3);
            bits.put(video.size.0, 12);
            bits.put(video.size.1, 12);
        }
        bits.flag(video.has_halves);
        bits.flag(video.has_thirds);
        bits.put(random.below(16), 4);
        bits.flag(video.low_delay);
        bits.put(random.below(2), 1);
        put_extra(random, &mut bits);
        let has_watermark = random.one_in(3);
        bits.flag(has_watermark);
        if has_watermark {
            let (width, height) = (1 + random.below(8), 1 + random.below(8));
            put_number(&mut bits, width);
            put_number(&mut bits, height);
            put_number(&mut bits, random.below(10));
            bits.put(random.below(1 << 10), 10);
            put_number(&mut bits, random.below(10));
            bits.align();
            let picture: Vec<_> = (0..4 * width * height)
                .map(|_| random.below(256) as u8)
                .collect();
            // Without packing it, but the checksum has to be there.
            let size = picture.len() as u16;
            let (mut a, mut b) = (1, 0);
            for &byte in &picture {
                a = (a + u32::from(byte)) % 65521;
                b = (b + a) % 65521;
            }
            bits.bytes.extend([0x78, 1, 1]);
            bits.bytes.extend(size.to_le_bytes());
            bits.bytes.extend((!size).to_le_bytes());
            bits.bytes.extend(&picture);
            bits.bytes.extend((b << 16 | a).to_be_bytes());
        }
        let size = (bits.bytes.len() as u32).to_be_bytes();
        let config = [b"SEQH", &size[..], &bits.bytes].concat();
        video.watermark = super::Header::parse(&config).unwrap().watermark;
        assert_eq!(video.watermark.is_some(), has_watermark);
        (video, config)
    }
}

fn put_extra(random: &mut Random, bits: &mut BitWriter) {
    while random.one_in(4) {
        bits.put(0x100 | random.below(256), 9);
    }
    bits.flag(false);
}

/// Writes one picture.
struct Writer<'a> {
    video: &'a Video,
    random: &'a mut Random,
    kind: Kind,
    number: u32,
    quantizer: i32,
    is_adaptive: bool,
    bits: BitWriter,
    first: usize,
    modes: Vec<[[i8; 4]; 2]>,
    parts: Vec<Option<u8>>,
    packet: Vec<u8>,
}

impl Writer<'_> {
    fn start_slice(&mut self, index: usize) {
        self.first = index;
        let (width, height) = self.video.macroblocks();
        let count = width * height;
        let bits = &mut self.bits;
        *bits = BitWriter::default();
        put_number(
            bits,
            match self.kind {
                Kind::P => 0,
                Kind::B => 1,
                Kind::I => 2,
            },
        );
        match self.random.one_in(2) {
            true => bits.put(0, 1),
            false if count < 64 => bits.put(index as u32, 6),
            false => bits.put(index as u32, 1 + (count as u32 - 1).ilog2()),
        }
        // Which of the two it is becomes clear at the end.
        let has_index = bits.len() > 4;
        self.packet.push(if has_index { 2 } else { 1 });
        bits.put(self.number & 255, 8);
        self.quantizer = self.random.below(32) as i32;
        bits.put(self.quantizer as u32, 5);
        self.is_adaptive = self.random.one_in(2);
        bits.flag(self.is_adaptive);
        let unknown = if self.video.watermark.is_some() { 5 } else { 4 };
        bits.put(self.random.below(1 << unknown), unknown);
        put_extra(self.random, bits);
    }

    fn finish_slice(&mut self) {
        let mut data = std::mem::take(&mut self.bits).bytes;
        data.resize(data.len().max(5), 0);
        if let Some([a, b]) = self.video.watermark {
            for (byte, key) in data[1..5].iter_mut().zip([a, b, a, b]) {
                *byte ^= key;
            }
        }
        let least = if data.len() < 256 { 1 } else { 2 };
        let length = least + self.random.below(4 - least as u32) as usize;
        *self.packet.last_mut().unwrap() |= (length as u8) << 5;
        let size = (data.len() as u32).to_be_bytes();
        self.packet.extend(&size[4 - length..]);
        self.packet.extend(&data[length - 1..]);
        self.packet.extend(&data[..length - 1]);
    }

    fn write_modes(&mut self, x: usize, y: usize) {
        let index = y * self.video.macroblocks().0 + x;
        let width = self.video.macroblocks().0;
        let mut modes = [[-1; 5]; 5];
        if y > 0 && index - width >= self.first {
            modes[0][1..].copy_from_slice(&self.modes[index - width][0]);
        }
        if x > 0 && index > self.first {
            (0..4).for_each(|row| modes[row + 1][0] = self.modes[index - 1][1][row]);
        }
        for pair in 0..8 {
            let (x, y) = (pair / 2 % 2 * 2, pair / 4 * 2 + pair % 2);
            loop {
                let code = self.random.below(25);
                let places = MODE_PAIRS[code as usize].map(usize::from);
                let choices =
                    |above: i8, left: i8| MODES[(above + 1) as usize][(left + 1) as usize];
                let first = choices(modes[y][x + 1], modes[y + 1][x])[places[0]];
                if first < 0 {
                    continue;
                }
                let second = choices(modes[y][x + 2], first)[places[1]];
                if second < 0 {
                    continue;
                }
                put_number(&mut self.bits, code);
                modes[y + 1][x + 1] = first;
                modes[y + 1][x + 2] = second;
                break;
            }
        }
        self.modes[index] = [
            std::array::from_fn(|x| modes[4][x + 1]),
            std::array::from_fn(|y| modes[y + 1][4]),
        ];
    }

    fn put_vectors(&mut self, count: usize) {
        for _ in 0..2 * count {
            let most = [3, 20, 200][self.random.below(3) as usize];
            put_signed(&mut self.bits, self.random.signed(most));
        }
    }

    fn write_macroblock(&mut self, x: usize, y: usize, next: &[Option<u8>]) {
        let (width, _) = self.video.macroblocks();
        let index = y * width + x;
        self.modes[index] = [[MEAN; 4]; 2];
        let most = match self.kind {
            Kind::I => 26,
            Kind::P => 34,
            Kind::B => 30,
        };
        let inter = match self.kind {
            Kind::I => 0,
            Kind::P => 8,
            Kind::B => 4,
        };
        let code = loop {
            let code = match inter > 0 && !self.random.one_in(4) {
                true => self.random.below(inter),
                false => self.random.below(most),
            };
            // In B pictures with blocks as small as this, FFmpeg forgets to take the mean.
            let is_small = matches!(next.get(index), Some(Some(4 | 6)));
            if self.kind == Kind::B && code == 0 && is_small {
                continue;
            }
            // From outside of the picture.
            let large = code.wrapping_sub(inter + 1);
            let needs = [(false, false), (true, false), (false, true), (true, true)];
            let needs = needs[large as usize % 4];
            if large < 24 && (needs.0 && y == 0 || needs.1 && x == 0) {
                continue;
            }
            break code;
        };
        put_number(&mut self.bits, code);
        let kind = code.wrapping_sub(inter);
        if code > 0 && code < inter {
            let bits = &mut self.bits;
            if self.video.has_halves && self.video.has_thirds {
                match self.random.below(3) {
                    0 => bits.flag(false),
                    choice => bits.put(1 + choice, 2),
                }
            } else if self.video.has_halves || self.video.has_thirds {
                bits.put(self.random.below(2), 1);
            }
            match self.kind {
                Kind::P => {
                    let (width, height) = PARTS[code as usize - 1];
                    self.put_vectors(256 / width / height);
                    self.parts[index] = Some(code as u8 - 1);
                }
                _ => self.put_vectors(if code == 3 { 2 } else { 1 }),
            }
        } else if code >= inter && kind == 0 {
            self.write_modes(x, y);
        }
        if self.kind == Kind::P && code == 0 {
            return;
        }
        let is_intra = code >= inter;
        let is_large = is_intra && (1..25).contains(&kind);
        let parts = if is_large {
            let parts = (kind - 1) / 4;
            parts % 3 * 16 + parts / 3 * 15
        } else {
            let code = self.random.below(48);
            put_number(&mut self.bits, code);
            let table = if is_intra { INTRA_PARTS } else { INTER_PARTS };
            table[code as usize].into()
        };
        if is_large || self.kind != Kind::I && self.is_adaptive && parts > 0 {
            let change = self.random.signed(5);
            let change = (self.quantizer + change).clamp(0, 31) - self.quantizer;
            self.quantizer += change;
            put_signed(&mut self.bits, change);
        }
        let (random, bits) = (&mut *self.random, &mut self.bits);
        if is_large {
            put_coefficients(random, bits, 16, 15);
        }
        let in_halves = is_intra && !is_large && self.quantizer < 24;
        for _ in 0..4 * (parts & 15).count_ones() {
            match in_halves {
                true => (0..2).for_each(|_| put_coefficients(random, bits, 8, 7)),
                false => put_coefficients(random, bits, 16 - u32::from(is_large), 15),
            }
        }
        if parts & 0x30 != 0 {
            (0..2).for_each(|_| put_coefficients(random, bits, 4, 3));
        }
        if parts & 0x20 != 0 {
            (0..8).for_each(|_| put_coefficients(random, bits, 15, 15));
        }
    }
}

type Parts = Vec<Option<u8>>;

fn write_picture(
    random: &mut Random,
    video: &Video,
    kind: Kind,
    number: u32,
    next: &[Option<u8>],
) -> (Vec<u8>, Parts) {
    let (width, height) = video.macroblocks();
    let count = width * height;
    let has_slices = random.one_in(2);
    let mut writer = Writer {
        video,
        random,
        kind,
        number,
        quantizer: 0,
        is_adaptive: false,
        bits: BitWriter::default(),
        first: 0,
        modes: vec![[[MEAN; 4]; 2]; count],
        parts: vec![None; count],
        packet: Vec::new(),
    };
    writer.start_slice(0);
    for index in 0..count {
        if has_slices && writer.bits.bytes.len() > 8 && writer.random.one_in(4) {
            writer.finish_slice();
            writer.start_slice(index);
        }
        writer.write_macroblock(index % width, index / width, next);
    }
    writer.finish_slice();
    (writer.packet, writer.parts)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_sorenson_video_3_matches_ffmpeg() {
    compare(
        "svq3.avi",
        &[],
        |seed| {
            let mut random = Random::new(seed);
            let (video, config) = Video::header(&mut random);
            let mut packets = Vec::new();
            let mut number = random.below(256);
            let mut last = (0..1 + random.below(3)).map(|_| ());
            packets.push(write_picture(&mut random, &video, Kind::I, number, &[]).0);
            while last.next().is_some() {
                let kind = if random.one_in(5) { Kind::I } else { Kind::P };
                let most = if video.low_delay { 1 } else { 3 };
                let distance = 1 + random.below(most);
                let (packet, parts) =
                    write_picture(&mut random, &video, kind, number + distance, &[]);
                packets.push(packet);
                for between in 1..distance {
                    let number = number + between;
                    packets.push(write_picture(&mut random, &video, Kind::B, number, &parts).0);
                }
                number += distance;
            }
            let size = (video.size.0 as usize, video.size.1 as usize);
            avi(*b"SVQ3", size, &config, &packets)
        },
        |file| decode_avi(Codec::SorensonVideo3, file),
    );
}
