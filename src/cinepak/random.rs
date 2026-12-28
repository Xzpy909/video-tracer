//! Writes videos with random contents and compares all frames with FFmpeg.

use std::fs;

use crate::Codec;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// Bytes with groups of 32 flags between them.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    /// Where the last group is, and how many of its flags are free.
    group: usize,
    left: usize,
}

impl Writer {
    fn flag(&mut self, value: bool) {
        if self.left == 0 {
            self.group = self.bytes.len();
            self.bytes.extend([0; 4]);
            self.left = 32;
        }
        let place = 32 - self.left;
        self.bytes[self.group + place / 8] |= u8::from(value) << (7 - place % 8);
        self.left -= 1;
    }

    fn random_bytes(&mut self, random: &mut Random, count: usize) {
        let bytes = (0..count).map(|_| random.below(256) as u8);
        self.bytes.extend(bytes);
    }
}

/// Puts the kind and the size in front.
fn chunk(kind: u8, contents: &[u8]) -> Vec<u8> {
    let size = (contents.len() as u32 + 4).to_be_bytes();
    [&[kind], &size[1..], contents].concat()
}

fn write_codebook(random: &mut Random, kind: u8) -> Vec<u8> {
    let mut writer = Writer::default();
    let count = if random.one_in(2) {
        256
    } else {
        random.below(257)
    };
    let rarity = 1 + random.below(4);
    for _ in 0..count {
        if kind & 1 > 0 {
            let is_new = random.one_in(rarity);
            writer.flag(is_new);
            if !is_new {
                continue;
            }
        }
        writer.random_bytes(random, if kind & 4 > 0 { 4 } else { 6 });
    }
    chunk(kind, &writer.bytes)
}

fn write_blocks(random: &mut Random, kind: u8, count: usize) -> Vec<u8> {
    let mut writer = Writer::default();
    for _ in 0..count {
        if kind & 1 > 0 {
            let is_new = random.one_in(2);
            writer.flag(is_new);
            if !is_new {
                continue;
            }
        }
        let is_small = kind & 2 == 0 && random.one_in(2);
        if kind & 2 == 0 {
            writer.flag(is_small);
        }
        writer.random_bytes(random, if is_small { 4 } else { 1 });
    }
    // There can be more, which means nothing.
    let more = random.below(2) * random.below(9);
    writer.random_bytes(random, more as usize);
    chunk(kind, &writer.bytes)
}

fn write_picture(random: &mut Random, size: [u32; 2], is_key: bool, gap: &[u8]) -> Vec<u8> {
    let [width, height] = size.map(|size| size.div_ceil(4));
    let mut strips = Vec::new();
    let mut count = 0u16;
    let mut top = 0;
    while top < height && !(count > 0 && !is_key && random.one_in(4)) {
        // Key frames cover everything.
        let bottom = top + 1 + random.below(height - top);
        let (mut left, mut right) = (0, width);
        if !is_key && random.one_in(3) {
            left = random.below(width);
            right = left + 1 + random.below(width - left);
        }
        let mut contents = Vec::new();
        for _ in 0..random.below(5) + u32::from(is_key) {
            let kind = 0x20 + random.below(8) as u8;
            contents.extend(write_codebook(random, kind));
            if random.one_in(8) {
                contents.extend(chunk(0x40, b"new"));
            }
        }
        let kind = [0x30, 0x32, 0x31][random.below(if is_key { 2 } else { 3 }) as usize];
        let blocks = (right - left) * (bottom - top);
        contents.extend(write_blocks(random, kind, blocks as usize));

        let place = match random.one_in(2) {
            // Right after the one before.
            true => [0, left, bottom - top, right],
            false => [top, left, bottom, right],
        };
        let length = (contents.len() as u32 + 12).to_be_bytes();
        strips.push(if is_key { 0x10 } else { 0x11 });
        strips.extend(&length[1..]);
        strips.extend(
            place
                .iter()
                .flat_map(|side| (4 * *side as u16).to_be_bytes()),
        );
        strips.extend(contents);
        count += 1;
        top = bottom;
    }
    let mut data = vec![random.below(2) as u8];
    data.extend(&(strips.len() as u32 + 10).to_be_bytes()[1..]);
    data.extend(size.iter().flat_map(|&size| (size as u16).to_be_bytes()));
    data.extend(count.to_be_bytes());
    data.extend(gap);
    data.extend(strips);
    data
}

/// Puts the samples of each frame in our order.
fn unpack(packed: &[u8], pixels: usize, has_palette: bool) -> Vec<u8> {
    let mut samples = Vec::new();
    if !has_palette {
        for frame in packed.chunks_exact(3 * pixels) {
            for color in [1, 2, 0] {
                samples.extend(frame[color..].iter().step_by(3));
            }
        }
        return samples;
    }
    // The palette comes after the numbers, with blue first.
    for frame in packed.chunks_exact(pixels + 1024) {
        let (numbers, palette) = frame.split_at(pixels);
        for color in [1, 0, 2] {
            let color = |&number: &u8| palette[4 * usize::from(number) + color];
            samples.extend(numbers.iter().map(color));
        }
    }
    samples
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cinepak_matches_ffmpeg() {
    for_each_seed("cinepak.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = [0; 2].map(|_| 1 + random.below(70));
        let has_palette = random.one_in(3);
        let mut palette = Writer::default();
        if has_palette {
            palette.random_bytes(random, 1024);
        }
        let gap: &[u8] = match random.below(12) {
            0 => &[0, 0],
            1 => &[0xfe, 0, 0, 6, 0, 0],
            _ => &[],
        };
        let count = 1 + random.below(6);
        let packets: Vec<_> = (0..count)
            .map(|number| {
                let is_key = number == 0 || random.one_in(5);
                write_picture(random, size, is_key, gap)
            })
            .collect();
        let bits = if has_palette { 8 } else { 24 };
        let size = (size[0] as usize, size[1] as usize);
        let file = avi_with_depth(*b"cvid", bits, size, &palette.bytes, &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, has_palette);
        (decode_avi(Codec::Cinepak, &file), expected)
    });
}
