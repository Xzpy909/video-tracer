//! Writes videos with random contents.

use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

use super::tables::{ADDRESSES, COEFFICIENTS, END, ESCAPE, PATTERNS, STUFFING, VECTORS};
use super::*;

struct Writer {
    random: Random,
    bits: BitWriter,
    /// How rare some things are in this video, and how large coefficients get.
    intra: u32,
    skipped: u32,
    largest: i32,
    quant: i32,
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let mut writer = Writer {
        intra: [2, 8, 40][random.below(3) as usize],
        skipped: [2, 5, 30][random.below(3) as usize],
        largest: [3, 20, 127][random.below(3) as usize],
        quant: 1,
        random,
        bits: BitWriter::default(),
    };
    let is_large = writer.random.one_in(4);
    let usual = (writer.intra, writer.skipped);
    // The first picture needs all macroblocks, without a prediction.
    (writer.intra, writer.skipped) = (1, u32::MAX);
    for time in 0..1 + writer.random.below(4) {
        writer.picture(time, is_large);
        (writer.intra, writer.skipped) = usual;
    }
    writer.bits.bytes
}

impl Writer {
    fn extra(&mut self) {
        while self.random.one_in(5) {
            self.bits.flag(true);
            self.bits.put(self.random.below(256), 8);
        }
        self.bits.flag(false);
    }

    fn picture(&mut self, time: u32, is_large: bool) {
        self.bits.put(0x10, 20);
        self.bits.put(time, 5);
        self.bits.put(self.random.below(8), 3);
        self.bits.flag(is_large);
        self.bits.put(3, 2);
        self.extra();
        for number in 1..=if is_large { 12 } else { 5 } {
            if is_large || number % 2 == 1 {
                self.bits.put(1, 16);
                self.bits.put(number, 4);
                self.quant();
                self.extra();
                self.group();
            }
        }
    }

    fn quant(&mut self) {
        self.quant = 1 + self.random.below(31) as i32;
        self.bits.put(self.quant as u32, 5);
    }

    fn group(&mut self) {
        let mut skipped = 0;
        for _ in 0..GROUP {
            if self.random.one_in(self.skipped) {
                skipped += 1;
                continue;
            }
            while self.random.one_in(30) {
                self.bits.code(&ADDRESSES, STUFFING);
            }
            self.bits.code(&ADDRESSES, skipped + 1);
            skipped = 0;
            self.macroblock();
        }
        while self.random.one_in(5) {
            self.bits.code(&ADDRESSES, STUFFING);
        }
    }

    fn macroblock(&mut self) {
        let is_intra = self.random.one_in(self.intra);
        let (zeros, kind) = loop {
            let zeros = self.random.below(10);
            let kind = Kind::new(zeros).unwrap();
            if kind.is_intra == is_intra {
                break (zeros, kind);
            }
        };
        self.bits.put(1, zeros + 1);
        if kind.has_quant {
            self.quant();
        }
        for _ in 0..if kind.has_vector { 2 } else { 0 } {
            let change = self.random.below(17);
            self.bits.code(&VECTORS, change as u16);
            if change > 0 {
                self.bits.flag(self.random.one_in(2));
            }
        }
        let mut count = if is_intra { 6 } else { 0 };
        if kind.has_pattern {
            let pattern = 1 + self.random.below(63);
            self.bits.code(&PATTERNS, pattern as u16);
            count = pattern.count_ones();
        }
        for _ in 0..count {
            self.block(is_intra);
        }
    }

    fn block(&mut self, is_intra: bool) {
        let mut place = 0;
        // FFmpeg does not limit coefficients, and many large ones together would be too much for
        // 16 bits.
        let mut room = (600 / self.quant).max(1);
        if is_intra {
            // Neither 0 nor 128.
            let mean = 1 + self.random.below(127) + 128 * self.random.below(2);
            self.bits.put(mean, 8);
            place = 1;
        }
        let mut is_first = !is_intra;
        loop {
            if !is_first && (room < 1 || self.random.one_in(4)) {
                break;
            }
            let run = self.random.below(64).min(self.random.below(12));
            place += run + 1;
            if place > 64 {
                if is_first {
                    place = 0;
                    continue;
                }
                break;
            }
            let level = loop {
                let level = self.random.signed(self.largest.min(room));
                if level != 0 {
                    break level;
                }
            };
            room -= level.abs();
            let code = (run + 1) << 8 | level.unsigned_abs();
            let is_known = COEFFICIENTS.iter().any(|known| u32::from(known.2) == code);
            if is_first && run == 0 && level.abs() == 1 {
                self.bits.flag(true);
                self.bits.flag(level < 0);
            } else if is_known && !self.random.one_in(10) {
                self.bits.code(&COEFFICIENTS, code as u16);
                self.bits.flag(level < 0);
            } else {
                self.bits.code(&COEFFICIENTS, ESCAPE);
                self.bits.put(run, 6);
                self.bits.put(level as u32 & 0xff, 8);
            }
            is_first = false;
        }
        self.bits.code(&COEFFICIENTS, END);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_h261_matches_ffmpeg() {
    // FFmpeg always warns that the first frame is not a key frame, so messages mean nothing.
    let options = ["-v", "fatal", "-f", "h261", "-idct", "simple"];
    compare_with_ffmpeg(Codec::H261, "h261", &options, write);
}
