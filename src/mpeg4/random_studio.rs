//! Compares the studio profile with FFmpeg on random streams.

use super::studio::{BIT_DEPTH, EXTENSION, FIRST, FIRST_CHROMA, GROUPS, MATRICES, SLICE, codes};
use super::{FIRST_LAYER, GROUP, PICTURE};
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

struct Writer {
    random: Random,
    stream: Vec<u8>,
    is_rgb: bool,
    has_all_chroma: bool,
    macroblocks: u32,
    precision: u32,
}

impl Writer {
    /// Writes a section. Two bytes with zeros could look like a start code, so it is made again
    /// if it has any.
    fn section(&mut self, code: u8, write: impl Fn(&mut Writer, &mut BitWriter)) {
        let bytes = loop {
            let mut bits = BitWriter::default();
            write(self, &mut bits);
            if !bits.bytes.windows(2).any(|pair| pair == [0, 0]) {
                break bits.bytes;
            }
        };
        self.stream.extend([0, 0, 1, code]);
        self.stream.extend(bytes);
    }

    /// Any bits.
    fn any(&mut self, bits: &mut BitWriter, count: u32) {
        for _ in 0..count {
            bits.flag(self.random.one_in(2));
        }
    }

    fn layer(&mut self, bits: &mut BitWriter, (width, height): (u32, u32)) {
        bits.flag(true);
        bits.put(14 + self.random.below(2), 8);
        self.any(bits, 4);
        bits.put(0, 2); // A rectangle.
        self.any(bits, 4 + 1);
        bits.flag(self.is_rgb);
        bits.put(2 + u32::from(self.has_all_chroma), 2);
        bits.put(BIT_DEPTH, 4);
        for size in [width, height] {
            bits.flag(true);
            bits.put(size, 14);
        }
        bits.flag(true);
        bits.put(1, 4);
        self.any(bits, 4);
        for count in [15, 15, 15, 3 + 11, 15] {
            self.any(bits, count);
            bits.flag(true);
        }
        self.any(bits, 1);
        bits.flag(false); // Coefficients of MPEG-2.
    }

    fn picture(&mut self) {
        self.section(PICTURE, |writer, bits| {
            for _ in 0..4 {
                writer.any(bits, 16);
                bits.flag(true);
            }
            writer.any(bits, 4 + 10 + 2);
            bits.put(0, 2); // An I picture.
            bits.flag(true);
            writer.any(bits, 3);
            writer.any(bits, 1 + 2);
            writer.precision = writer.random.below(4);
            bits.put(writer.precision, 2);
            writer.any(bits, 2 + 1);
        });
        if self.random.one_in(3) {
            self.section(EXTENSION, |writer, bits| {
                bits.put(MATRICES, 4);
                for _ in 0..4 {
                    let has_matrix = writer.random.one_in(2);
                    bits.flag(has_matrix);
                    for _ in 0..if has_matrix { 64 } else { 0 } {
                        bits.put(1 + writer.random.below(255), 8);
                    }
                }
            });
        }
        let mut first = 0;
        while first < self.macroblocks {
            let count = 1 + self.random.below(self.macroblocks - first);
            self.section(SLICE, |writer, bits| writer.slice(bits, first, count));
            first += count;
        }
    }

    fn slice(&mut self, bits: &mut BitWriter, first: u32, count: u32) {
        bits.put(first, self.macroblocks.ilog2() + 1);
        bits.put(1 + self.random.below(31), 5);
        let has_more = self.random.one_in(3);
        bits.flag(has_more);
        if has_more {
            self.any(bits, 8);
            let has_bytes = self.random.one_in(2);
            bits.flag(has_bytes);
            if has_bytes {
                self.any(bits, 8);
                bits.flag(false);
            }
        }
        let most_samples = 1 + self.random.below(4);
        for _ in 0..count {
            let is_exact = self.random.one_in(4);
            bits.flag(!is_exact);
            if is_exact {
                bits.flag(true);
                self.any(bits, 1);
                for plane in 0..3 {
                    let is_small = plane > 0 && !self.has_all_chroma;
                    self.exact(bits, if is_small { 128 } else { 256 });
                }
                continue;
            }
            let has_quantizer = self.random.one_in(3);
            bits.flag(!has_quantizer);
            if has_quantizer {
                self.any(bits, 1);
                bits.put(1 + self.random.below(31), 5);
            }
            for block in 0..if self.has_all_chroma { 12 } else { 8 } {
                self.block(bits, block < 4, most_samples);
            }
        }
    }

    fn block(&mut self, bits: &mut BitWriter, is_luma: bool, most: u32) {
        let first = match is_luma || self.is_rgb {
            true => &FIRST,
            false => &FIRST_CHROMA,
        };
        let most_size = if self.random.one_in(20) { 19 } else { 11 };
        let size = self.random.below(most_size);
        bits.code(&codes(first), size as u16);
        self.any(bits, size);
        if size > 8 {
            bits.flag(true);
        }
        let mut next = 1;
        let mut table = 0;
        let ends_early = self.random.below(4) >= most;
        loop {
            let known = GROUPS[table];
            let group = known[self.random.below(known.len() as u32) as usize].0;
            let has_end = known.iter().any(|code| code.0 == 0);
            let group = match has_end && (next == 64 || ends_early) {
                true => 0,
                false => group,
            };
            // How many bits follow, and how many coefficients are zero at least.
            let (more, zeros) = match group {
                0 => (0, 0),
                1..=6 => (u32::from(group) - 1, 1 << (group - 1)),
                7..=12 => (u32::from(group) - 7, 1 << (group - 7)),
                13..=20 => (u32::from(group) - 12, 0),
                21 => (BIT_DEPTH + self.precision + 4, 0),
                _ => continue,
            };
            let zeros = zeros + self.random.below(zeros.max(1));
            if group > 0 && next + zeros > 63 {
                continue;
            }
            bits.code(&codes(known), group.into());
            match group {
                0 => return,
                1..=12 => bits.put(zeros - (1 << more), more),
                // FFmpeg cannot multiply larger ones.
                21 => bits.put(self.random.signed(9000) as u32 & ((1 << more) - 1), more),
                _ => self.any(bits, more),
            }
            next += zeros;
            if let 7..=12 = group {
                self.any(bits, 1);
            }
            next += u32::from(group > 6);
            table = match group {
                1..=6 => 1,
                7..=12 => 2,
                13..=20 => usize::from(group) - 10,
                _ => 11,
            };
        }
    }

    fn exact(&mut self, bits: &mut BitWriter, count: u32) {
        bits.put(1 + self.random.below((1 << BIT_DEPTH) - 1), BIT_DEPTH);
        let parameter = self.random.below(12);
        bits.put(if parameter == 0 { 15 } else { parameter }, 4);
        for _ in 0..count {
            let zeros = self.random.below(4) * self.random.below(5);
            bits.put(1, zeros.min(11) + 1);
            self.any(bits, if zeros >= 11 { BIT_DEPTH } else { parameter });
        }
    }
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let size = (1 + random.below(70), 1 + random.below(70));
    let is_rgb = random.one_in(3);
    let mut writer = Writer {
        is_rgb,
        has_all_chroma: is_rgb || random.one_in(2),
        random,
        stream: Vec::new(),
        macroblocks: size.0.div_ceil(16) * size.1.div_ceil(16),
        precision: 0,
    };
    writer.section(FIRST_LAYER, |writer, bits| writer.layer(bits, size));
    for _ in 0..3 {
        if writer.random.one_in(2) {
            writer.section(GROUP, |writer, bits| writer.any(bits, 64));
        }
        writer.picture();
    }
    writer.stream
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_studio_matches_ffmpeg() {
    compare_with_ffmpeg(Codec::Mpeg4, "studio.m4v", &["-f", "m4v"], write);
}
