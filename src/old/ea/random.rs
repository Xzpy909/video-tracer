//! Writes videos in the formats of Electronic Arts with random contents.

use std::fs;

use super::super::{SmallBits, bytes, unpack};
use super::Block;
use crate::Codec;
use crate::mpeg2::tables::{COEFFICIENTS_0, DC_SIZES_CHROMA, DC_SIZES_LUMA, END, ESCAPE};
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};
use crate::scan::ZIGZAG;

/// Writes a packet for a picture of this size. The number says which one it is.
type Write = fn(&mut Random, (usize, usize), u32) -> Vec<u8>;

fn compare(codec: Codec, name: &str, unit: usize, write: Write) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| unit * (16 / unit + random.below(64 / unit as u32) as usize));
        let size = (size[0], size[1]);
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| write(random, size, number))
            .collect();
        let file = avi(*b"EA  ", size, &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &["-r", "15", "-c:v", &format!("ea{name}")]);
        if matches!(codec, Codec::EaCmv | Codec::EaTgv) {
            expected = unpack(&expected, size.0 * size.1, "pal8");
        }
        (decode_avi(codec, &file), expected)
    });
}

fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let size = 8 + data.len() as u32;
    [name, &size.to_le_bytes(), data].concat()
}

fn word(value: usize) -> [u8; 2] {
    (value as u16).to_le_bytes()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_eacmv_matches_ffmpeg() {
    compare(Codec::EaCmv, "cmv", 4, |random, size, number| {
        let mut packet = Vec::new();
        if number == 0 || random.one_in(4) {
            let (first, count) = match number {
                0 => (0, 256),
                _ => (random.below(256), random.below(300)),
            };
            let header = [0, size.0, size.1, 0, 15, first as usize, count as usize];
            let mut header: Vec<u8> = header.into_iter().flat_map(word).collect();
            header.splice(..2, [0; 4]);
            header.extend(bytes(random, 3 * count as usize));
            packet.extend(chunk(b"MVIh", &header));
        }
        let pixels = size.0 * size.1;
        if number == 0 || random.one_in(5) {
            let picture = bytes(random, pixels);
            packet.extend(chunk(b"MVIf", &[&[0, 0], &picture[..]].concat()));
            return packet;
        }
        let (mut kinds, mut new) = (vec![1, 0], Vec::new());
        for _ in 0..pixels / 16 {
            kinds.push(if random.one_in(2) {
                0xff
            } else {
                random.below(255) as u8
            });
            if kinds.last() == Some(&0xff) {
                // There is no picture before the last one at first.
                if number > 1 && random.one_in(2) {
                    new.push(random.below(255) as u8);
                } else {
                    new.push(0xff);
                    new.extend(bytes(random, 16));
                }
            }
        }
        packet.extend(chunk(b"MVIf", &[kinds, new].concat()));
        packet
    });
}

/// Packs random pixels with all kinds of codes.
fn pack(random: &mut Random, pixels: usize) -> Vec<u8> {
    let has_size = random.one_in(2);
    let mut packed = vec![0x10 | u8::from(has_size), 0xfb];
    packed.resize(if has_size { 5 } else { 2 }, 0);
    packed.extend(&(pixels as u32).to_be_bytes()[1..]);
    let mut done = 0;
    while done < pixels {
        let left = pixels - done;
        let mut new = random.below(4) as usize;
        let kind = random.below(4);
        let (most_distance, lengths) = [(1 << 10, 3..11), (1 << 14, 4..68), (1 << 17, 5..1029)]
            .get(kind as usize)
            .cloned()
            .unwrap_or((0, 0..0));
        let most = if random.one_in(4) {
            lengths.len()
        } else {
            lengths.len().min(20)
        };
        if most == 0 || done + new == 0 || left < new + lengths.start {
            if left < 4 {
                new = left;
                packed.push(0xfc | new as u8);
            } else {
                new = 4 * (1 + random.below((left / 4).min(28) as u32) as usize);
                packed.push(0xe0 | (new / 4 - 1) as u8);
            }
            packed.extend(bytes(random, new));
            done += new;
            continue;
        }
        let length = lengths.start + random.below(most as u32) as usize;
        let length = length.min(left - new);
        let back = random.below(most_distance.min(done + new) as u32) as usize;
        let more = length - lengths.start;
        match kind {
            0 => packed.extend([(back >> 8 << 5 | more << 2 | new) as u8, back as u8]),
            1 => packed.extend([
                (0x80 | more) as u8,
                (new << 6 | back >> 8) as u8,
                back as u8,
            ]),
            _ => packed.extend([
                (0xc0 | back >> 16 << 4 | more >> 8 << 2 | new) as u8,
                (back >> 8) as u8,
                back as u8,
                more as u8,
            ]),
        }
        packed.extend(bytes(random, new));
        done += new + length;
    }
    // FFmpeg wants to see something behind the last code.
    packed.push(0xfc);
    packed
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_eatgv_matches_ffmpeg() {
    compare(Codec::EaTgv, "tgv", 4, |random, size, number| {
        if number == 0 || random.one_in(5) {
            let count = if number == 0 {
                256
            } else {
                random.below(257) as usize
            };
            let header = [size.0, size.1, 0, count, 0, 0];
            let mut data: Vec<u8> = header.into_iter().flat_map(word).collect();
            data.extend(bytes(random, 3 * count));
            data.extend(pack(random, size.0 * size.1));
            return chunk(b"kVGT", &data);
        }
        let counts = [random.below(40), random.below(20), 1 + random.below(20)];
        let all = counts.iter().sum::<u32>();
        let bits = 32 - all.leading_zeros() + random.below(4) * random.below(6);
        let header = [counts[0], counts[1], counts[2], bits, 0, 0];
        let mut data: Vec<u8> = header.into_iter().flat_map(|n| word(n as usize)).collect();
        let mut writer = SmallBits::default();
        let vectors: Vec<_> = (0..counts[0])
            .map(|_| [random.signed(30), random.signed(30)])
            .collect();
        for &value in vectors.iter().flatten() {
            writer.put(value as u32 & 0x3ff, 10);
        }
        writer.align(32);
        data.extend(writer.bytes);
        data.extend(bytes(random, (16 * counts[1] + 8 * counts[2]) as usize));
        let mut writer = SmallBits::default();
        for y in 0..size.1 / 4 {
            for x in 0..size.0 / 4 {
                let is_inside = |place: usize, change: i32, size: usize| {
                    let place = 4 * place as i32 + change;
                    place >= 0 && place as usize + 4 <= size
                };
                let number = loop {
                    let number = random.below(all);
                    match vectors.get(number as usize) {
                        Some(v) if !is_inside(x, v[0], size.0) => {}
                        Some(v) if !is_inside(y, v[1], size.1) => {}
                        _ => break number,
                    }
                };
                writer.put(number, bits);
            }
        }
        data.extend(writer.bytes);
        chunk(b"fVGT", &data)
    });
}

/// Random values for the coefficients after the first one, by their order in the stream.
fn random_block(random: &mut Random, most: i32) -> [i32; 64] {
    let mut block = [0; 64];
    let count = if random.one_in(3) {
        random.below(40)
    } else {
        random.below(6)
    };
    for _ in 0..count {
        let most = if random.one_in(6) { most } else { 4 };
        block[1 + random.below(63) as usize] = random.signed(most);
    }
    block
}

fn write_tgq_block(random: &mut Random, bits: &mut SmallBits, is_short: bool) {
    bits.put(random.below(256), 8);
    let block = match is_short {
        true => [0; 64],
        false => random_block(random, 128),
    };
    let mut at = 1;
    while at < 64 {
        let zeros = block[at..].iter().take_while(|&&value| value == 0).count();
        let value = block[(at + zeros).min(63)];
        match (zeros, value) {
            (1, _) | (2.., _) if zeros == 1 || random.one_in(4) => {
                bits.put(0, 3);
                at += 1;
            }
            (2.., _) if random.one_in(4) => {
                bits.put(4, 3);
                at += 2;
            }
            (1.., _) => {
                bits.put(1 | (zeros as u32) << 2, 8);
                at += zeros;
            }
            (_, 1) => bits.put(2, 3),
            (_, -1) => bits.put(6, 3),
            (_, -31..=31) if value != -1 => bits.put(3 | (value as u32 & 0x3f) << 2, 8),
            _ => bits.put(0xff | (value as u32 & 0xff) << 8, 16),
        }
        at += usize::from(zeros == 0);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_eatgq_matches_ffmpeg() {
    compare(Codec::EaTgq, "tgq", 1, |random, size, number| {
        let is_large = random.one_in(2);
        let header = [size.0, size.1].map(|size| match is_large {
            true => (size as u16).to_be_bytes(),
            false => word(size),
        });
        let mut data = header.concat();
        data.extend([random.below(101) as u8, 0, 0, 0]);
        for y in 0..size.1.div_ceil(16) {
            for x in 0..size.0.div_ceil(16) {
                let vector = [random.signed(8).min(7), random.signed(8).min(7)];
                let is_inside = |at: usize, change: i32, size: usize| {
                    let at = 16 * at as i32 - change;
                    at >= 0 && at as usize + 16 <= size
                };
                let is_inside = is_inside(x, vector[0], size.0) && is_inside(y, vector[1], size.1);
                match random.below(6) {
                    0 if number > 0 && is_inside => {
                        data.extend([1, ((vector[0] & 15) << 4 | vector[1] & 15) as u8]);
                    }
                    1 => data.extend([&[3][..], &bytes(random, 3)].concat()),
                    2 => data.extend([&[6][..], &bytes(random, 6)].concat()),
                    3 => data.extend([&[12][..], &bytes(random, 12)].concat()),
                    _ => loop {
                        let mut bits = SmallBits::default();
                        for _ in 0..6 {
                            let is_short = random.one_in(3);
                            write_tgq_block(random, &mut bits, is_short);
                        }
                        bits.bytes.resize(bits.bytes.len().max(13), 0);
                        if let Ok(size) = u8::try_from(bits.bytes.len()) {
                            data.push(size);
                            data.extend(bits.bytes);
                            break;
                        }
                    },
                }
            }
        }
        if (data.len() + 8).is_multiple_of(256) {
            // The size would not show which byte comes first.
            data.push(0);
        }
        let mut packet = chunk(b"TGQs", &data);
        if is_large {
            packet[4..8].reverse();
        }
        packet
    });
}

/// Writes coefficients with the codes of MPEG-1. `escape` writes the number of zeros and a value.
fn write_coefficients(
    random: &mut Random,
    bits: &mut BitWriter,
    block: &[i32; 64],
    escape: impl Fn(&mut BitWriter, u32, i32),
) {
    let mut zeros = 0;
    for &value in &block[1..] {
        if value == 0 {
            zeros += 1;
            continue;
        }
        let code = (zeros << 8) as u16 | value.unsigned_abs().min(255) as u16;
        let has_code = COEFFICIENTS_0.iter().any(|known| known.2 == code);
        if has_code && !random.one_in(10) {
            bits.code(&COEFFICIENTS_0, code);
            bits.flag(value < 0);
        } else {
            bits.code(&COEFFICIENTS_0, ESCAPE);
            escape(bits, zeros, value);
        }
        zeros = 0;
    }
    bits.code(&COEFFICIENTS_0, END);
}

/// Swaps the bytes of each word.
fn swapped(mut bits: BitWriter, size: usize) -> Vec<u8> {
    // A few more, because FFmpeg looks ahead.
    bits.bytes
        .resize(bits.bytes.len().next_multiple_of(size) + size, 0);
    bits.bytes.chunks_mut(size).for_each(<[u8]>::reverse);
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_eatqi_matches_ffmpeg() {
    compare(Codec::EaTqi, "tqi", 1, |random, size, _| {
        let mut data = [word(size.0), word(size.1)].concat();
        let quality = if random.one_in(5) {
            random.below(256)
        } else {
            60 + random.below(48)
        };
        data.extend([quality as u8, 0, 0, 0]);
        let mut bits = BitWriter::default();
        let mut last = [0; 3];
        for _ in 0..size.0.div_ceil(16) * size.1.div_ceil(16) {
            for plane in [0, 0, 0, 0, 1, 2] {
                let first = random.below(256) as i32;
                let value = first - last[plane];
                last[plane] = first;
                let size = 32 - value.unsigned_abs().leading_zeros();
                let codes = if plane == 0 {
                    &DC_SIZES_LUMA
                } else {
                    &DC_SIZES_CHROMA
                };
                bits.code(codes, size as u16);
                let value = value - i32::from(value < 0);
                bits.put(value as u32 & ((1 << size) - 1), size);
                let block = random_block(random, 255);
                write_coefficients(random, &mut bits, &block, |bits, zeros, value| {
                    bits.put(zeros, 6);
                    match value {
                        128.. => bits.put(value as u32, 16),
                        ..=-128 => bits.put(0x8000 | (value + 256) as u32, 16),
                        _ => bits.put(value as u32 & 0xff, 8),
                    }
                });
            }
        }
        data.extend(swapped(bits, 4));
        data
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_eamad_matches_ffmpeg() {
    compare(Codec::EaMad, "mad", 2, |random, size, number| {
        let is_key = number == 0 || random.one_in(4);
        let name = match is_key {
            true => b"MADk",
            false => [b"MADm", b"MADe"][random.below(2) as usize],
        };
        let mut data = vec![0; 8];
        data.extend([word(size.0), word(size.1)].concat());
        let quantizer = if random.one_in(5) {
            random.below(256)
        } else {
            1 + random.below(20)
        };
        data.extend([0, quantizer as u8, 0, 0]);
        let mut bits = BitWriter::default();
        let write_number = |bits: &mut BitWriter, value: i32| match value {
            0 => bits.put(0, 1),
            1.. => bits.put(0x20 | (value - 1) as u32, 6),
            _ => bits.put(0x30 | (value + 16) as u32, 6),
        };
        for y in 0..size.1.div_ceil(16) {
            for x in 0..size.0.div_ceil(16) {
                let vector = [random.signed(16), random.signed(16)];
                // The blocks have to stay inside of the picture, or FFmpeg does not copy them.
                let is_inside = |at: usize, change: i32, size: usize| {
                    let at = 16 * at as i32 + change;
                    at >= 0 && at as usize + 16 <= size
                };
                let is_inside = is_inside(x, vector[0], size.0) && is_inside(y, vector[1], size.1);
                let mut moved = 0;
                match is_key {
                    true => {}
                    false if is_inside && random.one_in(2) => {
                        moved = if random.one_in(2) {
                            63
                        } else {
                            random.below(64)
                        };
                        if moved == 63 {
                            bits.flag(true);
                        } else {
                            bits.put(1, 2);
                            bits.put(moved, 6);
                        }
                        vector
                            .iter()
                            .for_each(|&value| write_number(&mut bits, value));
                    }
                    false => bits.put(0, 2),
                }
                for index in 0..6 {
                    if moved >> index & 1 > 0 {
                        write_number(&mut bits, random.signed(16));
                        continue;
                    }
                    bits.put(random.below(256), 8);
                    let block = random_block(random, 255);
                    write_coefficients(random, &mut bits, &block, |bits, zeros, value| {
                        bits.put(value as u32 & 0x3ff, 10);
                        bits.put(zeros, 6);
                    });
                }
            }
        }
        data.extend(swapped(bits, 2));
        chunk(name, &data)
    });
}

#[test]
fn flat_blocks_stay_flat() {
    for value in [0, 16, 100, 255] {
        let mut block: Block = [0; 64];
        block[usize::from(ZIGZAG[0])] = 16 * value;
        assert_eq!(super::transform(&block), [value as u8; 64]);
    }
}
