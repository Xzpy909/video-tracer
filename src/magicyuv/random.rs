//! Compares random pictures and random codes with FFmpeg.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

use super::Kind;

/// FFmpeg encodes noise and slopes, which have to come back as they were.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_pictures_come_back() {
    for_each_seed("encoded.magicyuv.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (name, (x_shift, y_shift), planes) = [
            ("yuv420p", (1, 1), 3),
            ("yuv422p", (1, 0), 3),
            ("yuv444p", (0, 0), 3),
            ("yuva444p", (0, 0), 4),
            ("gbrp", (0, 0), 3),
            ("gbrap", (0, 0), 4),
            ("gray", (0, 0), 1),
        ][random.below(7) as usize];
        let size = [32, 4].map(|least| least + random.below(80) as usize);
        let (width, height) = (size[0] << x_shift, size[1] << y_shift);
        let mut samples = Vec::new();
        for plane in (0..1 + random.below(3)).flat_map(|_| 0..planes) {
            let (width, height) = match plane {
                1 | 2 => (size[0], size[1]),
                _ => (width, height),
            };
            let noise = 1 << random.below(9);
            let slopes = [random.below(4), random.below(4)];
            for i in 0..(width * height) as u32 {
                let (x, y) = (i % width as u32, i / width as u32);
                let sample = slopes[0] * x + slopes[1] * y + random.below(noise);
                samples.push(sample as u8);
            }
        }
        let prediction = ["left", "gradient", "median"][random.below(3) as usize];
        let slices = 1 + random.below(4);
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", name])
            .args(["-s", &format!("{width}x{height}"), "-i", "-"])
            .args(["-c:v", "magicyuv", "-pred", prediction])
            .args(["-slices", &slices.to_string(), "-threads", "1", "-f", "avi"]);
        let mut child = command.arg(path).stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&samples).unwrap();
        assert!(child.wait().unwrap().success(), "{command:?}");
        let frames = decode_avi(Codec::MagicYuv, &fs::read(path).unwrap());
        assert!(frames.iter().all(|frame| !frame.is_damaged()));
        (frames, samples)
    });
}

/// Makes the lengths of the codes of all values, and the codes that belong to them.
fn random_codes(random: &mut Random, values: usize) -> (Vec<u8>, Vec<(u32, u8)>) {
    let mut lengths = vec![0u8];
    // Some have many long codes.
    let is_steep = random.one_in(3);
    while lengths.len() < values {
        let range = match is_steep {
            true => lengths.len().min(40),
            false => lengths.len(),
        };
        let place = lengths.len() - 1 - random.below(range as u32) as usize;
        if lengths[place] < 32 {
            lengths[place] += 1;
            lengths.push(lengths[place]);
        } else {
            lengths.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    if random.one_in(2) {
        for i in (1..values).rev() {
            lengths.swap(i, random.below(i as u32 + 1) as usize);
        }
    }
    // The longest ones come first, and then those of small values.
    let mut order: Vec<_> = (0..values).collect();
    order.sort_by_key(|&value| 32 - lengths[value]);
    let mut next = 0u64;
    let mut codes = vec![(0, 0); values];
    for value in order {
        let free = 32 - u32::from(lengths[value]);
        codes[value] = ((next >> free) as u32, lengths[value]);
        next += 1 << free;
    }
    (lengths, codes)
}

/// Writes the lengths, and sometimes those that are the same as one number.
fn write_lengths(random: &mut Random, lengths: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    let mut rest = lengths;
    while let Some(&length) = rest.first() {
        let same = rest.iter().take_while(|&&other| other == length).count();
        let count = 1 + random.below(same.min(256) as u32) as usize;
        if count > 1 || random.one_in(9) {
            data.extend([length | 0x80, (count - 1) as u8]);
        } else {
            data.push(length);
        }
        rest = &rest[count..];
    }
    data
}

fn write_slice(random: &mut Random, bit_depth: u8, codes: &[(u32, u8)], samples: usize) -> Vec<u8> {
    let is_plain = random.one_in(5);
    let mut bits = BitWriter::default();
    bits.put(is_plain.into(), 8);
    bits.put(1 + random.below(3), 8);
    // Small differences are the most likely ones in real videos.
    let range = [codes.len() as u32, 9][random.below(2) as usize];
    for _ in 0..samples {
        let value = random.below(range);
        if is_plain {
            bits.put(value, bit_depth.into());
        } else {
            let (code, length) = codes[value as usize];
            bits.put(code, length.into());
        }
    }
    bits.bytes
}

/// `color` has the matrix and the flag for the range.
fn write_frame(
    random: &mut Random,
    number: u8,
    (width, height): (usize, usize),
    color: [u8; 2],
) -> Vec<u8> {
    let kind = Kind::new(number).unwrap();
    let mut flags = color[1];
    let slice_height = match random.below(3) {
        0 => height.next_multiple_of(4),
        _ => 4 * (1 + random.below(8) as usize),
    };
    // FFmpeg wants at least two rows in each slice then.
    let rest = height % slice_height;
    if random.one_in(3) && (rest == 0 || rest >= 4) {
        flags |= 2;
    }
    let mut tables = Vec::new();
    let (mut slices, mut places) = (Vec::new(), Vec::new());
    let mut count = 0;
    for plane in 0..kind.planes() {
        let (lengths, codes) = random_codes(random, 1 << kind.bit_depth);
        tables.extend(write_lengths(random, &lengths));
        let (x, y) = kind.chroma.shifts(plane);
        for start in (0..height).step_by(slice_height) {
            let rows = slice_height.min(height - start).div_ceil(1 << y);
            places.push(slices.len());
            let samples = rows * width.div_ceil(1 << x);
            slices.extend(write_slice(random, kind.bit_depth, &codes, samples));
            count += 1;
        }
    }
    let mut data = b"MAGY".to_vec();
    let put = |data: &mut Vec<u8>, number: usize| data.extend((number as u32).to_le_bytes());
    // The codes count as a part of what comes after the header.
    put(&mut data, 32);
    data.extend([7, number, 12, color[0], flags, 0, 0, 0]);
    for number in [width, height, width, slice_height, 0] {
        put(&mut data, number);
    }
    let first = 36 + 4 * count + 1 + count + tables.len() - 32;
    for place in places {
        put(&mut data, first + place);
    }
    data.push(kind.planes() as u8);
    data.resize(data.len() + count, 0);
    [data, tables, slices].concat()
}

/// Codes, kinds of samples and fields that the encoder of FFmpeg does not have.
#[test]
#[ignore = "needs FFmpeg"]
fn random_codes_match_ffmpeg() {
    for_each_seed("magicyuv.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let numbers = [
            0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e, 0x6f, 0x70, 0x71, 0x72,
            0x73, 0x76, 0x7b,
        ];
        let number = numbers[random.below(numbers.len() as u32) as usize];
        let size = (1 + random.below(70) as usize, 1 + random.below(50) as usize);
        // FFmpeg from version 8 converts frames to the colors of the first one.
        let color = [random.below(3) as u8, 4 * random.below(2) as u8];
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| write_frame(random, number, size, color))
            .collect();
        let file = avi(*b"MAGY", size, &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::MagicYuv, &file), ffmpeg(path, &[]))
    });
}
