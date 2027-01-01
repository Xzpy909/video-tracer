//! Writes videos with random contents.

use super::mobiclip::{fits, in_order};
use super::mobiclip_tables::*;
use super::playstation::swap;
use crate::Codec;
use crate::mjpeg::random::write_image;
use crate::mpeg2::tables::*;
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

type Size = (usize, usize);

/// Compares a video in an AVI file. Sides are a multiple of `multiple`.
fn compare_video(
    codec: Codec,
    name: &str,
    multiple: usize,
    write: impl Fn(&mut Random, Size) -> Vec<Vec<u8>> + Sync,
) {
    let write = |seed: u64| {
        let random = &mut Random::new(seed);
        let most = (128 / multiple) as u32;
        let size = [(); 2].map(|()| multiple * (1 + random.below(most) as usize));
        let packets = write(random, size.into());
        avi(*b"none", size.into(), &[], &packets)
    };
    let options = ["-cpuflags", "0", "-c:v", name, "-idct", "simple"];
    let decode = |file: &[u8]| decode_avi(codec, file);
    compare(&format!("{name}.avi"), &options, write, decode);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_thp_matches_ffmpeg() {
    compare_video(Codec::Thp, "thp", 1, |random, size| {
        let mut image = || write_image(random, size, true);
        (0..2).map(|_| image()).collect()
    });
}

fn blocks((width, height): Size) -> usize {
    width.div_ceil(16) * height.div_ceil(16)
}

/// Writes the change of the first coefficient of a block.
fn write_dc(random: &mut Random, bits: &mut BitWriter, plane: usize, before: &mut i32, most: i32) {
    let value = random.below(most as u32) as i32;
    let value = if random.one_in(2) { value } else { *before };
    let change = value - *before;
    *before = value;
    let size = 32 - change.unsigned_abs().leading_zeros();
    match plane {
        0 => bits.code(&DC_SIZES_LUMA, size as u16),
        _ => bits.code(&DC_SIZES_CHROMA, size as u16),
    }
    let stored = if change < 0 { change - 1 } else { change };
    bits.put(stored as u32 & ((1 << size) - 1), size);
}

/// Writes the other coefficients. `escape` writes one that has no code.
fn write_coefficients(
    random: &mut Random,
    bits: &mut BitWriter,
    codes: &[(u32, u8, u16)],
    escape: impl Fn(&mut Random, &mut BitWriter),
) {
    let mut next = 1;
    for _ in 0..random.below(12) {
        if random.one_in(6) {
            let run = random.below(8);
            next += run as usize + 1;
            if next > 64 {
                break;
            }
            bits.code(codes, ESCAPE);
            bits.put(run, 6);
            escape(random, bits);
            continue;
        }
        let (code, length, meaning) = codes[random.below(codes.len() as u32) as usize];
        if meaning >= END {
            continue;
        }
        next += usize::from(meaning >> 8) + 1;
        if next > 64 {
            break;
        }
        bits.put(code, length.into());
        bits.flag(random.one_in(2));
    }
    bits.code(codes, END);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mdec_matches_ffmpeg() {
    compare_video(Codec::Mdec, "mdec", 1, |random, size| {
        let mut packet = |_| {
            let mut bits = BitWriter::default();
            bits.put(random.below(u32::MAX), 32);
            bits.put(1 + random.below(20), 16);
            let version = 1 + random.below(3);
            bits.put(version, 16);
            let mut dc = [128; 3];
            for block in 0..6 * blocks(size) {
                let plane = [2, 1, 0, 0, 0, 0][block % 6];
                match version {
                    1 | 2 => bits.put(random.below(1023), 10),
                    _ => write_dc(random, &mut bits, plane, &mut dc[plane], 256),
                }
                write_coefficients(random, &mut bits, &COEFFICIENTS_0, |random, bits| {
                    let level = 1 + random.below(200);
                    let level = if random.one_in(2) {
                        level
                    } else {
                        1024 - level
                    };
                    bits.put(level, 10);
                });
            }
            swap(&bits.bytes)
        };
        (0..3).map(&mut packet).collect()
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_ipu_matches_ffmpeg() {
    compare_video(Codec::Ipu, "ipu", 1, |random, size| {
        let mut packet = |_| {
            let mut bits = BitWriter::default();
            let flags = random.below(256);
            let flag = |bit: u32| flags >> bit & 1 != 0;
            let (precision, is_mpeg1) = (flags & 3, flag(7));
            let codes = match flag(5) && !is_mpeg1 {
                true => &COEFFICIENTS_1,
                false => &COEFFICIENTS_0,
            };
            bits.put(flags, 8);
            let mut dc = [128 << precision; 3];
            for macroblock in 0..blocks(size) {
                if macroblock > 0 {
                    bits.flag(true);
                }
                let has_scale = random.one_in(4);
                bits.put(1, 1 + u32::from(has_scale));
                if flag(2) {
                    bits.flag(random.one_in(2));
                }
                if has_scale {
                    bits.put(1 + random.below(12), 5);
                }
                for plane in [0, 0, 0, 0, 1, 2] {
                    let most = if is_mpeg1 { 256 } else { 256 << precision };
                    write_dc(random, &mut bits, plane, &mut dc[plane], most);
                    write_coefficients(random, &mut bits, codes, |random, bits| {
                        let level = 1 + random.below(250);
                        let is_negative = random.one_in(2);
                        match (is_mpeg1, is_negative) {
                            (false, false) => bits.put(level, 12),
                            (false, true) => bits.put(4096 - level, 12),
                            (true, false) if level < 128 => bits.put(level, 8),
                            (true, true) if level < 128 => bits.put(256 - level, 8),
                            (true, false) => bits.put(level, 16),
                            (true, true) => bits.put(0x8000 | (256 - level), 16),
                        }
                    });
                }
            }
            bits.align();
            // FFmpeg wants the start of the next part here.
            bits.bytes.extend([0, 0, 1, 0xb0]);
            bits.bytes
        };
        (0..3).map(&mut packet).collect()
    });
}

/// A number with zeros in front.
fn number(bits: &mut BitWriter, value: u32) {
    let size = (value + 1).ilog2();
    bits.put(value + 1, 2 * size + 1);
}

fn signed(bits: &mut BitWriter, value: i32) {
    number(bits, 2 * value.unsigned_abs() - u32::from(value > 0));
}

/// Writes MobiClip.
struct Clip<'a> {
    random: &'a mut Random,
    bits: BitWriter,
    size: Size,
    table: usize,
    version: usize,
    /// How many pictures there are to predict from.
    others: u32,
    rarity: u32,
}

impl Clip<'_> {
    fn coefficients(&mut self, size: usize) {
        let codes = in_order(LENGTHS.into_iter().zip(MEANINGS[self.table]));
        let codes: Vec<_> = codes.collect();
        let mut left = size * size;
        loop {
            let index = self.random.below(codes.len() as u32) as usize;
            let (code, length, meaning) = codes[index];
            let (is_last, mut run, level) = (meaning >> 11 == 1, meaning >> 5 & 63, meaning & 31);
            if level == 0 {
                continue;
            }
            let is_last = is_last || left < 4;
            let (_, escape_length, _) = codes[codes.iter().position(|code| code.2 == 0).unwrap()];
            let kind = self.random.below(12);
            let half = 64 * usize::from(meaning >> 11 == 1);
            if kind == 1 {
                run += u16::from(MORE_RUN[self.table][half + usize::from(level)]);
            }
            if kind != 2 && is_last != (meaning >> 11 == 1) {
                continue;
            }
            if usize::from(run) >= left {
                if left < 4 {
                    // There is always room for one without a run.
                    self.bits.put(0, escape_length.into());
                    self.bits.put(3, 2);
                    self.bits.flag(true);
                    self.bits.put(0, 6);
                    self.bits.put(1, 12);
                    return;
                }
                continue;
            }
            left -= usize::from(run) + 1;
            if left == 0 && !is_last && kind != 2 {
                left += usize::from(run) + 1;
                continue;
            }
            if kind < 3 {
                self.bits.put(0, escape_length.into());
                self.bits
                    .put([0, 2, 3][kind as usize], [1, 2, 2][kind as usize]);
            }
            if kind == 2 {
                self.bits.flag(is_last || left == 0);
                self.bits.put(run.into(), 6);
                let level = self.random.signed(200);
                self.bits.put(level as u32 & 0xfff, 12);
            } else {
                self.bits.put(code, length.into());
                self.bits.flag(self.random.one_in(2));
            }
            if is_last || left == 0 {
                return;
            }
        }
    }

    /// Writes the mode of a block, and gives it.
    fn mode(&mut self, modes: &mut [u8; 20], (x, y): Size, size: usize) -> u8 {
        let index = y & 12 | (x / 4 % 4);
        let beside = if index % 4 == 0 { 9 } else { modes[index + 3] };
        let expected = match modes[index].min(beside) {
            9 => 3,
            mode => mode,
        };
        let mode = self.random.below(9) as u8;
        self.bits.flag(mode == expected);
        if mode != expected {
            self.bits.put((mode - u8::from(mode > expected)).into(), 3);
        }
        modes[index + 4] = mode;
        if size == 8 {
            for near in [5, 8, 9] {
                modes[index + near] = mode;
            }
        }
        mode
    }

    fn slope(&mut self) {
        let change = self.random.signed(40);
        signed(&mut self.bits, change);
    }

    fn block(&mut self, place: Size, modes: &mut Option<[u8; 20]>, has_coefficients: bool) {
        let parts = if has_coefficients {
            self.random.below(17)
        } else {
            0
        };
        if has_coefficients {
            number(&mut self.bits, parts);
        }
        let (count, size) = if parts == 0 { (1, 8) } else { (4, 4) };
        for part in 0..count {
            let place = (place.0 + 4 * (part & 1), place.1 + 4 * (part / 2));
            if let Some(modes) = modes
                && self.mode(modes, place, size) == 2
            {
                self.slope();
            }
            let has_coefficients = match parts {
                0 => has_coefficients,
                _ => PARTS_INTRA[parts as usize - 1] >> part & 1 != 0,
            };
            if has_coefficients {
                self.coefficients(size);
            }
        }
    }

    fn flags(&mut self, all: &[u8; 64]) -> u8 {
        let index = match self.random.one_in(self.rarity) {
            true => self.random.below(64),
            false => 0,
        };
        number(&mut self.bits, index);
        all[index as usize]
    }

    /// Writes a macroblock that only needs what is around it.
    fn intra(&mut self, (x, y): Size, has_modes: bool) {
        let flags = self.flags(&BLOCKS_INTRA);
        let mut modes = has_modes.then_some([9; 20]);
        let common = |clip: &mut Self, slopes: u32| {
            let mode = clip.random.below(8);
            clip.bits.put(mode, 3);
            if mode == 2 {
                (0..slopes).for_each(|_| clip.slope());
            }
        };
        if !has_modes {
            common(self, 1);
        }
        for block in 0..4 {
            let place = (x + 8 * (block & 1), y + 8 * (block / 2));
            self.block(place, &mut modes, flags >> block & 1 != 0);
        }
        common(self, 2);
        for block in 4..6 {
            self.block((x / 2, y / 2), &mut None, flags >> block & 1 != 0);
        }
    }

    /// Writes how a block comes from other pictures. Gives the last vector.
    fn inter(
        &mut self,
        place: Size,
        size: Size,
        expected: [i32; 2],
        is_whole: bool,
    ) -> Option<[i32; 2]> {
        let index = |size: usize| (16 / size).ilog2() as usize;
        let codes = KINDS[self.version][4 * index(size.1) + index(size.0)];
        let codes = in_order(codes.iter().map(|&(length, kind)| (length, kind.into())));
        let codes: Vec<_> = codes.collect();
        let is_inside = |vector: [i32; 2]| {
            (0..2).all(|shift| {
                fits(
                    place.0 >> shift,
                    size.0 >> shift,
                    vector[0] >> shift,
                    self.size.0 >> shift,
                )
                .is_some()
                    && fits(
                        place.1 >> shift,
                        size.1 >> shift,
                        vector[1] >> shift,
                        self.size.1 >> shift,
                    )
                    .is_some()
            })
        };
        loop {
            let (code, length, kind) = codes[self.random.below(codes.len() as u32) as usize];
            match kind {
                0 if !is_inside(expected) => continue,
                1..=5 if u32::from(kind) > self.others => continue,
                6..=7 if !is_whole => continue,
                _ => {}
            }
            self.bits.put(code, length.into());
            match kind {
                0 => return Some(expected),
                1..=5 => {
                    let vector = loop {
                        let vector = [(); 2].map(|()| self.random.signed(60));
                        if is_inside(vector) {
                            break vector;
                        }
                    };
                    (0..2).for_each(|side| signed(&mut self.bits, vector[side] - expected[side]));
                    return Some(vector);
                }
                6..=7 => {
                    self.intra(place, kind == 7);
                    return None;
                }
                _ => {
                    let (half, step) = match kind {
                        8 => ((size.0, size.1 / 2), (0, size.1 / 2)),
                        _ => ((size.0 / 2, size.1), (size.0 / 2, 0)),
                    };
                    self.inter(place, half, expected, false);
                    let place = (place.0 + step.0, place.1 + step.1);
                    return self.inter(place, half, expected, false);
                }
            }
        }
    }

    /// Writes the coefficients of a block that came from another picture.
    fn rest(&mut self) {
        let parts = self.random.below(16);
        number(&mut self.bits, parts);
        match parts {
            0 => self.coefficients(8),
            _ => {
                let count = PARTS_INTER[parts as usize].count_ones();
                (0..count).for_each(|_| self.coefficients(4));
            }
        }
    }

    fn picture(&mut self, scale: &mut i32) {
        let is_key = self.others == 0 || self.random.one_in(5);
        self.bits.flag(is_key);
        let places = (0..self.size.1).step_by(16);
        let width = self.size.0;
        let places = places.flat_map(|y| (0..width).step_by(16).map(move |x| (x, y)));
        if is_key {
            self.table = self.random.below(2) as usize;
            *scale = 12 + self.random.below(30) as i32;
            self.bits.put(self.version as u32, 1);
            self.bits.put(self.table as u32, 1);
            self.bits.put(*scale as u32, 6);
            for place in places {
                let has_modes = self.random.one_in(2);
                self.bits.flag(has_modes);
                self.intra(place, has_modes);
            }
        } else {
            self.table = 0;
            let new = 12 + self.random.below(30) as i32;
            signed(&mut self.bits, new - *scale);
            *scale = new;
            let mut vectors = vec![[0; 2]; width / 16 + 2];
            for place in places {
                let at = place.0 / 16;
                let expected = [0, 1].map(|side| {
                    let mut all = [0, 1, 2].map(|near| vectors[at + near][side]);
                    all.sort_unstable();
                    all[1]
                });
                let vector = self.inter(place, (16, 16), expected, true);
                vectors[at + 1] = vector.unwrap_or_default();
                if vector.is_some() {
                    let flags = self.flags(&BLOCKS_INTER);
                    (0..flags.count_ones()).for_each(|_| self.rest());
                }
            }
        }
        self.others = (self.others + 1).min(5);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mobiclip_matches_ffmpeg() {
    compare_video(Codec::MobiClip, "mobiclip", 16, |random, size| {
        let version = random.below(2) as usize;
        let rarity = 1 + random.below(3);
        let mut clip = Clip {
            random,
            bits: BitWriter::default(),
            size,
            table: 0,
            version,
            others: 0,
            rarity,
        };
        let mut scale = 0;
        let mut packet = |_| {
            clip.picture(&mut scale);
            let bytes = std::mem::take(&mut clip.bits).bytes;
            swap(&bytes)
        };
        (0..8).map(&mut packet).collect()
    });
}
