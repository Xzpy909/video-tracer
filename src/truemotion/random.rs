//! Writes videos in the three formats with random contents.

use std::fs;

use super::tables::PAIRS;
use crate::Codec;
use crate::old::{SmallBits, bytes, unpack};
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Writes a header in which each byte is changed by the one after it.
fn write_header(random: &mut Random, header: &[u8]) -> Vec<u8> {
    let size = header.len() as u8 + 2;
    let mut packet = vec![size.rotate_right(3)];
    let mut last = random.below(256) as u8;
    let mut scrambled = vec![last];
    for byte in header.iter().rev() {
        last ^= byte;
        scrambled.push(last);
    }
    scrambled.reverse();
    packet.extend(scrambled);
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_truemotion_1_matches_ffmpeg() {
    for_each_seed("truemotion1.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let has_24_bits = random.one_in(2);
        let scale = if has_24_bits { 2 } else { 1 };
        let width = 4 * (4 + random.below(30)) as usize;
        let height = 4 * (4 + random.below(30)) as usize;
        // FFmpeg keeps the old tables if only this changes.
        let parity = if has_24_bits { 0 } else { random.below(2) };
        let header_kind = if random.one_in(4) {
            0
        } else {
            2 + random.below(2)
        };
        let header_kind = match width * scale < 213 && height >= 176 {
            true => 2,
            false => header_kind,
        };
        let packets: Vec<_> = (0..1 + random.below(5))
            .map(|number| {
                let is_key = number == 0 || header_kind < 2 || random.one_in(4);
                let compression = match (has_24_bits, parity) {
                    (true, _) => 10 + 2 * random.below(4),
                    (_, 1) => 1 + 2 * random.below(4),
                    _ => 2 + 2 * random.below(4),
                };
                let pairs = 1 + random.below(3);
                let mut header = vec![compression as u8, random.below(4) as u8, pairs as u8];
                header.extend((height as u16).to_le_bytes());
                header.extend(((scale * width) as u16).to_le_bytes());
                header.extend(bytes(random, 2));
                header.extend([2, header_kind as u8, if is_key { 16 } else { 8 }, 0]);
                let mut packet = write_header(random, &header);
                let units = width * scale / 2;
                if !is_key {
                    let rarity = [1, 2, 10][random.below(3) as usize];
                    for _ in 0..(units / 2).div_ceil(8) * (height / 4) {
                        let bits = (0..8).map(|bit| u8::from(random.one_in(rarity)) << bit);
                        packet.push(bits.sum());
                    }
                }
                // Each unit has up to two steps, and each step takes up to three bytes.
                let most = 6 * units * height + 10;
                let has_large = random.one_in(2);
                while packet.len() < most {
                    packet.push(random.below(256) as u8);
                    if !has_large && packet.ends_with(&[0]) {
                        packet.pop();
                    }
                }
                packet
            })
            .collect();
        let file = avi(*b"DUCK", (width, height), &[], &packets);
        fs::write(path, &file).unwrap();
        let kind = if has_24_bits { "bgr0" } else { "rgb555" };
        let expected = unpack(&ffmpeg(path, &[]), width * height, kind);
        (decode_avi(Codec::TrueMotion1, &file), expected)
    });
}

/// Every table has pairs that the format can use.
#[test]
fn pairs_are_small() {
    for pair in PAIRS.as_flattened().as_flattened() {
        assert!(*pair == 0xff || pair & 0x88 == 0);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_truemotion_2_real_time_matches_ffmpeg() {
    for_each_seed("truemotion2rt.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = [(); 2].map(|_| 4 * (1 + random.below(40)) as usize);
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let bits = 2 + random.below(3);
                let is_half = random.one_in(2);
                let mut header = vec![random.below(256) as u8, bits as u8];
                header.extend([0, is_half.into(), 0]);
                header.extend((size[1] as u16).to_le_bytes());
                header.extend((size[0] as u16).to_le_bytes());
                let mut packet = write_header(random, &header);
                packet.extend(bytes(random, 4));
                let rarity = 1 + random.below(20);
                let mut data = SmallBits::default();
                for _ in 0..size[0] * size[1] * 9 / 8 {
                    // Both signs are next to each other.
                    let value = match random.one_in(rarity) {
                        true => random.below(1 << bits),
                        false => random.below(2),
                    };
                    data.put(value, bits);
                }
                packet.extend(data.bytes);
                packet
            })
            .collect();
        let file = avi(*b"TR20", (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        (
            decode_avi(Codec::TrueMotion2RealTime, &file),
            ffmpeg(path, &[]),
        )
    });
}

/// Codes for the numbers below `count`. They are in the order of a tree.
fn random_codes(random: &mut Random, count: usize) -> Vec<(u32, u8, u16)> {
    let mut codes = vec![(0, 0, 0)];
    while codes.len() < count {
        let place = random.below(codes.len() as u32) as usize;
        let (code, length, _) = codes[place];
        if length < 25 {
            codes[place] = (code << 1, length + 1, 0);
            codes.insert(place + 1, (code << 1 | 1, length + 1, 0));
        }
    }
    let mut values: Vec<u16> = (0..count as u16).collect();
    for code in &mut codes {
        code.2 = values.swap_remove(random.below(values.len() as u32) as usize);
    }
    codes
}

/// Goes to the next number of 32 bits.
fn align(bits: &mut BitWriter) {
    while !bits.len().is_multiple_of(32) {
        bits.flag(false);
    }
}

/// Writes numbers, which are places in a new table if there is one.
fn write_stream(random: &mut Random, values: &[u16], steps: Option<&[i32]>) -> Vec<u8> {
    let most = values.iter().max().map_or(1, |&most| most + 1);
    let mut codes = random_codes(random, most.into());
    let size = 1 + random.below(8).max(most.ilog2());
    let mut bits = BitWriter::default();
    bits.put((values.len() as u32) << 1 | u32::from(steps.is_some()), 32);
    if let Some(steps) = steps {
        if random.one_in(4) {
            bits.put(0x8000_0000, 32);
        }
        bits.put(1, 32);
        bits.put(steps.len() as u32, 9);
        bits.put(12, 5);
        for &step in steps {
            bits.put(step as u32 & 0xfff, 12);
        }
        align(&mut bits);
    }
    match random.one_in(4) {
        true => [0x8000_0000, 1, 2].map(|size| bits.put(size, 32)).len(),
        false => [1, 2].map(|size| bits.put(size, 32)).len(),
    };
    let longest = codes.iter().map(|code| code.1).max().unwrap();
    bits.put(size, 5);
    bits.put(longest.into(), 5);
    bits.put(0, 5);
    bits.put(2 * codes.len() as u32 - 1, 17);
    for (index, &(code, length, value)) in codes.iter().enumerate() {
        // A 1 for each way that opens here.
        let known = if index == 0 {
            0
        } else {
            length as u32 - code.trailing_zeros().min(length.into())
        };
        for _ in known..length.into() {
            bits.flag(true);
        }
        bits.flag(false);
        bits.put(value.into(), size);
    }
    align(&mut bits);
    if codes.len() == 1 {
        codes[0].1 = 1;
    }
    let is_plain = codes.len() == 1 && random.one_in(2);
    bits.put(if is_plain { 0 } else { 1 }, 32);
    if !is_plain {
        values.iter().for_each(|&value| bits.code(&codes, value));
    }
    align(&mut bits);
    bits.put(0, 32);
    let size = bits.bytes.len() as u32 / 4;
    [&size.to_be_bytes()[..], &bits.bytes].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_truemotion_2_matches_ffmpeg() {
    for_each_seed("truemotion2.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let across = 1 + random.below(20) as usize;
        let down = 1 + random.below(20) as usize;
        let count = 1 + random.below(5);
        let packets: Vec<_> = (0..count)
            .map(|number| {
                let mut counts = [0; 7];
                let mut vectors = Vec::new();
                let mut kinds = Vec::new();
                let rarity = 1 + random.below(10);
                let mut kind = 0;
                for block in 0..across * down {
                    if block == 0 || random.one_in(rarity) {
                        kind = random.below(if number == 0 { 4 } else { 7 }) as u16;
                    }
                    kinds.push(kind);
                    match kind {
                        0 => (counts[0], counts[2]) = (counts[0] + 8, counts[2] + 16),
                        1 => (counts[1], counts[2]) = (counts[1] + 2, counts[2] + 16),
                        2 => (counts[1], counts[3]) = (counts[1] + 2, counts[3] + 4),
                        4 => counts[4] += 24,
                        6 => {
                            for (place, count) in [(block % across, across), (block / across, down)]
                            {
                                // The table has the numbers from -32 to 31.
                                let least = -(4 * place as i32).min(32);
                                let most = (4 * (count - 1 - place) as i32).min(31);
                                let part = least + random.below((most - least + 1) as u32) as i32;
                                vectors.push((part + 32) as u16);
                            }
                        }
                        _ => {}
                    }
                }
                let mut packet = vec![0, 0, 1, 1];
                packet.extend(bytes(random, 36));
                for (index, &count) in counts.iter().enumerate() {
                    let largest = [3, 20, 200][random.below(3) as usize];
                    let most = 1 + random.below(64);
                    let steps: Vec<i32> = (0..64)
                        .map(|step| match index {
                            5 => step - 32,
                            _ => random.signed(largest),
                        })
                        .collect();
                    packet.extend(match index {
                        5 => write_stream(random, &vectors, Some(&steps)),
                        6 => write_stream(random, &kinds, None),
                        _ => {
                            let values: Vec<_> =
                                (0..count).map(|_| random.below(most) as u16).collect();
                            let steps = &steps[..most as usize];
                            write_stream(random, &values, Some(steps))
                        }
                    });
                }
                packet
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|word| word.reverse());
                packet[..4].copy_from_slice(&[0, 0, 1, 1]);
                packet
            })
            .collect();
        let size = (4 * across, 4 * down);
        let file = avi(*b"TM20", size, &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, "bgr24");
        (decode_avi(Codec::TrueMotion2, &file), expected)
    });
}
