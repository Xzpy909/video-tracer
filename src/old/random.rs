//! Writes videos in the simple formats with random contents.

use std::fs;

use crate::Codec;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// Writes a packet for a picture of this size. The number says which one it is.
type Write = fn(&mut Random, (usize, usize), u16, u32) -> Vec<u8>;

pub(super) fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

/// Puts the samples of FFmpeg's frames in our order.
pub(super) fn unpack(packed: &[u8], pixels: usize, kind: &str) -> Vec<u8> {
    let mut samples = Vec::new();
    let size = match kind {
        "monob" => pixels / 8,
        "pal8" => pixels + 1024,
        "rgb555" | "rgb565" => 2 * pixels,
        "argb" | "gbrap" | "bgr0" => 4 * pixels,
        _ => 3 * pixels,
    };
    for frame in packed.chunks_exact(size) {
        let mut part =
            |first: usize, step: usize| samples.extend(frame[first..].iter().step_by(step));
        match kind {
            "gbrp" | "gbrap" => samples.extend(frame),
            "rgb24" => [1, 2, 0].into_iter().for_each(|first| part(first, 3)),
            "bgr24" => [1, 0, 2].into_iter().for_each(|first| part(first, 3)),
            "bgr0" => [1, 0, 2].into_iter().for_each(|first| part(first, 4)),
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

#[test]
#[ignore = "needs FFmpeg"]
fn random_microsoft_rle_matches_ffmpeg() {
    fn write(random: &mut Random, size: (usize, usize), bits: u16, number: u32) -> Vec<u8> {
        let (width, height) = size;
        if random.one_in(6) {
            let stride = (width * usize::from(bits)).next_multiple_of(32) / 8;
            return bytes(random, stride * height);
        }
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
    let kinds = [(4, "pal8"), (8, "pal8"), (24, "bgr24")];
    compare(Codec::MicrosoftRle, &[1, 0, 0, 0], "msrle", &kinds, write);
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
