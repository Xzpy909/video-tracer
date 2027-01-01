//! Writes videos in the formats of a few games with random contents. Here are those with runs and
//! copies.

use std::fs;

use crate::Codec;
use crate::old::{bytes, unpack, zlib};
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// A video for both decoders.
pub(super) struct Video {
    pub size: (usize, usize),
    pub bits: usize,
    pub config: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
    /// What FFmpeg gets, if it is something else.
    pub other: Option<(Vec<u8>, Vec<Vec<u8>>)>,
}

impl Video {
    pub fn new(size: (usize, usize), packets: Vec<Vec<u8>>) -> Video {
        Video {
            size,
            // With 8 bits, FFmpeg would look for a palette in the header of the file.
            bits: 24,
            config: Vec::new(),
            packets,
            other: None,
        }
    }
}

pub(super) fn compare(codec: Codec, name: &str, write: fn(&mut Random) -> Video) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let video = write(&mut Random::new(seed));
        let file = |bits, config: &[u8], packets: &[Vec<u8>]| {
            avi_with_depth(*b"GAME", bits, video.size, config, packets)
        };
        let ours = file(video.bits, &video.config, &video.packets);
        match &video.other {
            Some((config, packets)) => fs::write(path, file(8, config, packets)),
            None => fs::write(path, &ours),
        }
        .unwrap();
        let expected = ffmpeg(path, &["-r", "15", "-c:v", name]);
        fs::write(path, &ours).unwrap();
        let has_palette = codec != Codec::ArgonautVideo || video.bits == 8;
        let kind = if has_palette { "pal8" } else { "bgr0" };
        let expected = unpack(&expected, video.size.0 * video.size.1, kind);
        // All others always have a palette, and the number of bits is for FFmpeg.
        (decode_avi(codec, &ours), expected)
    });
}

/// Sides up to `most` that are a multiple of `multiple`.
pub(in crate::old) fn any_size(
    random: &mut Random,
    multiple: usize,
    most: usize,
) -> (usize, usize) {
    let mut side = || multiple * (1 + random.below((most / multiple) as u32) as usize);
    (side(), side())
}

pub(in crate::old) fn packets(
    random: &mut Random,
    mut write: impl FnMut(&mut Random, usize) -> Vec<u8>,
) -> Vec<Vec<u8>> {
    let count = 1 + random.below(5) as usize;
    (0..count).map(|number| write(random, number)).collect()
}

/// A number below `end`, mostly a small one.
pub(in crate::old) fn below(random: &mut Random, end: usize) -> usize {
    let end = if random.one_in(3) { end } else { end.min(12) };
    random.below(end as u32) as usize
}

pub(super) fn word(number: usize) -> [u8; 2] {
    (number as u16).to_le_bytes()
}

/// Colors with 6 bits each.
pub(super) fn colors(random: &mut Random, count: usize) -> Vec<u8> {
    (0..3 * count).map(|_| random.below(64) as u8).collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mmvideo_matches_ffmpeg() {
    compare(Codec::AlgMm, "mmvideo", |random| {
        let size = any_size(random, 2, 80);
        let (width, height) = size;
        let mut list = vec![{
            let count = random.below(257) as usize;
            let first = random.below(256) as usize;
            let head = [[0x31, 0], [0; 2], [0; 2], word(first), word(count)].concat();
            [head, colors(random, count)].concat()
        }];
        list.extend(packets(random, |random, number| {
            let kind =
                [2, 8, 12, 14, 5, 13, 15][random.below(if number == 0 { 4 } else { 7 }) as usize];
            let mut packet = vec![kind, 0, 0, 0, 0, 0];
            let wide = 1 + usize::from(kind >= 12);
            let high = 1 + usize::from(kind >= 14);
            match kind {
                2 => packet.extend(bytes(random, width * height)),
                8 | 12 | 14 => {
                    for _ in (0..height).step_by(high) {
                        let mut left = width / wide;
                        while left > 0 {
                            if left == 1 || random.one_in(3) {
                                packet.push(0x80 | random.below(128) as u8);
                                left -= 1;
                                continue;
                            }
                            let count = 2 + below(random, (left - 1).min(128));
                            let color = random.below(256) * random.below(4).min(1);
                            packet.extend([count as u8 - 2, color as u8]);
                            left -= count;
                        }
                    }
                }
                _ => {
                    let (mut bits, mut pixels) = (Vec::new(), Vec::new());
                    let mut y = 0;
                    while y < height && !random.one_in(40) {
                        if random.one_in(5) {
                            let skip = random.below(9) as usize;
                            bits.extend([0, skip as u8]);
                            y += skip;
                            continue;
                        }
                        let mut x = random.below(width as u32) as usize;
                        let count = 1 + random.below(10) as u8;
                        bits.extend([count | (x >> 8 << 7) as u8, x as u8]);
                        for _ in 0..count {
                            let map = random.below(256) as u8;
                            bits.push(map);
                            for bit in (0..8).rev() {
                                if x + wide <= width && map >> bit & 1 != 0 {
                                    pixels.push(random.below(256) as u8);
                                }
                                x += wide;
                            }
                        }
                        y += high;
                    }
                    packet.extend(word(bits.len()));
                    packet.extend([bits, pixels].concat());
                }
            }
            packet
        }));
        Video::new(size, list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_bethsoftvid_matches_ffmpeg() {
    compare(Codec::BethesdaVid, "bethsoftvid", |random| {
        let size = any_size(random, 1, 90);
        let mut list = Vec::new();
        for number in 0..1 + random.below(5) {
            if number == 0 || random.one_in(3) {
                list.push([vec![2], colors(random, 256)].concat());
            }
            let kind = if number == 0 {
                3
            } else {
                [1, 3, 4][random.below(3) as usize]
            };
            let mut left = size.0 * size.1;
            let mut packet = vec![kind];
            if kind == 4 {
                let first = random.below(size.1 as u32) as usize;
                packet.extend(word(first));
                left -= first * size.0;
            }
            while left > 0 {
                if random.one_in(100) {
                    packet.push(0);
                    break;
                }
                let count = 1 + below(random, left.min(127));
                let is_run = random.one_in(2);
                packet.push(count as u8 | u8::from(is_run) << 7);
                let pixels = match (is_run, kind) {
                    (false, _) => count,
                    (_, 3) => 1,
                    _ => 0,
                };
                packet.extend(bytes(random, pixels));
                left -= count;
            }
            list.push(packet);
        }
        Video::new(size, list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_bfi_matches_ffmpeg() {
    compare(Codec::Bfi, "bfi", |random| {
        let size = any_size(random, 1, 90);
        let list = packets(random, |random, _| {
            let all = size.0 * size.1;
            let mut at = 0;
            let mut packet = bytes(random, 4);
            while at < all {
                if random.one_in(100) {
                    packet.extend([0x80, 0, 0]);
                    break;
                }
                let kind = random.below(4) as usize;
                let unit = [1, 4, 1, 2][kind];
                let most = (all - at) / unit;
                if most == 0 {
                    continue;
                }
                let count = 1 + below(random, most.min([2000, 255][kind % 2]));
                let is_long = count > 63 || random.one_in(5);
                packet.push((kind << 6 | if is_long { 0 } else { count }) as u8);
                if is_long {
                    packet.extend(&word(count)[..1 + usize::from(kind != 1)]);
                }
                match kind {
                    0 => packet.extend(bytes(random, count)),
                    1 => {
                        let distance =
                            below(random, (at + 1).min(if is_long { 65536 } else { 256 }));
                        packet.extend(&word(distance)[..1 + usize::from(is_long)]);
                    }
                    2 => {}
                    _ => packet.extend(bytes(random, 2)),
                }
                at += unit * count;
            }
            // FFmpeg wants a byte more.
            packet.push(0);
            packet
        });
        let count = random.below(257) as usize;
        Video {
            config: colors(random, count),
            ..Video::new(size, list)
        }
    });
}

/// Runs for a picture, or for the first part of it.
fn signed_runs(random: &mut Random, size: usize) -> Vec<u8> {
    let mut left = size;
    let mut data = Vec::new();
    while left > 0 && (left > size / 2 || !random.one_in(30)) {
        let count = 1 + below(random, left.min(128));
        match random.one_in(2) {
            true => data.extend([(count + 127) as u8, random.below(256) as u8]),
            false => {
                data.push(count as u8 - 1);
                data.extend(bytes(random, count));
            }
        }
        left -= count;
    }
    data
}

/// Packs bytes with a table for 15 of them.
fn pack_codes(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = match data.is_empty() {
        true => bytes(random, 15),
        false => (0..15)
            .map(|_| data[random.below(data.len() as u32) as usize])
            .collect(),
    };
    let mut halves = Vec::new();
    for &byte in data {
        match packed.iter().position(|&other| other == byte) {
            Some(code) => halves.push(code as u8),
            None => halves.extend([15, byte >> 4, byte & 15]),
        }
    }
    if halves.len() % 2 == 1 {
        halves.push(0);
    }
    let pairs = halves.as_chunks::<2>().0;
    packed.extend(pairs.iter().map(|[high, low]| high << 4 | low));
    packed
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dsicinvideo_matches_ffmpeg() {
    compare(Codec::DelphineCin, "dsicinvideo", |random| {
        let size = any_size(random, 8, 88);
        let all = size.0 * size.1;
        let list = packets(random, |random, _| {
            let count = random.below(257) as usize;
            let has_numbers = random.one_in(2);
            let mut packet = vec![has_numbers.into()];
            packet.extend(word(count));
            let kind = [0, 9, 34, 35, 36, 37, 38, 39][random.below(8) as usize];
            packet.push(kind);
            packet.extend(bytes(random, count * (3 + usize::from(has_numbers))));
            let data = match kind {
                0 => Vec::new(),
                9 | 34 => signed_runs(random, all),
                35 | 36 => {
                    let mut data = signed_runs(random, all);
                    if data.len() > all {
                        // There is no room for more.
                        let runs = all.div_ceil(128);
                        data = [0xff, 9].repeat(if 2 * runs > all { 0 } else { runs });
                    }
                    pack_codes(random, &data)
                }
                37 => {
                    let data = bytes(random, all);
                    pack_codes(random, &data)
                }
                _ => {
                    let mut data: Vec<u8> = Vec::new();
                    let mut at = 0;
                    while at < all && (at < all / 2 || !random.one_in(30)) {
                        let place = data.len();
                        data.push(0);
                        for bit in 0..8 {
                            if at == 0 || random.one_in(2) {
                                data[place] |= 1 << bit;
                                data.push(random.below(256) as u8);
                                at += 1;
                            } else {
                                let count = random.below(16) as usize;
                                let distance = below(random, at.min(4096));
                                data.extend(word(distance << 4 | count));
                                at = all.min(at + count + 2);
                            }
                            if at == all {
                                break;
                            }
                        }
                    }
                    data
                }
            };
            packet.extend(data);
            packet
        });
        Video::new(size, list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_rl2_matches_ffmpeg() {
    compare(Codec::Rl2, "rl2", |random| {
        let all = 320 * 200;
        let runs = |random: &mut Random, size: usize, can_end: bool| {
            let mut left = size;
            let mut data = Vec::new();
            while left > 0 {
                if can_end && random.one_in(200) {
                    data.extend([0x80, 0]);
                    break;
                }
                let color = (random.below(3).min(1) * random.below(128)) as u8;
                if random.one_in(3) {
                    data.push(color);
                    left -= 1;
                    continue;
                }
                let count = 1 + random.below(left.min(255) as u32) as usize;
                data.extend([0x80 | color, count as u8]);
                left -= count;
            }
            data
        };
        let has_back = random.one_in(2);
        // Without a picture behind, FFmpeg shows old data where there are no runs.
        let first = if has_back {
            random.below(all) as usize
        } else {
            0
        };
        let mut config = [&word(first)[..], &[0; 4]].concat();
        config.extend(bytes(random, 768));
        if has_back {
            config.extend(runs(random, all as usize, true));
        }
        let list = packets(random, |random, _| {
            runs(random, all as usize - first, has_back)
        });
        Video {
            config,
            ..Video::new((320, 200), list)
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_simbiosis_imx_matches_ffmpeg() {
    compare(Codec::SimbiosisImx, "simbiosis_imx", |random| {
        let mut kept = 0;
        let pictures = packets(random, |random, _| {
            let mut left: usize = 320 * 160;
            let mut data = Vec::new();
            while left > 0 && (data.is_empty() || !random.one_in(1000)) {
                let count = random.below(64) as usize;
                let size = match random.below(5) {
                    0 => {
                        data.push(count as u8);
                        count
                    }
                    1 if count > 0 => {
                        data.push(0x40 | count as u8);
                        data.extend(bytes(random, count));
                        kept += count;
                        count
                    }
                    1 | 2 => {
                        let count = random.below(256);
                        data.push(0x40);
                        data.extend(word(below(random, (kept + 9).min(0x8000))));
                        data.push(count as u8);
                        // What goes over the end of the old pixels is left out.
                        0
                    }
                    3 => {
                        data.extend([0x80 | count as u8, random.below(256) as u8]);
                        count
                    }
                    _ => {
                        data.extend([0xc0 | (count as u8 & 15), random.below(256) as u8]);
                        (count & 15) << 6
                    }
                };
                left = left.saturating_sub(size);
            }
            data
        });
        let dark = colors(random, 256);
        let chunk = |kind: u32, data: &[u8]| {
            [
                &(data.len() as u32).to_le_bytes(),
                &kind.to_le_bytes(),
                data,
            ]
            .concat()
        };
        let mut list: Vec<_> = pictures.iter().map(|data| chunk(0xaa97, data)).collect();
        list[0] = [chunk(0xaa98, &dark), list[0].clone()].concat();
        let colors = dark.as_chunks().0.iter();
        let palette = colors.flat_map(|&[red, green, blue]| [blue << 2, green << 2, red << 2, 0]);
        Video {
            other: Some((palette.collect(), pictures)),
            ..Video::new((320, 160), list)
        }
    });
}

/// Writes numbers as halves of bytes, in between whole bytes.
#[derive(Default)]
struct Halves {
    data: Vec<u8>,
    open: Option<usize>,
}

impl Halves {
    fn half(&mut self, half: u32) {
        match self.open.take() {
            Some(place) => self.data[place] |= (half << 4) as u8,
            None => {
                self.open = Some(self.data.len());
                self.data.push(half as u8);
            }
        }
    }

    fn number(&mut self, mut number: u32) {
        while number > 15 {
            self.half(number & 3);
            number >>= 2;
        }
        // The number is at least 4.
        self.half(number);
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_bmv_video_matches_ffmpeg() {
    compare(Codec::Bmv, "bmv_video", |random| {
        let list = packets(random, |random, number| {
            let flags = match number {
                0 => 3 | 8,
                _ => [0, 2, 3, 4][random.below(4) as usize] | random.below(16) << 3 | 4,
            } as u8;
            let mut packet = vec![flags];
            if flags & 0x20 != 0 {
                let count = random.below(4);
                packet.push(count as u8);
                packet.extend(bytes(random, 65 * count as usize));
            }
            if flags & 0x10 != 0 {
                packet.extend(bytes(random, if flags & 0x80 != 0 { 8 } else { 10 }));
            }
            if flags & 8 != 0 {
                packet.extend(bytes(random, 768));
            }
            let mut offset = if flags & 3 == 3 { -640 } else { 0 };
            if flags & 4 != 0 {
                offset = match random.below(4) {
                    0 => 640 * (random.below(9) as isize - 4),
                    1 => -(random.below(640) as isize),
                    2 => random.below(0x8000) as isize,
                    _ => random.below(0x8000) as isize - 0x8000,
                };
                // FFmpeg puts everything one pixel too far to the left if it goes backward.
                if (-639..0).contains(&offset) {
                    offset -= 640;
                }
                packet.extend((offset as i16).to_le_bytes());
            }
            let is_forward = offset >= 0 || offset <= -640;
            let all = 640 * 429;
            let (mut done, mut kind) = (0, 0);
            let mut halves = Halves::default();
            while done < all {
                let mut count = 1 + match random.below(4) {
                    0 => random.below((all - done) as u32) as usize,
                    1 => random.below((all - done).min(2000) as u32) as usize,
                    _ => random.below((all - done).min(20) as u32) as usize,
                };
                let step = random.below(2);
                let next = |step: u32| (kind + step) % 3 + 1;
                let mut chosen = step;
                if next(chosen) == 1 {
                    // What is copied has to be inside of the picture or in the row above it.
                    let start = if is_forward { done } else { all - done - count };
                    let (from, end) = (start as isize + offset, (start + count) as isize + offset);
                    if from < -640 || start as isize + 640 < offset || end > all as isize {
                        chosen = 1 - step;
                    }
                }
                if next(chosen) == 2 {
                    count = count.min(300);
                }
                kind = next(chosen);
                halves.number((count as u32 + 1) << 1 | chosen);
                if kind == 2 {
                    halves.data.extend(bytes(random, count));
                }
                done += count;
            }
            if !is_forward {
                halves.data.reverse();
            }
            packet.extend(halves.data);
            packet
        });
        Video::new((640, 429), list)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dxa_matches_ffmpeg() {
    compare(Codec::Dxa, "dxa", |random| {
        let size = any_size(random, 4, 96);
        let all = size.0 * size.1;
        let list = packets(random, |random, number| {
            let mut packet = Vec::new();
            if number == 0 || random.one_in(4) {
                packet.extend(b"CMAP");
                packet.extend(bytes(random, 768));
            }
            if number > 0 && random.one_in(6) {
                packet.extend(b"NULL");
                return packet;
            }
            let kind = match number {
                0 => 2,
                _ => [2, 3, 5, 12, 13, 13, 13][random.below(7) as usize],
            };
            packet.extend(b"FRAM");
            packet.push(kind);
            packet.extend([0; 4]);
            let data = match kind {
                2 | 3 | 5 => bytes(random, all),
                _ => dxa_blocks(random, size),
            };
            packet.extend(zlib(random, &data));
            packet
        });
        Video::new(size, list)
    });
}

fn dxa_blocks(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let (mut kinds, mut pixels) = (Vec::new(), Vec::new());
    let (mut vectors, mut masks) = (Vec::new(), Vec::new());
    let vector = |random: &mut Random, (x, y): (usize, usize), size: usize| loop {
        let byte = random.below(256) as u8;
        let [right, down] = [byte >> 4, byte & 15].map(|value| match value {
            0..8 => value as isize,
            _ => 8 - value as isize,
        });
        let is_inside = |at: usize, by: isize, most: usize| {
            (0..=(most - size) as isize).contains(&(at as isize + by))
        };
        if is_inside(x, right, width) && is_inside(y, down, height) {
            return byte;
        }
    };
    for y in (0..height).step_by(4) {
        for x in (0..width).step_by(4) {
            let all = [0, 1, 2, 3, 4, 5, 8, 10, 11, 12, 13, 14, 15, 32, 33, 34];
            let kind = all[random.below(16) as usize];
            kinds.push(kind);
            match kind {
                1 | 10..=15 => {
                    let mask = bytes(random, if kind == 1 { 2 } else { 1 });
                    let count: u32 = mask.iter().map(|byte| byte.count_ones()).sum();
                    masks.extend(mask);
                    pixels.extend(bytes(random, count as usize));
                }
                2 => pixels.extend(bytes(random, 1)),
                3 => pixels.extend(bytes(random, 16)),
                4 => vectors.push(vector(random, (x, y), 4)),
                8 => {
                    let mask = random.below(256) as u8;
                    masks.push(mask);
                    for part in 0..4 {
                        match mask >> (6 - 2 * part) & 3 {
                            0 => {}
                            1 => pixels.extend(bytes(random, 1)),
                            2 => {
                                let place = (x + part % 2 * 2, y + part / 2 * 2);
                                vectors.push(vector(random, place, 2));
                            }
                            _ => pixels.extend(bytes(random, 4)),
                        }
                    }
                }
                32 => {
                    masks.extend(bytes(random, 2));
                    pixels.extend(bytes(random, 2));
                }
                33 | 34 => {
                    let colors = u32::from(kind) - 30;
                    let mask = (0..16).fold(0, |mask, _| mask << 2 | random.below(colors));
                    masks.extend(mask.to_be_bytes());
                    pixels.extend(bytes(random, colors as usize));
                }
                _ => {}
            }
        }
    }
    let sizes = [&pixels, &vectors, &masks].map(|part| (part.len() as u32).to_be_bytes());
    [sizes.concat(), kinds, pixels, vectors, masks].concat()
}
