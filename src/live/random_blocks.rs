//! Random videos with transformed blocks, whose frames are compared with those of FFmpeg.

use std::fs;

use super::random::SmallBits;
use super::speedhq_tables::COEFFICIENTS;
use crate::codec::Codec;
use crate::mpeg2::tables::{DC_SIZES_CHROMA, DC_SIZES_LUMA, END, ESCAPE};
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Random values for the coefficients after the first one, by their order in the stream.
fn random_block(random: &mut Random, scale: i32) -> [i32; 64] {
    let most = (40 / scale).max(1);
    let mut block = [0; 64];
    let count = match random.below(5) {
        0 => 0,
        1 => random.below(64),
        _ => random.below(8),
    };
    for _ in 0..count {
        let range = if random.one_in(2) { 64 } else { 10 };
        let most = if random.one_in(6) { most } else { most.min(3) };
        block[1 + random.below(range - 1) as usize] = random.signed(most);
    }
    block
}

struct Codes {
    values: Vec<(u32, u8, u16)>,
}

impl Codes {
    fn put(&self, bits: &mut SmallBits, value: u16) -> bool {
        let found = self.values.iter().find(|code| code.2 == value);
        if let Some(&(code, length, _)) = found {
            bits.put(code.reverse_bits() >> (32 - length), length.into());
        }
        found.is_some()
    }
}

struct SpeedHq {
    dc_sizes: [Codes; 2],
    coefficients: Codes,
    scale: i32,
}

impl SpeedHq {
    fn write_block(
        &self,
        random: &mut Random,
        bits: &mut SmallBits,
        is_chroma: bool,
        dc: &mut i32,
    ) {
        let new = match random.below(4) {
            0 => *dc,
            1 => 200 + random.below(1600) as i32,
            _ => (*dc + random.signed(60)).clamp(200, 1800),
        };
        let difference = *dc - new;
        *dc = new;
        let size = 32 - difference.unsigned_abs().leading_zeros();
        assert!(self.dc_sizes[usize::from(is_chroma)].put(bits, size as u16));
        let value = difference - i32::from(difference < 0);
        bits.put(value as u32 & ((1 << size) - 1), size);

        let mut zeros = 0;
        for &level in &random_block(random, self.scale / 8 + 1)[1..] {
            // There is a code for zeros too.
            if level == 0 && (zeros > 62 || !random.one_in(200)) {
                zeros += 1;
                continue;
            }
            let value = (zeros << 8) as u16 | level.unsigned_abs().min(255) as u16;
            if level != 0 && !random.one_in(10) && self.coefficients.put(bits, value) {
                bits.put((level < 0).into(), 1);
            } else {
                self.coefficients.put(bits, ESCAPE);
                bits.put(zeros, 6);
                bits.put((level + 2048) as u32, 12);
            }
            zeros = 0;
        }
        self.coefficients.put(bits, END);
    }
}

/// Writes 16x8 samples of transparency. Most of them are like the row above.
fn write_alpha(random: &mut Random, bits: &mut SmallBits) {
    let count = match random.below(3) {
        0 => 0,
        1 => random.below(6),
        _ => random.below(100),
    };
    let mut at = 0;
    for _ in 0..count {
        let most = if random.one_in(2) { 3 } else { 40 };
        let run = random.below(most);
        if at + run >= 128 {
            break;
        }
        at += run + 1;
        match run {
            0 if !random.one_in(5) => bits.put(0, 1),
            1..=4 if !random.one_in(5) => bits.put(1 | (run - 1) << 2, 4),
            _ => bits.put(7 | run << 3, 10),
        }
        let sign = random.below(2);
        match random.below(3) {
            0 => bits.put(1 | sign << 1, 2),
            1 => bits.put(2 | sign << 2 | random.below(4) << 3, 5),
            _ => bits.put(random.below(256) << 2, 10),
        }
    }
    bits.put(3, 3);
}

/// Writes the four slices of a frame or a field.
fn write_field(
    random: &mut Random,
    writer: &SpeedHq,
    kind: u8,
    (width, rows): (usize, usize),
) -> Vec<u8> {
    let chroma = match kind {
        0 | 1 => 1,
        4 | 5 | 9 => 4,
        _ => 2,
    };
    let is_half = chroma < 4 && width % 16 == 8;
    let mut field = Vec::new();
    for slice in 0..4 {
        let mut lines: Vec<_> = (slice..rows).step_by(4).map(|_| width / 16).collect();
        if chroma == 4 {
            lines
                .iter_mut()
                .for_each(|count| *count = width.div_ceil(16));
        }
        if slice == 3 && is_half {
            lines.extend(vec![1; rows]);
        }
        let mut bits = SmallBits::default();
        for count in lines {
            let mut dc = [1024; 4];
            for _ in 0..count {
                for _ in 0..4 {
                    writer.write_block(random, &mut bits, false, &mut dc[0]);
                }
                for index in 0..2 * chroma {
                    writer.write_block(random, &mut bits, true, &mut dc[1 + index % 2]);
                }
                match kind {
                    1 | 3 | 5 => (0..2).for_each(|_| write_alpha(random, &mut bits)),
                    7 | 9 => {
                        for _ in 0..4 {
                            writer.write_block(random, &mut bits, false, &mut dc[3]);
                        }
                    }
                    _ => {}
                }
            }
        }
        // The size is not exact.
        bits.bytes.resize(bits.bytes.len() + 4, 0);
        field.extend(&(bits.bytes.len() as u32 + 3).to_le_bytes()[..3]);
        field.extend(bits.bytes);
    }
    field
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_speedhq_matches_ffmpeg() {
    for_each_seed("shq.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let kind = [0, 1, 2, 3, 4, 5, 7, 9][random.below(8) as usize];
        // FFmpeg writes outside of the frame if the last rows of fields are not complete.
        let size = (
            8 * (1 + random.below(10) as usize),
            32 * (1 + random.below(3) as usize) - 2 * random.below(4) as usize,
        );
        let quality = [0, 50, 90, 99][random.below(4) as usize];
        let writer = SpeedHq {
            dc_sizes: [DC_SIZES_LUMA, DC_SIZES_CHROMA].map(|codes| Codes {
                values: codes.to_vec(),
            }),
            coefficients: Codes {
                values: COEFFICIENTS.to_vec(),
            },
            scale: 100 - i32::from(quality),
        };
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let mut packet = vec![quality];
                if random.one_in(2) {
                    let field = write_field(random, &writer, kind, (size.0, size.1.div_ceil(16)));
                    let end = field.len() as u32;
                    let second = if random.one_in(2) { 4 } else { end };
                    packet.extend(&second.to_le_bytes()[..3]);
                    packet.extend(field);
                } else {
                    let size = (size.0, size.1.div_ceil(32));
                    let first = write_field(random, &writer, kind, size);
                    packet.extend(&(4 + first.len() as u32).to_le_bytes()[..3]);
                    packet.extend(first);
                    packet.extend(write_field(random, &writer, kind, size));
                }
                packet
            })
            .collect();
        let file = avi([b'S', b'H', b'Q', b'0' + kind], size, &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &["-idct", "simple"]);
        (decode_avi(Codec::SpeedHq, &file), expected)
    });
}

/// Writes numbers, and how many zeros come after each zero.
fn write_numbers(random: &mut Random, numbers: &[Vec<i32>; 3]) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let put = |bits: &mut BitWriter, number: u32| {
        let size = (number + 1).ilog2();
        bits.put(0, size);
        bits.put(number + 1, size + 1);
    };
    let all: Vec<_> = numbers.iter().flatten().copied().collect();
    let ends = [numbers[0].len(), numbers[0].len() + numbers[1].len()];
    let mut skip = 0;
    for (index, &number) in all.iter().enumerate() {
        if ends.contains(&index) {
            bits.align();
        }
        if skip > 0 {
            skip -= 1;
            continue;
        }
        put(&mut bits, (number << 1 ^ number >> 31) as u32);
        if number == 0 {
            let zeros = all[index + 1..]
                .iter()
                .take_while(|&&next| next == 0)
                .count();
            skip = match random.one_in(8) {
                true => random.below(zeros as u32 + 1) as usize,
                false => zeros,
            };
            put(&mut bits, skip as u32);
        }
    }
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vmix_matches_ffmpeg() {
    for_each_seed("vmx1.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| 2 * (1 + random.below(40) as usize));
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let quality = match random.below(3) {
                    0 => random.below(256) as u8,
                    _ => 80 + random.below(20) as u8,
                };
                let scale = if quality < 36 {
                    1
                } else {
                    100 - i32::from(quality.min(99))
                };
                let shift = if random.one_in(2) {
                    random.below(4) as u8
                } else {
                    0
                };
                let mut packet = match shift {
                    0 if random.one_in(2) => vec![1, quality, 0],
                    _ => vec![3, shift, 0, quality, 0],
                };
                let mut all = [Vec::new(), Vec::new()];
                for _ in 0..size[1].div_ceil(16) {
                    let mut first = [(); 3].map(|()| Vec::new());
                    let mut others = [(); 3].map(|()| Vec::new());
                    for plane in 0..3 {
                        let blocks = 2 * (size[0] >> plane.min(1)).div_ceil(8);
                        let middle = if plane == 0 { 0 } else { 1024 };
                        let mut dc = 0;
                        for _ in 0..blocks {
                            let new = match random.below(3) {
                                0 if dc != 0 => dc,
                                _ => (middle + random.signed(800)) >> shift,
                            };
                            first[plane].push(new - dc);
                            dc = new;
                            others[plane].extend(random_block(random, scale / 8 + 1));
                        }
                    }
                    all[0].push(write_numbers(random, &first));
                    all[1].push(write_numbers(random, &others));
                }
                for row in all.iter().flatten() {
                    packet.extend((row.len() as u32).to_le_bytes());
                    packet.extend(row);
                }
                packet
            })
            .collect();
        let file = avi(*b"VMX1", (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &[]);
        (decode_avi(Codec::Vmix, &file), expected)
    });
}
