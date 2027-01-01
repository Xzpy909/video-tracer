//! Images with more bits or components than usual, and those without losses.

use super::*;
use crate::random::{decode, ffmpeg_as, for_each_seed, raw};

const DEPTH: &str = "mjpeg-depth.mjpg";

/// Takes numbers with 16 bits apart, and gives those in the upper bits.
fn upper_bits(bytes: &[u8], depth: u8) -> Vec<u8> {
    let (words, _) = bytes.as_chunks::<2>();
    let words = words.iter().map(|&word| u16::from_le_bytes(word));
    words
        .flat_map(|word| (word >> (16 - depth)).to_le_bytes())
        .collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_12_bits_match_ffmpeg() {
    for_each_seed(DEPTH, |seed, path| {
        let mut random = Random::new(seed);
        let mut kind = kind(&mut random, true);
        // FFmpeg does not know the others.
        kind.sampling = [SAMPLING[0], SAMPLING[2], SAMPLING[3], SAMPLING[4]][seed as usize % 4];
        kind.depth = 12;
        kind.components = match kind.sampling {
            [_] => 1,
            [_, (1, 1)] if kind.sampling[0] != (2, 1) && random.one_in(3) => 4,
            _ => 3,
        };
        if kind.components != 1 {
            kind.note = b"\xfeMade for a test";
        }
        let (stream, _) = image(random, &kind);
        std::fs::write(path, &stream).unwrap();
        let expected = ffmpeg_as(path, &["-f", "mjpeg", "-idct", "simple"], &[]);
        (
            decode(Codec::MotionJpeg, &stream),
            upper_bits(&expected, 12),
        )
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_four_components_match_ffmpeg() {
    for_each_seed("mjpeg-four.mjpg", |seed, path| {
        let mut random = Random::new(seed);
        let mut kind = kind(&mut random, true);
        kind.sampling = [SAMPLING[2], SAMPLING[4]][random.below(2) as usize];
        kind.components = 4;
        let notes: [&[u8]; 3] = [
            b"\xeeAdobe\0\x64\0\0\0\0\0",
            b"\xeeAdobe\0\x64\0\0\0\0\x02",
            b"\xfeMade for a test",
        ];
        let note = random.below(3) as usize;
        kind.note = notes[note];
        let (stream, _) = image(random, &kind);
        std::fs::write(path, &stream).unwrap();
        let output = [&["-pix_fmt", "gbrp"][..], &["-pix_fmt", "yuv444p"], &[]][note];
        let mut expected = ffmpeg_as(path, &["-f", "mjpeg", "-idct", "simple"], output);
        let frames = decode(Codec::MotionJpeg, &stream);
        if note < 2 {
            // FFmpeg always rounds down when it adds black, and even makes white a bit darker.
            let ours = raw(&frames[0]);
            for (theirs, ours) in expected.iter_mut().zip(ours) {
                if theirs.abs_diff(ours) <= 1 {
                    *theirs = ours;
                }
            }
        }
        (frames, expected)
    });
}

/// An image without losses, and whether it has colors as red, green and blue.
struct Lossless {
    depth: u8,
    is_rgb: bool,
    bytes: Vec<u8>,
}

fn write_lossless(seed: u64) -> Lossless {
    let random = &mut Random::new(seed);
    let (width, height) = random_size(random);
    let mut depth = 8 + random.below(9) as u8;
    let count = [1, 3, 3, 4][random.below(4) as usize];
    let luma = match (count, random.below(4)) {
        (3, 0) => (2, 2),
        (3, 1) => (2, 1),
        // FFmpeg has these only with 8 bits.
        (3, 2) if depth == 8 => [(4, 1), (1, 2)][random.below(2) as usize],
        _ => (1, 1),
    };
    let is_rgb = count > 1 && luma == (1, 1);
    let is_pegasus = is_rgb && count == 3 && depth == 9 && random.one_in(2);
    let mut out = vec![0xff, 0xd8];
    let segment = |out: &mut Vec<u8>, marker: u8, contents: &[u8]| {
        out.extend([0xff, marker]);
        out.extend(number(contents.len() + 2));
        out.extend(contents);
    };
    if is_pegasus {
        segment(&mut out, 0xe1, b"LJIF\0\x01\0\0\0\0\0\0\x02");
    }
    let mut head = vec![if is_pegasus { 8 } else { depth }];
    head.extend(number(height));
    head.extend(number(width));
    head.push(count as u8);
    for index in 0..count {
        let (across, down) = if index == 0 { luma } else { (1, 1) };
        head.extend([index as u8 + 1, (across << 4 | down) as u8, 0]);
    }
    segment(&mut out, 0xc3, &head);
    // Colors that depend on each other have to be in one scan. With parts, FFmpeg needs that too.
    let is_split = depth != 9 && random.one_in(2);
    let rows_in_part = (!is_split && random.one_in(2)).then(|| 1 + random.below(9) as usize);
    let scans: Vec<Vec<usize>> = match is_split {
        true => (0..count).map(|index| vec![index]).collect(),
        false => vec![(0..count).collect()],
    };
    depth = depth.max(8);
    for scan in scans {
        let shift = random.below(3) * random.below(2);
        let size = |index: usize| if index == 0 { luma } else { (1, 1) };
        let sizes: Vec<_> = match scan[..] {
            [_] => vec![(1, 1)],
            _ => scan.iter().map(|&index| size(index)).collect(),
        };
        let units = match scan[..] {
            [index] if index > 0 => (width.div_ceil(luma.0), height.div_ceil(luma.1)),
            [_] => (width, height),
            _ => (width.div_ceil(luma.0), height.div_ceil(luma.1)),
        };
        let table = table(random, 0, (0..=16).collect());
        segment(&mut out, 0xc4, &table.bytes);
        if let Some(rows) = rows_in_part {
            segment(&mut out, 0xdd, &number(rows * units.0));
        }
        let mut head = vec![scan.len() as u8];
        for &index in &scan {
            head.extend([index as u8 + 1, 0]);
        }
        let how = 1 + random.below(7);
        head.extend([how as u8, 0, shift as u8]);
        segment(&mut out, 0xda, &head);
        write_samples(
            random,
            &mut out,
            (how, depth, shift),
            units,
            &sizes,
            rows_in_part,
            &table.codes,
        );
    }
    out.extend([0xff, 0xd9]);
    Lossless {
        depth,
        is_rgb,
        bytes: out,
    }
}

/// Writes a scan of an image without losses.
fn write_samples(
    random: &mut Random,
    out: &mut Vec<u8>,
    (how, depth, shift): (u32, u8, u32),
    (columns, rows): (usize, usize),
    sizes: &[(usize, usize)],
    rows_in_part: Option<usize>,
    codes: &[(u32, u8, u16)],
) {
    let most = (1i32 << (u32::from(depth) - shift)) - 1;
    let noise = 1 + random.below(most as u32) as i32;
    let plane = |&(across, down): &(usize, usize)| vec![vec![0; across * columns]; down * rows];
    let mut planes: Vec<Vec<Vec<i32>>> = sizes.iter().map(plane).collect();
    let mut bits = BitWriter::default();
    for row in 0..rows {
        let row_in_part = rows_in_part.map_or(row, |rows| row % rows);
        if row > 0 && row_in_part == 0 {
            out.extend(finish(std::mem::take(&mut bits), true));
            out.extend([0xff, 0xd0 + ((row / rows_in_part.unwrap() - 1) % 8) as u8]);
        }
        for column in 0..columns {
            for (plane, &(across, down)) in planes.iter_mut().zip(sizes) {
                for place in 0..across * down {
                    let (x, y) = (
                        across * column + place % across,
                        down * row + place / across,
                    );
                    let is_first_row = down * row_in_part + place / across == 0;
                    let guess = match (x, is_first_row) {
                        (0, true) => (most + 1) / 2,
                        (_, true) => plane[y][x - 1],
                        (0, false) => plane[y - 1][0],
                        _ => {
                            let (a, b, c) = (plane[y][x - 1], plane[y - 1][x], plane[y - 1][x - 1]);
                            match how {
                                1 => a,
                                2 => b,
                                3 => c,
                                4 => a + b - c,
                                5 => a + (b - c).div_euclid(2),
                                6 => b + (a - c).div_euclid(2),
                                _ => (a + b).div_euclid(2),
                            }
                        }
                    };
                    let mut sample = (guess + random.signed(noise)).clamp(0, most);
                    // FFmpeg reads the largest difference in another way than the standard.
                    if (sample - guess) as i16 == i16::MIN {
                        sample ^= 1;
                    }
                    plane[y][x] = sample;
                    // Only the lowest 16 bits matter.
                    let value = i32::from((sample - guess) as i16);
                    let size = size(value);
                    bits.code(codes, size as u16);
                    let value = if value < 0 { value - 1 } else { value };
                    bits.put(value as u32 & ((1 << size) - 1), size);
                }
            }
        }
    }
    out.extend(finish(bits, true));
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_lossless_matches_ffmpeg() {
    for_each_seed("mjpeg-lossless.mjpg", |seed, path| {
        let image = write_lossless(seed);
        std::fs::write(path, &image.bytes).unwrap();
        let frames = decode(Codec::MotionJpeg, &image.bytes);
        let format = match (frames[0].plane_count(), image.depth) {
            _ if !image.is_rgb => None,
            (3, 8 | 9) => Some("gbrp"),
            (3, _) => Some("gbrp16le"),
            (_, 8 | 9) => Some("gbrap"),
            _ => Some("gbrap16le"),
        };
        let output: &[&str] = match &format {
            Some(format) => &["-pix_fmt", format],
            None => &[],
        };
        let expected = ffmpeg_as(path, &["-f", "mjpeg"], output);
        let expected = match image.is_rgb || image.depth == 8 {
            true => expected,
            false => upper_bits(&expected, image.depth),
        };
        (frames, expected)
    });
}
