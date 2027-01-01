//! Writes videos in the formats that record games with random contents.

use std::fs;

use super::fraps::make_codes;
use super::random::{SmallBits, bytes, unpack};
use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// A plane of Fraps with codes.
fn write_plane(random: &mut Random, samples: usize) -> Vec<u8> {
    let rarity = 1 + random.below(20);
    let counts: Vec<u8> = (0..256)
        .flat_map(|_| {
            let count = match random.one_in(rarity) {
                true => 1 << random.below(18),
                false => random.below(4),
            };
            count.to_le_bytes()
        })
        .collect();
    let codes = make_codes(counts[..].try_into().unwrap()).unwrap();
    let mut bits = BitWriter::default();
    for _ in 0..samples {
        bits.code(&codes, random.below(256) as u16);
    }
    let mut data = bits.bytes;
    data.resize(data.len().next_multiple_of(4), 0);
    for word in data.as_chunks_mut::<4>().0 {
        word.reverse();
    }
    [counts, data].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_fraps_matches_ffmpeg() {
    for_each_seed("fraps.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let version = random.below(6) as u8;
        let has_palette = version == 1 && random.one_in(2);
        let [width, height] = match version {
            0 => [8, 2],
            2 | 4 => [2, 2],
            _ => [1, 1],
        }
        .map(|unit| (unit * (1 + random.below(100 / unit))) as usize);
        let pixels = width * height;
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| {
                let has_gap = random.one_in(2);
                let mut flags = if has_gap { 0x40 } else { 0 };
                // FFmpeg does not look for this if there is a palette.
                let is_same = number > 0 && !has_palette && random.one_in(4);
                if is_same && version < 2 {
                    flags |= 0x80;
                }
                let mut packet = vec![version, if has_palette { 2 } else { 0 }, 0, flags];
                packet.resize(if has_gap || is_same { 8 } else { 4 }, 0);
                if is_same {
                    return packet;
                }
                if version < 2 {
                    packet.extend(match (version, has_palette) {
                        (0, _) => bytes(random, pixels * 3 / 2),
                        (_, true) => bytes(random, 1024 + pixels),
                        _ => bytes(random, 3 * pixels),
                    });
                    return packet;
                }
                let sizes = match version % 2 {
                    0 => [pixels, pixels / 4, pixels / 4],
                    _ => [pixels; 3],
                };
                let planes = sizes.map(|samples| write_plane(random, samples));
                packet.extend(b"FPSx");
                let mut place = 16;
                for plane in &planes {
                    packet.extend((place as u32).to_le_bytes());
                    place += plane.len();
                }
                packet.extend(planes.concat());
                packet
            })
            .collect();
        let file = avi(*b"FPS1", (width, height), &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &[]);
        if version % 2 == 1 {
            let kind = if has_palette { "pal8" } else { "bgr24" };
            expected = unpack(&expected, pixels, kind);
        }
        (decode_avi(Codec::Fraps, &file), expected)
    });
}

/// Writes rows of blocks of Dxtory with codes.
fn write_part(random: &mut Random, count: usize, block: [usize; 3], sizes: [u32; 3]) -> Vec<u8> {
    let mut bits = SmallBits::default();
    let rarity = 1 + random.below(20);
    for _ in 0..count {
        for (samples, size) in block.into_iter().zip(sizes) {
            for _ in 0..samples {
                if random.one_in(rarity) {
                    bits.put(0, 1);
                    bits.put(random.below(1 << size), size);
                    continue;
                }
                let place = 1 + random.below(size);
                bits.put((1 << place) - 1, place);
                if place < size {
                    bits.put(0, 1);
                }
            }
        }
    }
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dxtory_matches_ffmpeg() {
    for_each_seed("dxtory.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let colors = [1, 2, 3, 4, 0x17, 0x18, 0x19][random.below(7) as usize];
        let is_coded = random.one_in(2);
        let (unit, sizes, plain, kind) = match colors {
            1 => (1, [8; 3], 24, "bgr24"),
            2 => (2, [8; 3], 12, ""),
            3 => (4, [8; 3], 9, ""),
            4 => (1, [8; 3], 24, ""),
            0x17 => (1, [5, 6, 5], 16, "rgb565"),
            _ => (1, [5; 3], 16, "rgb555"),
        };
        let [width, height] =
            [4, unit].map(|least| least * (1 + random.below(90 / least as u32)) as usize);
        let pixels = width * height;
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let upside_down = 0x20 * random.below(2) as u8;
                let flags = 1 | upside_down | if is_coded { 8 } else { 0 };
                let mut packet = vec![colors, 0, 0, flags];
                packet.extend(bytes(random, 12));
                if !is_coded {
                    packet.extend(bytes(random, pixels * plain / 8));
                    return packet;
                }
                let rows = height / unit;
                let count = 1 + random.below(rows.min(8) as u32) as usize;
                let (mut lengths, mut parts) = (Vec::new(), Vec::new());
                for part in 0..count {
                    let rows = (rows + part) / count;
                    let blocks = rows * (width / unit);
                    let data = write_part(random, blocks, [unit * unit, 1, 1], sizes);
                    lengths.extend((data.len() as u32 + 16).to_le_bytes());
                    parts.extend((data.len() as u32).to_le_bytes());
                    parts.extend(bytes(random, 12));
                    parts.extend(data);
                }
                let mut data = (count as u16).to_le_bytes().to_vec();
                data.extend(lengths);
                data.resize(data.len().next_multiple_of(16), 0);
                packet.extend(data);
                packet.extend(parts);
                packet
            })
            .collect();
        let file = avi(*b"xtor", (width, height), &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &[]);
        if !kind.is_empty() {
            let kind = if is_coded && colors > 4 {
                "rgb24"
            } else {
                kind
            };
            expected = unpack(&expected, pixels, kind);
        }
        (decode_avi(Codec::Dxtory, &file), expected)
    });
}
