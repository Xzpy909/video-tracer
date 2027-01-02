//! Writes videos in the simple formats with random contents.

use std::fs;

use super::random_screen::zlib;
use crate::Codec;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// Writes a packet for a picture of this size. The number says which one it is.
type Write = fn(&mut Random, (usize, usize), u16, u32) -> Vec<u8>;

pub(crate) fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

/// Puts the samples of FFmpeg's frames in our order.
pub(crate) fn unpack(packed: &[u8], pixels: usize, kind: &str) -> Vec<u8> {
    let mut samples = Vec::new();
    let size = match kind {
        "monob" => pixels / 8,
        "pal8" => pixels + 1024,
        "gray" | "bgr8" => pixels,
        "rgb555" | "rgb565" | "rgb444" | "yuyv422" | "uyvy422" => 2 * pixels,
        "argb" | "bgra" | "gbrap" | "bgr0" | "rgb0" | "rgb0 with 5 bits" => 4 * pixels,
        _ => 3 * pixels,
    };
    for frame in packed.chunks_exact(size) {
        let mut part =
            |first: usize, step: usize| samples.extend(frame[first..].iter().step_by(step));
        match kind {
            "gbrp" | "gbrap" => samples.extend(frame),
            "uyvy422" => [(1, 2), (0, 4), (2, 4)]
                .into_iter()
                .for_each(|(first, step)| part(first, step)),
            "yuyv422" => [(0, 2), (1, 4), (3, 4)]
                .into_iter()
                .for_each(|(first, step)| part(first, step)),
            "rgb24" => [1, 2, 0].into_iter().for_each(|first| part(first, 3)),
            "bgr24" => [1, 0, 2].into_iter().for_each(|first| part(first, 3)),
            "gray" => (0..3).for_each(|_| samples.extend(frame)),
            "bgr8" => {
                let three = |value: u8| value << 5 | value << 2 | value >> 1;
                samples.extend(frame.iter().map(|pixel| three(pixel >> 3 & 7)));
                samples.extend(frame.iter().map(|pixel| (pixel >> 6) * 85));
                samples.extend(frame.iter().map(|pixel| three(pixel & 7)));
            }
            "rgb444" => {
                for shift in [4, 0, 8] {
                    samples.extend(
                        frame
                            .as_chunks()
                            .0
                            .iter()
                            .map(|&pixel| (u16::from_le_bytes(pixel) >> shift & 15) as u8 * 17),
                    );
                }
            }
            "rgb0" => [1, 2, 0].into_iter().for_each(|first| part(first, 4)),
            "bgr0" => [1, 0, 2].into_iter().for_each(|first| part(first, 4)),
            // FFmpeg leaves the lowest bits at 0.
            "rgb0 with 5 bits" => {
                for first in [1, 2, 0] {
                    let part = frame[first..].iter().step_by(4);
                    samples.extend(part.map(|byte| byte | byte >> 5));
                }
            }
            "bgra" => [1, 0, 2, 3].into_iter().for_each(|first| part(first, 4)),
            "argb" => [2, 3, 1, 0].into_iter().for_each(|first| part(first, 4)),
            "monob" => {
                for _ in 0..3 {
                    let bits = frame
                        .iter()
                        .flat_map(|byte| (0..8).rev().map(move |i| byte >> i));
                    samples.extend(bits.map(|bit| 255 * (bit & 1)));
                }
            }
            "pal8" => {
                let (numbers, palette) = frame.split_at(pixels);
                for color in [1, 0, 2] {
                    let color = |&number: &u8| palette[4 * usize::from(number) + color];
                    samples.extend(numbers.iter().map(color));
                }
            }
            "rgb555" => {
                for shift in [5, 0, 10] {
                    samples.extend(frame.as_chunks().0.iter().map(|&pixel| {
                        let value = u16::from_le_bytes(pixel) >> shift & 31;
                        (value << 3 | value >> 2) as u8
                    }));
                }
            }
            "rgb565" => {
                for (shift, size) in [(5, 6), (0, 5), (11, 5)] {
                    samples.extend(frame.as_chunks().0.iter().map(|&pixel| {
                        let value = u16::from_le_bytes(pixel) >> shift & ((1 << size) - 1);
                        (value << (8 - size) | value >> (2 * size - 8)) as u8
                    }));
                }
            }
            _ => unreachable!(),
        }
    }
    samples
}

/// Compares videos with these bits per pixel, which FFmpeg decodes to these kinds of samples.
fn compare(codec: Codec, fourcc: &[u8; 4], name: &str, kinds: &[(u16, &str)], write: Write) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let (bits, kind) = kinds[random.below(kinds.len() as u32) as usize];
        // FFmpeg repeats the wrong blocks of Graphics if there is a gap after each row.
        let size = match codec {
            Codec::QuickTimeGraphics => (64 * (1 + random.below(2)), 1 + random.below(40)),
            _ => (4 + random.below(60), 4 + random.below(60)),
        };
        let size = (size.0 as usize, size.1 as usize);
        let has_palette = kind == "pal8" && codec != Codec::QuickDraw;
        let palette = match has_palette {
            true => bytes(random, 4 << bits),
            false => Vec::new(),
        };
        let count = 1 + random.below(4);
        let packets: Vec<_> = (0..count)
            .map(|number| write(random, size, bits, number))
            .collect();
        let file = avi_with_depth(*fourcc, bits.into(), size, &palette, &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, kind);
        (decode_avi(codec, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_microsoft_video_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        let mut data = Vec::new();
        let mut left = (size.0 / 4) * (size.1 / 4);
        let color = usize::from(bits / 8);
        while left > 0 {
            match random.below(5) {
                0 if number > 0 => {
                    let count = 1 + random.below(left.min(1023) as u32) as usize;
                    data.extend((0x8400 + count as u16).to_le_bytes());
                    left -= count;
                    continue;
                }
                1 if bits == 8 => data.extend([random.below(256) as u8, 0x80]),
                1 => data.extend([random.below(256) as u8, 0x90 + random.below(0x70) as u8]),
                2 if bits == 8 => {
                    data.extend([random.below(256) as u8, 0x90 + random.below(0x70) as u8]);
                    data.extend(bytes(random, 8));
                }
                _ => {
                    data.extend([random.below(256) as u8, random.below(0x80) as u8]);
                    let mut colors = bytes(random, 2 * color);
                    if bits == 16 && colors[1] & 0x80 != 0 {
                        colors.extend(bytes(random, 12));
                    }
                    data.extend(colors);
                }
            }
            left -= 1;
        }
        data.extend([0, 0]);
        data
    }
    let kinds = [(8, "pal8"), (16, "rgb555")];
    compare(Codec::MicrosoftVideo1, b"CRAM", "msvideo1", &kinds, write);
}

/// Writes the runs of pixels that Microsoft RLE has.
fn runs(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
    let (width, height) = size;
    let mut data = Vec::new();
    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < width {
            let left = (width - x) as u32;
            let count = 1 + random.below(left.min(255));
            let color = usize::from(bits.div_ceil(8));
            match random.below(4) {
                0 if number > 0 && count < left => {
                    // Sometimes up too.
                    let up = random.below(3).min((height - 1 - y) as u32);
                    data.extend([0, 2, count as u8, up as u8]);
                    y += up as usize;
                }
                1 if count > 2 => {
                    data.extend([0, count as u8]);
                    let size = (count as usize * usize::from(bits)).div_ceil(8);
                    data.extend(bytes(random, size));
                    if bits < 24 && !size.is_multiple_of(2) {
                        data.push(0);
                    }
                }
                _ => {
                    data.push(count as u8);
                    data.extend(bytes(random, color));
                }
            }
            x += count as usize;
            if number > 0 && random.one_in(20) {
                break;
            }
        }
        y += 1;
        // The last row does not need this.
        if y < height {
            data.extend([0, 0]);
        }
    }
    data.extend([0, 1]);
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_microsoft_rle_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        if random.one_in(6) {
            let stride = (size.0 * usize::from(bits)).next_multiple_of(32) / 8;
            return bytes(random, stride * size.1);
        }
        runs(random, size, bits, number)
    }
    let kinds = [(4, "pal8"), (8, "pal8"), (24, "bgr24")];
    compare(Codec::MicrosoftRle, &[1, 0, 0, 0], "msrle", &kinds, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tscc_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        if number > 0 && random.one_in(5) {
            return vec![0, 0];
        }
        let runs = runs(random, size, bits, number);
        zlib(random, &runs)
    }
    let kinds = [(8, "pal8"), (16, "rgb555"), (24, "bgr24"), (32, "bgr0")];
    compare(Codec::Tscc, b"tscc", "tscc", &kinds, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_animation_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        let (width, height) = size;
        if number > 0 && random.one_in(8) {
            return vec![0, 0, 0, 4];
        }
        let mut rows = 0..height;
        let mut data = vec![0; 4];
        if number > 0 && random.one_in(2) {
            rows.start = random.below(height as u32) as usize;
            rows.end = rows.start + 1 + random.below((height - rows.start) as u32) as usize;
            data.extend([0, 8]);
            for number in [rows.start, 0, rows.len(), 0] {
                data.extend((number as u16).to_be_bytes());
            }
        } else {
            data.extend([0, 0]);
        }
        let (pixels, group) = match bits {
            1 => (16, 2),
            2..=8 => (32 / usize::from(bits), 4),
            _ => (1, usize::from(bits) / 8),
        };
        for _ in rows {
            let mut left = width.div_ceil(pixels);
            let mut is_start = true;
            loop {
                let can_skip = number > 0 && left > 0 && random.one_in(3);
                let skip = match can_skip {
                    true => random.below(left.min(100) as u32) as usize,
                    false => 0,
                };
                if bits == 1 {
                    data.push(skip as u8 | if is_start { 0x80 } else { 0 });
                } else if is_start {
                    data.push(skip as u8 + 1);
                } else if can_skip {
                    data.extend([0, skip as u8 + 1]);
                }
                is_start = false;
                left -= skip;
                if left == 0 {
                    data.push(0xff);
                    break;
                }
                let count = 1 + random.below(left.min(100) as u32) as usize;
                if count > 1 && random.one_in(2) {
                    data.push((count as u8).wrapping_neg());
                    data.extend(bytes(random, group));
                } else {
                    data.push(count as u8);
                    data.extend(bytes(random, count * group));
                }
                left -= count;
            }
        }
        data.extend([0, 0]);
        let size = (data.len() as u32).to_be_bytes();
        data[..4].copy_from_slice(&size);
        data
    }
    let kinds = [
        (1, "pal8"),
        (2, "pal8"),
        (4, "pal8"),
        (8, "pal8"),
        (16, "rgb555"),
        (24, "rgb24"),
        (32, "argb"),
    ];
    compare(Codec::QuickTimeAnimation, b"rle ", "qtrle", &kinds, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_apple_video_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), _: u16, number: u32) -> Vec<u8> {
        let mut data = vec![0xe1, 0, 0, 0];
        let mut left = size.0.div_ceil(4) * size.1.div_ceil(4);
        while left > 0 {
            let count = 1 + random.below(left.min(32) as u32) as usize;
            let low = count as u8 - 1;
            match random.below(5) {
                0 if number > 0 => data.push(0x80 | low),
                1 => {
                    data.push(0xa0 | low);
                    data.extend(bytes(random, 2));
                }
                2 => {
                    data.push(0xc0 | low);
                    data.extend(bytes(random, 4 + 4 * count));
                }
                is_short => {
                    // The highest bit of the second color tells which one it is.
                    let size = if is_short == 3 { 2 + 2 + 4 } else { 32 };
                    let mut block = bytes(random, size);
                    block[0] &= 0x7f;
                    block[2] = block[2] & 0x7f | if is_short == 3 { 0x80 } else { 0 };
                    data.extend(block);
                    left -= 1;
                    continue;
                }
            }
            left -= count;
        }
        let size = (data.len() as u32).to_be_bytes();
        data[1..4].copy_from_slice(&size[1..]);
        data
    }
    let kinds = [(16, "rgb555")];
    compare(Codec::AppleVideo, b"rpza", "rpza", &kinds, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_graphics_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), _: u16, number: u32) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 0];
        let all = size.0.div_ceil(4) * size.1.div_ceil(4);
        let mut left = all;
        while left > 0 {
            let kind = random.below(8);
            let is_second = random.one_in(2);
            let back = if kind == 2 { 2 } else { 1 };
            let most = if kind < 4 && is_second { 256 } else { 16 };
            if kind == 0 && number == 0 || all - left < back && matches!(kind, 1 | 2) || left < back
            {
                continue;
            }
            let count = 1 + random.below((left / back).min(most) as u32) as usize;
            let code = (kind as u8) << 5 | if is_second { 0x10 } else { 0 };
            if most == 256 {
                data.extend([code, count as u8 - 1]);
            } else {
                data.push(code | (count as u8 - 1));
            }
            let colors = 1 << kind.saturating_sub(3);
            let size = match kind {
                0..3 => 0,
                3 => 1,
                7 => 16 * count,
                _ => (if is_second { 1 } else { colors }) + count * (2 * (kind as usize - 3)),
            };
            data.extend(bytes(random, size));
            left -= back * count;
        }
        let size = (data.len() as u32).to_be_bytes();
        data[1..4].copy_from_slice(&size[1..]);
        data
    }
    let kinds = [(8, "pal8")];
    compare(Codec::QuickTimeGraphics, b"smc ", "smc", &kinds, write);
}

/// Packs rows of values with some bytes each.
fn pack(random: &mut Random, values: usize, size: usize) -> Vec<u8> {
    let mut data = Vec::new();
    let mut left = values;
    while left > 0 {
        let count = 1 + random.below(left.min(128) as u32) as usize;
        if count > 1 && random.one_in(2) {
            data.push((257 - count) as u8);
            data.extend(bytes(random, size));
        } else {
            data.push(count as u8 - 1);
            data.extend(bytes(random, count * size));
        }
        left -= count;
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_planar_rgb_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, _: u32) -> Vec<u8> {
        let rows = size.1 * usize::from(bits / 8);
        let rows: Vec<_> = (0..rows).map(|_| pack(random, size.0, 1)).collect();
        let sizes = rows.iter().map(|row| (row.len() as u16).to_be_bytes());
        let mut data = sizes.collect::<Vec<_>>().concat();
        data.extend(rows.concat());
        // FFmpeg wants more bytes than there may be.
        let least = usize::from(bits / 8) * size.1 * (2 + 2 * (size.0 + 128).div_ceil(129));
        data.resize(data.len().max(least), 0);
        data
    }
    let kinds = [(8, "pal8"), (24, "gbrp"), (32, "gbrap")];
    compare(Codec::PlanarRgb, b"8BPS", "8bps", &kinds, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_quickdraw_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, _: u32) -> Vec<u8> {
        let mut data = vec![0; if random.one_in(4) { 512 } else { 0 }];
        let mut put = |numbers: &[usize]| {
            let numbers = numbers.iter().map(|&number| (number as u16).to_be_bytes());
            data.extend(numbers.collect::<Vec<_>>().concat());
        };
        let (width, height) = size;
        put(&[0, 0, 0, height, width, 0x11, 0x2ff]);
        put(&[0xc00, 0xfffe, 0, 72, 0, 72, 0, 0, 0, height, width, 0, 0]);
        put(&[1, 10, 0, 0, height, width]);
        // FFmpeg expects that all rows are large.
        let stride = 0x8000 + 300;
        let (code, count, part) = match bits {
            16 => (0x9a, 3, 5),
            24 => (0x9a, 3, 8),
            32 => (0x9a, 4, 8),
            _ => (0x98, 1, bits.into()),
        };
        put(&[code]);
        if code == 0x9a {
            put(&[0, 0xff]);
        }
        put(&[stride, 0, 0, height, width, 0, 0, 0, 0, 72, 0, 72, 0, 0, 0]);
        put(&[count, part, 0, 0, 0, 0, 0, 0]);
        if code == 0x98 {
            let colors = 1 << bits;
            put(&[0, 0, 0, colors - 1]);
            for number in 0..colors {
                put(&[number, random.below(65536) as usize, 0x1234, 0x5678]);
            }
        }
        put(&[0, 0, height, width, 0, 0, height, width, 0]);
        for _ in 0..height {
            let row = match bits {
                16 => pack(random, width, 2),
                2 | 4 => pack(random, (width * usize::from(bits)).div_ceil(8), 1),
                _ => pack(random, width * count, 1),
            };
            data.extend((row.len() as u16).to_be_bytes());
            data.extend(row);
        }
        data.resize(data.len().next_multiple_of(2), 0);
        data.extend([0, 0xff]);
        data
    }
    let kinds = [
        (4, "pal8"),
        (8, "pal8"),
        (16, "rgb555"),
        (24, "rgb24"),
        (32, "argb"),
    ];
    compare(Codec::QuickDraw, b"qdrw", "qdraw", &kinds, write);
}

/// Files without a palette have one of those of a Macintosh.
/// A chunk of a FLIC file or of a packet in it. The size counts all of it.
fn chunk(kind: u16, data: &[u8]) -> Vec<u8> {
    let size = (6 + data.len() as u32).to_le_bytes();
    [&size, &kind.to_le_bytes()[..], data].concat()
}

/// Writes a row as runs of equal units and as units one after the other. `sign` is for the runs.
fn write_runs(random: &mut Random, units: usize, unit: usize, sign: i8) -> Vec<u8> {
    let mut data = Vec::new();
    let mut left = units;
    while left > 0 {
        let count = 1 + random.below(left.min(40) as u32) as usize;
        let is_run = random.one_in(2);
        data.push(if is_run { sign } else { -sign }.wrapping_mul(count as i8) as u8);
        data.extend(bytes(random, if is_run { unit } else { count * unit }));
        left -= count;
    }
    data
}

/// The same with gaps, and returns how many parts there are. One unit is `skip` wide.
fn write_parts(
    random: &mut Random,
    width: usize,
    unit: usize,
    (skip, sign): (usize, i8),
) -> (u8, Vec<u8>) {
    let (mut data, mut count, mut left) = (Vec::new(), 0, width);
    while left >= skip && !random.one_in(4) {
        let gap = random.below(left.min(20) as u32 + 1) as usize;
        left -= gap;
        let most = left / skip;
        let size = if most == 0 {
            0
        } else {
            1 + random.below(most.min(30) as u32) as usize
        };
        let is_run = size > 0 && random.one_in(2);
        data.extend([
            gap as u8,
            if is_run { sign } else { -sign }.wrapping_mul(size as i8) as u8,
        ]);
        data.extend(bytes(random, if is_run { unit } else { size * unit }));
        left -= size * skip;
        count += 1;
    }
    (count, data)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_flic_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        let (width, height) = size;
        let unit = usize::from(bits).div_ceil(8);
        let stride = if bits == 1 {
            width.div_ceil(8)
        } else {
            width * unit
        };
        let mut chunks = Vec::new();
        for _ in 0..if bits == 8 {
            random.below(3) + u32::from(number == 0)
        } else {
            0
        } {
            let mut data = (1 + random.below(3) as u16).to_le_bytes().to_vec();
            for _ in 0..data[0] {
                let count = random.below(80) as u8;
                data.extend([random.below(90) as u8, count]);
                data.extend(bytes(
                    random,
                    3 * if count == 0 { 256 } else { count.into() },
                ));
            }
            chunks.push(chunk([4, 11][random.below(2) as usize], &data));
        }
        for part in 0..1 + random.below(3) {
            let is_first = number == 0 && part == 0;
            let choice = match random.below(if is_first { 3 } else { 7 }) {
                // FFmpeg knows only two kinds of chunks with one bit.
                choice @ 3.. if bits == 1 => 4 * (choice % 2),
                choice => choice,
            };
            let (kind, mut data) = match choice {
                0 if bits > 1 => {
                    let row = width.next_multiple_of(if bits == 8 { 4 } else { 2 }) * unit;
                    let kind = if bits > 8 && random.one_in(2) { 26 } else { 16 };
                    (kind, bytes(random, row * height))
                }
                1 if bits > 8 => {
                    let rows = (0..height)
                        .flat_map(|_| [vec![0], write_runs(random, width, unit, 1)].concat());
                    (25, rows.collect())
                }
                0..3 => {
                    let rows = (0..height)
                        .flat_map(|_| [vec![0], write_runs(random, stride, 1, 1)].concat());
                    (15, rows.collect())
                }
                3 if bits > 1 => (13, Vec::new()),
                4 if bits <= 8 => {
                    let first = random.below(height as u32) as usize;
                    let count = random.below((height - first) as u32 + 1) as usize;
                    let mut data = [first as u16, count as u16].map(u16::to_le_bytes).concat();
                    for _ in 0..count {
                        let (count, parts) = write_parts(random, stride, 1, (1, -1));
                        data.push(count);
                        data.extend(parts);
                    }
                    (12, data)
                }
                // A small picture for a preview.
                5 if bits == 8 => (18, bytes(random, 9)),
                _ => {
                    let (mut y, mut count, mut rows) = (0, 0u16, Vec::new());
                    while y < height && !random.one_in(20) {
                        if random.one_in(4) {
                            let gap = 1 + random.below((height - y) as u32) as u16;
                            y += usize::from(gap);
                            rows.extend(gap.wrapping_neg().to_le_bytes());
                            continue;
                        }
                        let (parts, data) = match bits {
                            8 => write_parts(random, width, 2, (2, -1)),
                            _ => write_parts(random, width, unit, (1, -1)),
                        };
                        rows.extend([parts, 0]);
                        rows.extend(data);
                        y += 1;
                        count += 1;
                    }
                    (7, [count.to_le_bytes().to_vec(), rows].concat())
                }
            };
            if data.len() % 2 == 1 {
                data.push(0);
            }
            chunks.push(chunk(kind, &data));
        }
        let start = [&(chunks.len() as u16).to_le_bytes()[..], &[0; 8]].concat();
        chunk(0xf1fa, &[start, chunks.concat()].concat())
    }
    for_each_seed("flic.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (4 + random.below(60) as usize, 4 + random.below(60) as usize);
        let kinds = [
            (1, 1, "monob"),
            (8, 8, "pal8"),
            (8, 0, "pal8"),
            (15, 16, "rgb555"),
            (16, 16, "rgb565"),
            (24, 24, "bgr24"),
        ];
        let (bits, written_bits, kind) = kinds[random.below(6) as usize];
        // Then the rows have no gaps at their ends.
        let size = if bits == 1 {
            (size.0.next_multiple_of(8), size.1)
        } else {
            size
        };
        let file_kind = if bits == 16 || random.one_in(3) {
            0xaf44u16
        } else {
            0xaf12
        };
        let file_kind = if bits == 15 { 0xaf12 } else { file_kind };
        let mut config = vec![0; 128];
        config[4..6].copy_from_slice(&file_kind.to_le_bytes());
        config[12] = written_bits;
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| write(random, size, bits, number))
            .collect();
        let file = avi_with_depth(*b"AFLC", 8, size, &config, &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, kind);
        (decode_avi(Codec::Flic, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cin_matches_ffmpeg() {
    for_each_seed("cin", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (4 + random.below(60) as usize, 4 + random.below(60) as usize);
        let colors = [2, 20, 255][random.below(3) as usize];
        let mut tables = vec![0; 1 << 16];
        for table in tables.chunks_mut(256) {
            for _ in 0..1 + random.below(colors) {
                table[random.below(256) as usize] = random.below(256) as u8;
            }
        }
        let palette = bytes(random, 768);
        let number = |value: usize| (value as u32).to_le_bytes();
        let mut file = [size.0, size.1, 0, 0, 0].map(number).concat();
        file.extend(&tables);
        let mut packets = Vec::new();
        for index in 0..1 + random.below(3) {
            // The longest codes have less than 20 bits.
            let data = bytes(random, 3 * size.0 * size.1);
            file.extend(number(usize::from(index == 0)));
            if index == 0 {
                file.extend(&palette);
            }
            file.extend([data.len() + 4, size.0 * size.1].map(number).concat());
            file.extend(&data);
            packets.push(data);
        }
        file.extend(number(2));
        fs::write(path, &file).unwrap();
        let expected = unpack(
            &ffmpeg(path, &["-v", "fatal", "-f", "idcin"]),
            size.0 * size.1,
            "pal8",
        );
        let palette = palette.as_chunks().0.iter();
        let palette = palette.flat_map(|&[red, green, blue]| [blue, green, red, 0]);
        let config: Vec<u8> = tables.into_iter().chain(palette).collect();
        // FFmpeg does not know this format in an AVI file, but other tests here need one.
        let file = avi_with_depth(*b"CIN ", 8, size, &config, &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::IdCin, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_roq_matches_ffmpeg() {
    /// Two bits for each block, and what comes after each eight of them.
    #[derive(Default)]
    struct Writer {
        data: Vec<u8>,
        ways: u16,
        count: u32,
        waiting: Vec<u8>,
    }
    impl Writer {
        fn way(&mut self, way: u32) {
            if self.count == 8 {
                self.finish();
            }
            self.ways |= (way as u16) << (14 - 2 * self.count);
            self.count += 1;
        }

        fn finish(&mut self) {
            self.data.extend(self.ways.to_le_bytes());
            self.data.append(&mut self.waiting);
            (self.ways, self.count) = (0, 0);
        }
    }
    fn chunk(kind: u16, extra: [u8; 2], data: &[u8]) -> Vec<u8> {
        let size = (data.len() as u32).to_le_bytes();
        [&kind.to_le_bytes()[..], &size, &extra, data].concat()
    }
    /// A vector that stays inside.
    fn vector(
        random: &mut Random,
        place: [usize; 2],
        size: [usize; 2],
        own: usize,
        mean: [i32; 2],
    ) -> Option<u8> {
        (0..20).find_map(|_| {
            let parts = [random.below(16) as i32, random.below(16) as i32];
            let is_inside = (0..2).all(|i| {
                let at = place[i] as i32 + 8 - parts[i] - mean[i];
                at >= 0 && at as usize + own <= size[i]
            });
            is_inside.then_some((parts[0] << 4 | parts[1]) as u8)
        })
    }
    for_each_seed("roq", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = [0; 2].map(|_| 16 * (1 + random.below(5)) as usize);
        let mut packets = Vec::new();
        for number in 0..1 + random.below(5) {
            let mut packet = Vec::new();
            if number == 0 || random.one_in(2) {
                let counts = match number {
                    0 => [0, 0],
                    _ => [random.below(256) as u8, 1 + random.below(255) as u8],
                };
                let count = |count: u8| if count == 0 { 256 } else { usize::from(count) };
                let large = if number > 0 && counts[0] == 0 {
                    0
                } else {
                    4 * count(counts[0])
                };
                let data = bytes(random, 6 * count(counts[1]) + large);
                packet = chunk(0x1002, counts, &data);
            }
            let mean = [0; 2].map(|_| random.signed(9));
            let mut writer = Writer::default();
            for index in 0..size[0] * size[1] / 64 {
                let (group, part) = (index / 4, index % 4);
                let x = group % (size[0] / 16) * 16 + part % 2 * 8;
                let y = group / (size[0] / 16) * 16 + part / 2 * 8;
                let mut parts = vec![(x, y, 8)];
                while let Some((x, y, own)) = parts.pop() {
                    let way = if number == 0 {
                        2 + random.below(2)
                    } else {
                        random.below(4)
                    };
                    let vector = vector(random, [x, y], size, own, mean);
                    let way = if way == 1 && vector.is_none() { 2 } else { way };
                    writer.way(way);
                    match way {
                        0 => {}
                        1 => writer.waiting.extend(vector),
                        3 if own == 8 => {
                            let places = [(4, 4), (0, 4), (4, 0), (0, 0)];
                            parts.extend(places.map(|place| (x + place.0, y + place.1, 4)));
                        }
                        3 => writer.waiting.extend(bytes(random, 4)),
                        _ => writer.waiting.push(random.below(256) as u8),
                    }
                }
            }
            writer.finish();
            let extra = [mean[1] as u8, mean[0] as u8];
            packet.extend(chunk(0x1011, extra, &writer.data));
            packets.push(packet);
        }
        let mut file = [&[0x84, 0x10, 255, 255, 255, 255, 30, 0][..]].concat();
        let sizes = [size[0] as u16, size[1] as u16, 8, 4].map(u16::to_le_bytes);
        file.extend(chunk(0x1001, [0; 2], &sizes.concat()));
        file.extend(packets.concat());
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &[]);
        // FFmpeg does not know this format in an AVI file, but other tests here need one.
        let file = avi_with_depth(*b"RoQV", 24, (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Roq, &file), expected)
    });
}

#[test]
fn macintosh_palettes() {
    let color = |bits, is_gray, number: usize| super::macintosh_palette(bits, is_gray)[number];
    assert_eq!(color(8, false, 1), [255, 255, 204]);
    assert_eq!(color(8, false, 214), [0, 0, 51]);
    assert_eq!(
        [215, 225, 244].map(|n| color(8, false, n)),
        [[238, 0, 0], [0, 238, 0], [0, 0, 17]]
    );
    assert_eq!([245, 254, 255].map(|n| color(8, false, n)[0]), [238, 17, 0]);
    assert_eq!(
        [0, 1, 254, 255].map(|n| color(8, true, n)[0]),
        [255, 254, 1, 0]
    );
    assert_eq!([0, 1, 3].map(|n| color(2, true, n)[1]), [255, 170, 0]);
    assert_eq!([0, 1, 3].map(|n| color(2, false, n)[1]), [255, 172, 0]);
    assert_eq!((color(1, true, 0), color(1, true, 1)), ([255; 3], [0; 3]));
}

/// Codes of Smacker as a tree, which a decoder changes while it reads.
struct SmackerTree {
    /// The values or, for the last three ones, which one it is.
    leaves: Vec<Result<u16, usize>>,
    /// The way to each of them.
    codes: Vec<(u32, u32)>,
    /// The newest one is the first.
    last: [u16; 3],
}

impl SmackerTree {
    fn codes(random: &mut Random, count: usize, longest: u32) -> Vec<(u32, u32)> {
        let mut codes = vec![(0, 0)];
        while codes.len() < count {
            let place = random.below(codes.len() as u32) as usize;
            let (code, length) = codes[place];
            if length < longest {
                codes[place] = (code, length + 1);
                codes.insert(place + 1, (code | 1 << length, length + 1));
            }
        }
        codes
    }

    /// Writes how a tree looks. Before each value comes a 1 for each way that opens there.
    fn write(
        codes: &[(u32, u32)],
        bits: &mut SmallBits,
        mut value: impl FnMut(&mut SmallBits, usize),
    ) {
        for (place, &(code, length)) in codes.iter().enumerate() {
            let known = (32 - code.leading_zeros()).min(length);
            (known..length).for_each(|_| bits.put(1, 1));
            bits.put(0, 1);
            value(bits, place);
        }
        bits.put(0, 1);
    }

    /// Makes a tree and writes it. Returns its size too.
    fn new(random: &mut Random, bits: &mut SmallBits, can_miss: bool) -> (SmackerTree, u32) {
        if can_miss && random.one_in(8) {
            bits.put(0, 1);
            let tree = SmackerTree {
                leaves: vec![Ok(0)],
                codes: vec![(0, 0)],
                last: [0; 3],
            };
            return (tree, 0);
        }
        bits.put(1, 1);
        let parts = [0; 2].map(|_| {
            let count = [1, 2, 30, 256][random.below(4) as usize];
            let mut all: Vec<u32> = (0..256).collect();
            let values: Vec<_> = (0..count)
                .map(|_| all.swap_remove(random.below(all.len() as u32) as usize))
                .collect();
            let codes = SmackerTree::codes(random, count, 20);
            if count == 1 && random.one_in(2) {
                bits.put(0, 1);
                return (vec![0], codes);
            }
            bits.put(1, 1);
            SmackerTree::write(&codes, bits, |bits, place| bits.put(values[place], 8));
            (values, codes)
        });
        let pairs = parts[0].0.len() * parts[1].0.len();
        let count = (1 + random.below(100) as usize).min(pairs);
        let mut chosen = Vec::new();
        while chosen.len() < count {
            let pair = parts
                .each_ref()
                .map(|part| random.below(part.0.len() as u32) as usize);
            if !chosen.contains(&pair) {
                chosen.push(pair);
            }
        }
        let value = |pair: [usize; 2]| (parts[0].0[pair[0]] | parts[1].0[pair[1]] << 8) as u16;
        let mut leaves: Vec<_> = chosen.iter().map(|&pair| Ok(value(pair))).collect();
        // Marks can also be values that have no code.
        let mut marks = Vec::new();
        while marks.len() < 3 {
            let mark = match random.below(3) {
                0 => random.below(1 << 16) as u16,
                _ => value(chosen[random.below(count as u32) as usize]),
            };
            if !marks.contains(&mark) {
                marks.push(mark);
            } else if count < 3 {
                marks.push((0..).find(|mark| !marks.contains(mark)).unwrap());
            }
        }
        for leaf in &mut leaves {
            let place = marks.iter().position(|&mark| Ok(mark) == *leaf);
            *leaf = place.map_or(*leaf, Err);
        }
        marks.iter().for_each(|&mark| bits.put(mark.into(), 16));
        let codes = SmackerTree::codes(random, count, 24);
        SmackerTree::write(&codes, bits, |bits, place| {
            for (part, at) in parts.iter().zip(chosen[place]) {
                bits.put(part.1[at].0, part.1[at].1);
            }
        });
        let size = 4 * (2 * count as u32 + 2) + random.below(4);
        let tree = SmackerTree {
            leaves,
            codes,
            last: [0; 3],
        };
        (tree, size)
    }

    /// Writes any code and returns its value.
    fn put(&mut self, random: &mut Random, bits: &mut SmallBits) -> u16 {
        let place = random.below(self.codes.len() as u32) as usize;
        bits.put(self.codes[place].0, self.codes[place].1);
        let value = self.leaves[place].unwrap_or_else(|number| self.last[number]);
        if value != self.last[0] {
            self.last = [value, self.last[0], self.last[1]];
        }
        value
    }
}

/// Writes bits with the least significant one first.
#[derive(Default)]
pub(crate) struct SmallBits {
    pub bytes: Vec<u8>,
    count: usize,
}

impl SmallBits {
    pub fn put(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            self.bytes[self.count / 8] |= ((value >> bit & 1) << (self.count % 8)) as u8;
            self.count += 1;
        }
    }

    /// Goes to the next number with this many bits.
    pub fn align(&mut self, size: usize) {
        while !self.count.is_multiple_of(size) {
            self.put(0, 1);
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_smacker_matches_ffmpeg() {
    for_each_seed("smacker.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = (4 + random.below(90) as usize, 4 + random.below(90) as usize);
        let fourcc = [*b"SMK2", *b"SMK4"][random.below(2) as usize];
        let mut bits = SmallBits::default();
        // The masks, pairs of colors, pairs of pixels, and kinds of blocks.
        let made =
            [true, true, true, false].map(|can_miss| SmackerTree::new(random, &mut bits, can_miss));
        let sizes: Vec<u8> = made
            .iter()
            .flat_map(|(_, size)| size.to_le_bytes())
            .collect();
        let mut trees = made.map(|(tree, _)| tree);
        bits.bytes.push(0);
        let codes = bits.bytes;

        let (mut flags, mut chunks, mut packets) = (Vec::new(), Vec::new(), Vec::new());
        let mut palette = [0; 768];
        for number in 0..1 + random.below(5) {
            let has_palette = number == 0 || random.one_in(3);
            let mut chunk = Vec::new();
            if has_palette {
                let values: Vec<u8> = (0..768).map(|_| random.below(64) as u8).collect();
                // The size comes in units of four bytes.
                chunk.push(193);
                chunk.extend(&values);
                chunk.resize(4 * 193, 0);
                let colors = palette.iter_mut().zip(values);
                colors.for_each(|(color, value)| *color = value << 2 | value >> 4);
            }
            let mut bits = SmallBits::default();
            trees.iter_mut().for_each(|tree| tree.last = [0; 3]);
            let count = (size.0 / 4) * (size.1 / 4);
            let mut done = 0;
            while done < count {
                let [masks, colors, pixels, kinds] = &mut trees;
                let kind = kinds.put(random, &mut bits);
                let run = match usize::from(kind >> 2 & 63) {
                    run @ 0..59 => run + 1,
                    run => 128 << (run - 59),
                };
                let run = run.min(count - done);
                done += run;
                match kind & 3 {
                    0 => (0..run).for_each(|_| {
                        colors.put(random, &mut bits);
                        masks.put(random, &mut bits);
                    }),
                    1 => {
                        let mut codes = 8;
                        if &fourcc == b"SMK4" {
                            let mode = random.below(3);
                            bits.put([0, 1, 2][mode as usize], [2, 1, 2][mode as usize]);
                            codes = [8, 2, 4][mode as usize];
                        }
                        (0..codes * run).for_each(|_| {
                            pixels.put(random, &mut bits);
                        });
                    }
                    _ => {}
                }
            }
            let mut data = bits.bytes;
            data.resize((data.len() + 1).next_multiple_of(4), 0);
            let is_key = number == 0 || random.one_in(4);
            let start = [u8::from(is_key) << 1 | u8::from(has_palette)];
            packets.push([&start, &palette[..], &data].concat());
            chunk.extend(data);
            flags.push((
                chunk.len() as u32 | u32::from(is_key),
                u8::from(has_palette),
            ));
            chunks.extend(chunk);
        }
        let number = |value: usize| (value as u32).to_le_bytes();
        let mut file = fourcc.to_vec();
        file.extend([size.0, size.1, packets.len(), 40, 0].map(number).concat());
        file.extend([0; 28]);
        file.extend(number(codes.len()));
        file.extend(&sizes);
        // There are no seven tracks with sound.
        file.extend([0; 32]);
        file.extend(flags.iter().flat_map(|(size, _)| size.to_le_bytes()));
        file.extend(flags.iter().map(|(_, kind)| kind));
        file.extend(&codes);
        file.extend(chunks);
        fs::write(path, &file).unwrap();
        // It warns about codes that are missing.
        let options = ["-v", "fatal", "-f", "smk"];
        let expected = unpack(&ffmpeg(path, &options), size.0 * size.1, "pal8");
        let config = [sizes, codes].concat();
        let file = avi_with_depth(fourcc, 8, size, &config, &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Smacker, &file), expected)
    });
}
