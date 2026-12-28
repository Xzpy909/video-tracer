//! Compares random pictures and random codes with FFmpeg.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

use super::{Kind, Setup, Storage};

/// FFmpeg encodes noise and slopes, which have to come back as they were.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_pictures_come_back() {
    for_each_seed("encoded.utvideo.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (name, (x_shift, y_shift), planes) = [
            ("yuv420p", (1, 1), 3),
            ("yuv422p", (1, 0), 3),
            ("yuv444p", (0, 0), 3),
            ("gbrp", (0, 0), 3),
            ("gbrap", (0, 0), 4),
        ][random.below(5) as usize];
        // FFmpeg cannot store pictures that need more room than their samples. Those are small,
        // or have more noise.
        let size = [32, 4].map(|least| least + random.below(80) as usize);
        let (width, height) = (size[0] << x_shift, size[1] << y_shift);
        let mut samples = Vec::new();
        for plane in (0..1 + random.below(3)).flat_map(|_| 0..planes) {
            let (width, height) = match plane {
                1 | 2 => (size[0], size[1]),
                _ => (width, height),
            };
            let noise = 1 << random.below(7);
            let slopes = [random.below(4), random.below(4)];
            for i in 0..(width * height) as u32 {
                let (x, y) = (i % width as u32, i / width as u32);
                let sample = slopes[0] * x + slopes[1] * y + random.below(noise);
                samples.push(sample as u8);
            }
        }
        let prediction = ["none", "left", "median"][random.below(3) as usize];
        let slices = 1 + random.below(size[1].min(9) as u32);
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", name])
            .args(["-s", &format!("{width}x{height}"), "-i", "-"])
            .args(["-c:v", "utvideo", "-pred", prediction])
            .args(["-slices", &slices.to_string(), "-threads", "1", "-f", "avi"]);
        let mut child = command.arg(path).stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&samples).unwrap();
        assert!(child.wait().unwrap().success(), "{command:?}");
        let frames = decode_avi(Codec::UtVideo, &fs::read(path).unwrap());
        assert!(frames.iter().all(|frame| !frame.is_damaged()));
        (frames, samples)
    });
}

/// Makes the lengths of codes for some of the values, and the codes that belong to them.
fn random_codes(random: &mut Random, values: usize) -> (Vec<u8>, Vec<(u32, u8, u16)>) {
    let mut lengths = vec![0u8];
    let count = 1 + random.below(values as u32) as usize;
    // Some have many long codes.
    let is_steep = random.one_in(3);
    while lengths.len() < count {
        let range = match is_steep {
            true => lengths.len().min(3),
            false => lengths.len(),
        };
        let place = lengths.len() - 1 - random.below(range as u32) as usize;
        let length = lengths[place] + 1;
        if length <= 32 {
            lengths[place] = length;
            lengths.push(length);
        } else {
            lengths.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    // The others do not occur.
    lengths.resize(values, 255);
    for i in (1..values).rev() {
        lengths.swap(i, random.below(i as u32 + 1) as usize);
    }
    let mut order: Vec<_> = lengths.iter().copied().zip(0..).collect();
    order.retain(|&(length, _)| length < 255);
    order.sort_unstable();
    let mut next = 0u64;
    let mut codes = Vec::new();
    for &(length, value) in order.iter().rev() {
        let free = 32 - u32::from(length);
        codes.push(((next >> free) as u32, length, value));
        next += 1 << free;
    }
    (lengths, codes)
}

fn put_number(data: &mut Vec<u8>, number: usize) {
    data.extend((number as u32).to_le_bytes());
}

/// Writes a frame with codes. `slices` has the number of samples of each slice of each
/// plane.
fn write_codes(random: &mut Random, slices: &[Vec<usize>], long: bool, info: usize) -> Vec<u8> {
    let mut data = Vec::new();
    if long {
        put_number(&mut data, info);
    }
    for slices in slices {
        let (lengths, codes) = random_codes(random, if long { 1024 } else { 256 });
        if !long {
            data.extend(&lengths);
        }
        let mut contents = Vec::new();
        for &samples in slices {
            let mut bits = BitWriter::default();
            // Without a choice, nothing is stored.
            if codes.len() > 1 {
                for _ in 0..samples {
                    let (code, length, _) = codes[random.below(codes.len() as u32) as usize];
                    bits.put(code, length.into());
                }
                let size = bits.bytes.len().next_multiple_of(4).max(4);
                bits.bytes.resize(size, 0);
            }
            for bytes in bits.bytes.as_chunks_mut::<4>().0 {
                bytes.reverse();
            }
            contents.extend(bits.bytes);
            put_number(&mut data, contents.len());
        }
        data.extend(contents);
        if long {
            data.extend(&lengths);
        }
    }
    if !long {
        put_number(&mut data, info);
    }
    data
}

/// Writes a frame with groups of eight samples.
fn write_groups(random: &mut Random, slices: &[Vec<usize>]) -> Vec<u8> {
    let (mut groups, mut sizes) = (Vec::new(), Vec::new());
    let (mut group_sizes, mut size_sizes) = (Vec::new(), Vec::new());
    for &samples in slices.concat().iter() {
        let start = (groups.len(), sizes.len());
        let mut bits = 0u32;
        let count = samples / 8;
        for group in 0..count {
            let size = random.below(8);
            if size > 0 {
                groups.extend((0..=size).map(|_| random.below(256) as u8));
            }
            // The first group has the lowest bits.
            bits |= size << (3 * (group % 8));
            if group % 8 == 7 || group == count - 1 {
                sizes.extend(&bits.to_le_bytes()[..3]);
                bits = 0;
            }
        }
        put_number(&mut group_sizes, groups.len() - start.0);
        put_number(&mut size_sizes, sizes.len() - start.1);
    }
    let mut data = vec![1, 0, 0, 0];
    put_number(&mut data, groups.len() + sizes.len());
    data.extend(groups);
    data.extend(&sizes);
    put_number(&mut data, sizes.len());
    data.extend(group_sizes);
    data.extend(size_sizes);
    data
}

/// Variants that the encoder of FFmpeg does not have.
#[test]
#[ignore = "needs FFmpeg"]
fn random_codes_match_ffmpeg() {
    for_each_seed("utvideo.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let names = [
            "ULRG", "ULRA", "ULY0", "ULY2", "ULY4", "ULH0", "ULH2", "ULH4", "UQRG", "UQRA", "UQY0",
            "UQY2", "UMRG", "UMRA", "UMY2", "UMY4", "UMH2", "UMH4",
        ];
        let name = names[random.below(names.len() as u32) as usize];
        let fourcc = name.as_bytes().try_into().unwrap();
        let kind = Kind::new(fourcc).unwrap();
        let mut size = [0; 2].map(|_| 4 * (1 + random.below(20) as usize));
        if kind.storage == Storage::Groups {
            // FFmpeg fills rows up as it needs them itself. Whole ones are the same anywhere.
            size[0] = 128 * (1 + random.below(2) as usize);
        }
        let most = if random.one_in(10) { 256 } else { 6 };
        let slices = 1 + random.below(most) as usize;
        let mut config = vec![0; 16];
        match kind.storage {
            Storage::Codes => {
                config[8] = 4;
                config[13] = 8 * random.below(2) as u8;
                config[15] = (slices - 1) as u8;
            }
            Storage::LongCodes => config.truncate(8),
            Storage::Groups => {
                config[8] = 2;
                config[9] = (slices - 1) as u8;
            }
        }
        let setup = Setup::new(kind, &config).unwrap();
        let planes: Vec<Vec<usize>> = (0..kind.planes())
            .map(|plane| {
                let (x, y) = kind.chroma.shifts(plane);
                let rows = setup.rows(plane, size[1] >> y, slices);
                rows.iter()
                    .map(|rows| rows.len() * (size[0] >> x))
                    .collect()
            })
            .collect();
        let count = 1 + random.below(3);
        let packets: Vec<_> = (0..count)
            .map(|_| match kind.storage {
                Storage::Groups => write_groups(random, &planes),
                Storage::LongCodes => {
                    let info = (slices - 1) << 16 | (random.below(2) as usize) << 8;
                    write_codes(random, &planes, true, info)
                }
                Storage::Codes => {
                    let info = (random.below(4) as usize) << 8;
                    write_codes(random, &planes, false, info)
                }
            })
            .collect();
        let file = avi(fourcc, (size[0], size[1]), &config, &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &[]);
        (decode_avi(Codec::UtVideo, &file), expected)
    });
}
