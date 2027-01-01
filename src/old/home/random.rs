//! Writes videos in the formats of this folder with random contents.

use std::fs;

use crate::Codec;
use crate::old::bytes;
use crate::old::titles::random::{any_size, below, packets};
use crate::old::unpack;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// A video for both decoders.
pub(super) struct Video {
    pub size: (usize, usize),
    /// What FFmpeg gives out.
    pub pixels: &'static str,
    pub config: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
    /// The file for FFmpeg, if it is not the same.
    pub file: Option<Vec<u8>>,
}

pub(super) fn compare(codec: Codec, name: &str, write: fn(&mut Random) -> Video) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let video = write(&mut Random::new(seed));
        let ours = avi_with_depth(*b"HOME", 24, video.size, &video.config, &video.packets);
        fs::write(path, video.file.as_ref().unwrap_or(&ours)).unwrap();
        let options = ["-r", "15", "-c:v", name];
        let options = match video.file {
            None => &options[..],
            Some(_) => &options[2..],
        };
        let expected = ffmpeg(path, options);
        fs::write(path, &ours).unwrap();
        let expected = unpack(&expected, video.size.0 * video.size.1, video.pixels);
        (decode_avi(codec, &ours), expected)
    });
}

fn video(size: (usize, usize), pixels: &'static str, packets: Vec<Vec<u8>>) -> Video {
    Video {
        size,
        pixels,
        config: Vec::new(),
        packets,
        file: None,
    }
}

fn word(number: usize) -> [u8; 2] {
    (number as u16).to_be_bytes()
}

fn long(number: usize) -> [u8; 4] {
    (number as u32).to_be_bytes()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cdxl_matches_ffmpeg() {
    compare(Codec::CommodoreCdxl, "cdxl", |random| {
        let size = any_size(random, 1, 90);
        let kind = random.below(5);
        let pixels = ["bgr24", "rgb24", "pal8", "pal8", "pal8"][kind as usize];
        let packets = packets(random, |random, _| {
            let has_small_colors = kind == 0 || random.one_in(2);
            let (planes, colors) = match kind {
                0 => [(6, 16), (8, 64)][random.below(2) as usize],
                1 => (24, 0),
                _ => (1 + random.below(8) as usize, 1 + random.below(256) as usize),
            };
            let order = match kind {
                1 => 0x20,
                _ => 0x80 * random.below(2) as u8,
            };
            let palette_size = colors * if has_small_colors { 2 } else { 3 };
            let row = match kind {
                1 => 3 * size.0,
                _ => size.0.div_ceil(16) * 2 * planes,
            };
            [
                vec![has_small_colors.into(), order | u8::from(kind == 0)],
                bytes(random, 12),
                [word(size.0), word(size.1), word(planes), word(palette_size)].concat(),
                bytes(random, 10),
                bytes(random, palette_size),
                bytes(random, row * size.1),
            ]
            .concat()
        });
        video(size, pixels, packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tmv_matches_ffmpeg() {
    compare(Codec::Tmv, "tmv", |random| {
        let size = any_size(random, 8, 200);
        let packets = packets(random, |random, _| bytes(random, size.0 * size.1 / 32));
        video(size, "pal8", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cdgraphics_matches_ffmpeg() {
    compare(Codec::CdGraphics, "cdgraphics", |random| {
        let (mut right, mut down) = (0, 0);
        let packets = (0..1 + random.below(40)).map(|_| {
            let mut packet = bytes(random, 24);
            let any = random.below(4) as u8 * 64;
            packet[0] = any | 9;
            let kind = match random.below(16) {
                0 => 1,
                1 => 2,
                2..6 => 6,
                6..10 => 38,
                10 => 20,
                11 => 24,
                12 => 30,
                13 => 31,
                14 => 28,
                _ => {
                    packet[0] = any | 8;
                    6
                }
            };
            packet[1] = any | kind;
            match kind {
                // Only the first of a few has to be used.
                1 | 2 if !random.one_in(3) => packet[5] &= 0xf0,
                6 | 38 => {
                    packet[6] = packet[6] & 0xc0 | random.below(17) as u8;
                    packet[7] = packet[7] & 0xc0 | random.below(49) as u8;
                }
                20 | 24 => {
                    let commands = [random.below(3) as u8, random.below(3) as u8];
                    let mut new = (random.below(8), random.below(16));
                    // FFmpeg does not roll the corners right if there are both directions.
                    if kind == 24 && random.one_in(2) {
                        new.0 = right;
                        packet[5] = 0;
                        packet[6] = commands[1] << 4;
                    } else if kind == 24 {
                        new.1 = down;
                        packet[5] = commands[0] << 4;
                        packet[6] = 0;
                    } else {
                        packet[5] = commands[0] << 4;
                        packet[6] = commands[1] << 4;
                    }
                    let most = (new.0.min(5), new.1.min(11));
                    let is_same = |command: u8, size, old: u32, new: u32| {
                        let step = [0, size, -size][usize::from(command >> 4)];
                        new as i32 - old as i32 + step == 0
                    };
                    // And it shows an unused picture if nothing moves.
                    if is_same(packet[5], 6, right, most.0) && is_same(packet[6], -12, down, most.1)
                    {
                        packet[1] = any;
                    } else {
                        (right, down) = most;
                        packet[5] |= any | new.0 as u8;
                        packet[6] |= any | new.1 as u8;
                    }
                }
                _ => {}
            }
            packet
        });
        video((300, 216), "pal8", packets.collect())
    });
}

/// A sprite: where each row starts, and runs or single pixels.
fn sprite(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..height {
        let mut row = Vec::new();
        let mut left = width;
        while left > 0 {
            let count = 1 + below(random, left.min(128));
            let is_run = random.one_in(2);
            row.push((count - 1) as u8 | u8::from(is_run) << 7);
            row.extend(match is_run {
                true => vec![(random.below(256) * random.below(2)) as u8],
                false => bytes(random, count),
            });
            left -= count;
        }
        data.extend(word(row.len()));
        data.extend(row);
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cdtoons_matches_ffmpeg() {
    compare(Codec::CdToons, "cdtoons", |random| {
        let size = any_size(random, 1, 90);
        let any_place = |random: &mut Random| {
            [size.1, size.0].map(|side| word(random.below(2 * side as u32) as usize + 65536 - side))
        };
        // The numbers of sprites and palettes, and when they end.
        let mut known: Vec<(usize, usize, bool)> = Vec::new();
        let packets = packets(random, |random, number| {
            let (mut new, mut drawn) = (Vec::new(), Vec::new());
            let count = random.below(4) as usize;
            for _ in 0..count {
                let id = loop {
                    let id = 1 + random.below(1199) as usize;
                    if known.iter().all(|sprite| sprite.0 != id) {
                        break id;
                    }
                };
                let end = number + 1 + random.below(4) as usize;
                let is_palette = random.one_in(3);
                let data = match is_palette {
                    true => bytes(random, 1536),
                    false => {
                        let (width, height) = any_size(random, 1, 60);
                        let head = [word(height), word(width)].concat();
                        [head, bytes(random, 10), sprite(random, (width, height))].concat()
                    }
                };
                new.extend([word(id), [0; 2]].concat());
                new.extend(long(data.len() + 14));
                new.extend([word(number), word(end), [0; 2]].concat());
                new.extend(data);
                known.push((id, end, is_palette));
            }
            while random.one_in(3) {
                let data = bytes(random, 9);
                new.extend([&b"Othr"[..], &long(8 + data.len()), &data].concat());
            }
            if number > 0 && random.one_in(3) {
                new.extend([&b"Diff"[..], &[0; 4]].concat());
                let count = random.below(4) as usize;
                new.extend(word(count));
                new.extend([0; 8]);
                for _ in 0..count {
                    let (width, height) = any_size(random, 1, 60);
                    let data = sprite(random, (width, height));
                    new.extend(any_place(random).concat());
                    new.extend([0; 4]);
                    new.extend(long(data.len() + 8));
                    new.extend([word(width), word(height), [0; 2], [0; 2]].concat());
                    new.extend(data);
                }
            }
            let mut drawn_count = 0;
            if number == 0 || random.one_in(2) {
                drawn.extend([0; 10]);
                drawn_count += 1;
            }
            for _ in 0..random.below(5) {
                let sprites: Vec<_> = known.iter().filter(|sprite| !sprite.2).collect();
                if !sprites.is_empty() {
                    drawn.extend(word(sprites[random.below(sprites.len() as u32) as usize].0));
                    drawn.extend(any_place(random).concat());
                    drawn.extend([word(0), word(random.below(3) as usize)].concat());
                    drawn_count += 1;
                }
            }
            let palettes: Vec<_> = known.iter().filter(|sprite| sprite.2).collect();
            let palette = match palettes.len() {
                0 => 0,
                count => palettes[random.below(count as u32) as usize].0,
            };
            known.retain(|sprite| sprite.1 > number);
            [
                [[0, 9], word(number), [0; 2]].concat(),
                vec![0, random.below(256) as u8],
                vec![0; 20],
                [word(count), word(44 + drawn.len()), [0; 2]].concat(),
                vec![drawn_count, 0],
                word(palette).to_vec(),
                vec![random.one_in(5).into(), 0, 0, 0, 0, 0],
                drawn,
                new,
            ]
            .concat()
        });
        video(size, "pal8", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_kgv1_matches_ffmpeg() {
    compare(Codec::KegaGameVideo, "kgv1", |random| {
        let size = any_size(random, 8, 96);
        let all = size.0 * size.1;
        let packets = packets(random, |random, _| {
            let mut packet = vec![(size.0 / 8 - 1) as u8, (size.1 / 8 - 1) as u8];
            let mut places = [None; 8];
            let mut at = 0;
            while at < all {
                let left = all - at;
                match random.below(4) {
                    0 if left >= 3 => {
                        let count = 3 + below(random, (left - 2).min(1024));
                        let number = random.below(8) as usize;
                        let (distance, is_new) = match places[number] {
                            Some(distance) => (distance, false),
                            None => (random.below(1 << 24) as usize, true),
                        };
                        let start = (at + distance) % all;
                        if start + count > all {
                            continue;
                        }
                        let code = 0xe000 | number << 10 | (count - 3);
                        packet.extend((code as u16).to_le_bytes());
                        if is_new {
                            places[number] = Some(distance);
                            packet.extend(&(distance as u32).to_le_bytes()[..3]);
                        }
                        at += count;
                    }
                    1 if left >= 4 && at > 0 => {
                        let distance = below(random, at.min(8192));
                        let kind = random.below(3) as usize;
                        let count = match kind {
                            2 => 4 + below(random, (left - 3).min(256)),
                            _ => 2 + kind,
                        };
                        packet.extend(((0x8000 | kind << 13 | distance) as u16).to_le_bytes());
                        if kind == 2 {
                            packet.push((count - 4) as u8);
                        }
                        at += count;
                    }
                    _ => {
                        packet.extend((random.below(0x8000) as u16).to_le_bytes());
                        at += 1;
                    }
                }
            }
            // FFmpeg wants as many bytes as there would be for copies.
            packet.extend([0; 32]);
            packet
        });
        video(size, "rgb555", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_sgirle_matches_ffmpeg() {
    compare(Codec::SgiRle, "sgirle", |random| {
        let size = any_size(random, 1, 90);
        let packets = packets(random, |random, _| {
            let mut left = size.0 * size.1;
            let mut packet = Vec::new();
            while left > 0 {
                let is_run = random.one_in(2);
                let count = 1 + below(random, if is_run { 191 } else { left.min(63) });
                if is_run {
                    packet.extend([count as u8, random.below(256) as u8]);
                } else {
                    packet.push(0xc0 + count as u8);
                    packet.extend(bytes(random, count));
                }
                left -= count.min(left);
            }
            // FFmpeg takes very small packets for damaged ones.
            packet.extend(vec![0; size.0 * size.1 / 96 + 1]);
            packet
        });
        video(size, "bgr8", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mvc1_matches_ffmpeg() {
    compare(Codec::SgiMvc1, "mvc1", |random| {
        let size = any_size(random, 4, 90);
        let packets = packets(random, |random, _| {
            let mut packet = Vec::new();
            for _ in 0..size.0 * size.1 / 16 {
                packet.extend(bytes(random, 2));
                let mut colors = bytes(random, 16);
                if random.one_in(2) {
                    colors[0] &= 0x7f;
                    colors.truncate(4);
                } else {
                    colors[0] |= 0x80;
                }
                packet.extend(colors);
            }
            packet
        });
        video(size, "rgb555", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mvc2_matches_ffmpeg() {
    compare(Codec::SgiMvc2, "mvc2", |random| {
        let size = any_size(random, 4, 90);
        let packets = packets(random, |random, _| {
            let mut packet = [word(size.0), word(size.1)].concat();
            let count = 128 + random.below(128) as usize;
            packet.extend([0, count as u8]);
            packet.extend(bytes(random, 3 * count));
            for _ in 0..size.0 * size.1 / 16 {
                let first = random.below(256) as u8;
                packet.push(first);
                match first >> 6 {
                    3 => {}
                    2 => packet.extend(bytes(random, 2)),
                    _ => match random.below(3) {
                        0 => packet.push(first | 0x80),
                        1 => {
                            let second = random.below(128) as u8;
                            packet.push(second | 0x80);
                            if second != first {
                                packet.extend(bytes(random, 2));
                            }
                        }
                        _ => {
                            packet.push(random.below(128) as u8);
                            packet.extend(bytes(random, 8));
                        }
                    },
                }
            }
            packet
        });
        Video {
            config: match random.one_in(2) {
                true => b"BottomUp\0".to_vec(),
                false => Vec::new(),
            },
            ..video(size, "bgr0", packets)
        }
    });
}
