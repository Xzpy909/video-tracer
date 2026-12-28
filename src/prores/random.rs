//! Writes frames of ProRes with random contents.

use super::tables::*;
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

struct Writer {
    random: Random,
    columns: usize,
    /// In a field, if there are any.
    rows: usize,
    is_444: bool,
    is_interlaced: bool,
    /// 0 for none, 1 for 8 bits and 2 for 16 bits.
    alpha: u8,
    has_colors: bool,
}

fn write(is_444: bool, seed: u64) -> Vec<u8> {
    writer(is_444, seed).frame()
}

fn writer(is_444: bool, seed: u64) -> Writer {
    let mut random = Random::new(seed);
    let is_interlaced = random.one_in(2);
    Writer {
        columns: 1 + random.below(20) as usize,
        rows: 1 + random.below(3) as usize,
        is_444,
        is_interlaced,
        alpha: random.below(3) as u8,
        has_colors: true,
        random,
    }
}

fn put_number(bytes: &mut Vec<u8>, value: usize) {
    bytes.extend(u16::try_from(value).unwrap().to_be_bytes());
}

impl Writer {
    fn frame(&mut self) -> Vec<u8> {
        let fields = 1 + usize::from(self.is_interlaced);
        // The size does not have to be a multiple of 16.
        let width = 16 * self.columns - 2 * self.random.below(8) as usize;
        let height = 16 * fields * self.rows - 2 * self.random.below(8) as usize;
        let kind = match self.is_interlaced {
            true => 1 + self.random.below(2) as u8,
            false => 0,
        };
        let has_matrix = [0; 2].map(|_| self.random.one_in(2));
        let mut out = vec![0; 4];
        out.extend(super::MAGIC);
        let count = has_matrix.iter().filter(|has_matrix| **has_matrix).count();
        put_number(&mut out, 20 + 64 * count);
        put_number(&mut out, 1);
        out.extend(b"trac");
        put_number(&mut out, width);
        put_number(&mut out, height);
        out.push(if self.is_444 { 0xc0 } else { 0x80 } | kind << 2);
        out.extend([0, 1, 1, 1, self.alpha, 0]);
        out.push(u8::from(has_matrix[0]) << 1 | u8::from(has_matrix[1]));
        for _ in 0..64 * count {
            out.push(2 + self.random.below(12) as u8);
        }
        for _ in 0..fields {
            self.picture(&mut out);
        }
        let size = u32::try_from(out.len()).unwrap();
        out[..4].copy_from_slice(&size.to_be_bytes());
        out
    }

    fn picture(&mut self, out: &mut Vec<u8>) {
        let start = out.len();
        let widest = self.random.below(4);
        out.extend([8 << 3, 0, 0, 0, 0, 0, 0, (widest << 4) as u8]);
        let mut slices = Vec::new();
        for _ in 0..self.rows {
            let mut left = self.columns;
            while left > 0 {
                let mut columns = 1 << widest;
                while columns > left {
                    columns /= 2;
                }
                slices.push(self.slice(columns));
                left -= columns;
            }
        }
        for slice in &slices {
            put_number(out, slice.len());
        }
        out.extend(slices.concat());
        let size = u32::try_from(out.len() - start).unwrap();
        out[start + 1..start + 5].copy_from_slice(&size.to_be_bytes());
    }

    fn slice(&mut self, columns: usize) -> Vec<u8> {
        let scale = match self.random.one_in(3) {
            // Even larger ones could leave the range of the transform.
            true => self.random.below(170),
            false => self.random.below(20),
        };
        let blocks = columns * if self.is_444 { 4 } else { 2 };
        let planes = match self.has_colors {
            true => [4 * columns, blocks, blocks].map(|blocks| self.plane(blocks, scale)),
            false => [self.plane(4 * columns, scale), Vec::new(), Vec::new()],
        };
        // The last size is only there if the header is longer.
        let is_long = self.alpha > 0 || self.random.one_in(2);
        let mut out = vec![if is_long { 8 << 3 } else { 6 << 3 }, scale as u8];
        for plane in &planes[..if is_long { 3 } else { 2 }] {
            put_number(&mut out, plane.len());
        }
        out.extend(planes.concat());
        if self.alpha > 0 {
            out.extend(self.alpha(256 * columns));
        }
        out
    }

    fn plane(&mut self, blocks: usize, scale: u32) -> Vec<u8> {
        // So that hardly any value leaves the range of the transform.
        let step = 8 * match scale {
            129.. => (scale.min(224) - 96) * 4,
            _ => scale.max(1),
        };
        let mut bits = BitWriter::default();
        let first = self.random.below((5000 / step).max(1));
        put_code(&mut bits, FIRST_DC, first);
        let mut code = 5;
        for _ in 1..blocks {
            let next = match self.random.one_in(6) {
                true => self.random.below((800 / step).max(2)),
                false => self.random.below(3),
            };
            put_code(&mut bits, DC[code.min(6) as usize], next);
            code = next;
        }
        let mut at = blocks - 1;
        let (mut run, mut level) = (4, 2);
        let is_dense = self.random.one_in(3);
        loop {
            let next = match (is_dense, self.random.one_in(5)) {
                (true, false) => self.random.below(6),
                (true, true) | (false, false) => self.random.below(40),
                (false, true) => self.random.below(400),
            };
            at += next as usize + 1;
            if at >= 64 * blocks {
                return bits.bytes;
            }
            put_code(&mut bits, RUNS[run.min(15) as usize], next);
            run = next;
            let next = match self.random.one_in(12) {
                true => self.random.below((2000 / step).max(2)),
                false => self.random.below((300 / step).clamp(2, 12)),
            };
            put_code(&mut bits, LEVELS[level.min(9) as usize], next);
            level = next + 1;
            // The sign.
            let is_negative = self.random.one_in(2);
            bits.flag(is_negative);
        }
    }

    fn alpha(&mut self, count: usize) -> Vec<u8> {
        let (size, small) = if self.alpha == 2 { (16, 7) } else { (8, 4) };
        let mut bits = BitWriter::default();
        let mut left = count;
        while left > 0 {
            let is_large = self.random.one_in(3);
            bits.flag(is_large);
            let change = self.random.below(1 << if is_large { size } else { small });
            bits.put(change, if is_large { size } else { small });
            left -= 1;
            if left == 0 {
                break;
            }
            // Whether there is another one right after it.
            if self.random.one_in(2) {
                bits.flag(true);
                continue;
            }
            bits.flag(false);
            let repeated = match self.random.one_in(3) {
                true => self.random.below(2048),
                false => 1 + self.random.below(15),
            };
            let repeated = repeated.min(left as u32);
            match repeated {
                1..16 => bits.put(repeated, 4),
                _ => bits.put(repeated, 4 + 11),
            }
            left -= repeated as usize;
        }
        bits.bytes
    }
}

fn put_code(bits: &mut BitWriter, code: Code, value: u32) {
    let first_golomb = (code.last_rice + 1) << code.rice;
    if value < first_golomb {
        bits.put(1, (value >> code.rice) + 1);
        bits.put(value & ((1 << code.rice) - 1), code.rice);
        return;
    }
    let value = value - first_golomb + (1 << code.golomb);
    let size = 32 - value.leading_zeros();
    let zeros = size - code.golomb + code.last_rice;
    bits.put(value, zeros + size);
}

/// FFmpeg gives the same since version 8, but another gray before that.
#[test]
fn frames_without_colors_are_gray() {
    for (is_444, gray) in [(false, 512), (true, 2048)] {
        let mut writer = writer(is_444, 1);
        writer.has_colors = false;
        let stream = writer.frame();
        let mut decoder = crate::Decoder::new(Codec::ProRes);
        decoder.set_fourcc(if is_444 { *b"ap4h" } else { *b"apcn" });
        decoder.decode(&stream, None).unwrap();
        let frame = decoder.next_frame().unwrap();
        for plane in [1, 2] {
            let mut samples = frame.rows_16(plane).unwrap().flatten();
            assert!(samples.all(|&sample| sample == gray));
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_prores_422_matches_ffmpeg() {
    let options = "-f image2 -pattern_type none -c:v prores -tag:v apcn";
    let options: Vec<_> = options.split(' ').collect();
    compare_with_ffmpeg(Codec::ProRes, "422.prores", &options, |seed| {
        write(false, seed)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_prores_4444_matches_ffmpeg() {
    let options = "-f image2 -pattern_type none -c:v prores -tag:v ap4h";
    let options: Vec<_> = options.split(' ').collect();
    compare_with_ffmpeg(Codec::ProRes, "4444.prores", &options, |seed| {
        write(true, seed)
    });
}
