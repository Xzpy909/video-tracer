//! Compares random pictures and random codes with FFmpeg.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::Codec;
use crate::random::{BitWriter, Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// Puts pixels of blue, green, red and alpha into planes as we have them.
fn unpack(packed: &[u8], (width, height): (usize, usize), planes: usize) -> Vec<u8> {
    let mut samples = Vec::with_capacity(packed.len());
    for frame in packed.chunks_exact(4 * width * height) {
        for place in &[1, 0, 2, 3][..planes] {
            samples.extend(frame[*place..].iter().step_by(4));
        }
    }
    samples
}

/// What FFmpeg calls a kind of samples, the number of bits, how much smaller chroma is,
/// and the number of planes.
type Kind = (&'static str, u32, (usize, usize), usize);

const KINDS: &[Kind] = &[
    ("yuv420p", 8, (1, 1), 3),
    ("yuv422p", 8, (1, 0), 3),
    ("bgr24", 8, (0, 0), 3),
    ("bgra", 8, (0, 0), 4),
    ("yuv444p", 8, (0, 0), 3),
    ("yuv440p", 8, (0, 1), 3),
    ("yuv411p", 8, (2, 0), 3),
    ("yuv410p", 8, (2, 2), 3),
    ("gbrp", 8, (0, 0), 3),
    ("gbrap", 8, (0, 0), 4),
    ("gray", 8, (0, 0), 1),
    ("yuva420p", 8, (1, 1), 4),
    ("yuv420p9le", 9, (1, 1), 3),
    ("gbrp9le", 9, (0, 0), 3),
    ("yuv422p10le", 10, (1, 0), 3),
    ("yuva444p10le", 10, (0, 0), 4),
    ("gbrp12le", 12, (0, 0), 3),
    ("yuv420p14le", 14, (1, 1), 3),
    ("yuv422p16le", 16, (1, 0), 3),
    ("yuva420p16le", 16, (1, 1), 4),
    ("gray16le", 16, (0, 0), 1),
];

/// FFmpeg encodes noise and slopes, which have to come back as they were.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_pictures_come_back() {
    for_each_seed("encoded.huffyuv.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (name, bits, (x_shift, y_shift), planes) =
            KINDS[random.below(KINDS.len() as u32) as usize];
        let width = 4 * (1 + random.below(20) as usize);
        // Interlaced videos are higher, unless the header says so.
        let highest = if random.one_in(3) { 90 } else { 20 };
        let height = 4 * (1 + random.below(highest) as usize);
        let size = (width, height);
        let count = 1 + random.below(3);
        let mut samples = Vec::new();
        for plane in (0..count).flat_map(|_| 0..planes) {
            let is_chroma = plane == 1 || plane == 2;
            let (width, height) = match is_chroma {
                true => (width >> x_shift, height >> y_shift),
                false => size,
            };
            let noise = 1 << random.below(bits + 1);
            let slopes = [random.below(4), random.below(4)];
            for i in 0..(width * height) as u32 {
                let (x, y) = (i % width as u32, i / width as u32);
                let sample = slopes[0] * x + slopes[1] * y + random.below(noise);
                let sample = (sample & ((1 << bits) - 1)) as u16;
                samples.extend(&sample.to_le_bytes()[..if bits > 8 { 2 } else { 1 }]);
            }
        }
        let is_packed = name.starts_with("bgr");
        let expected = match name {
            "bgra" => unpack(&samples, size, 4),
            "bgr24" => {
                let pixels = samples
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 0]);
                unpack(&pixels.collect::<Vec<_>>(), size, 3)
            }
            _ => samples.clone(),
        };
        let has_old_format = matches!(name, "yuv422p" | "bgr24" | "bgra") && random.one_in(2);
        let predictions = if is_packed { 2 } else { 3 };
        let prediction = ["left", "plane", "median"][random.below(predictions) as usize];
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", name])
            .args(["-s", &format!("{width}x{height}"), "-i", "-"])
            .args(["-c:v", if has_old_format { "huffyuv" } else { "ffvhuff" }])
            .args(["-pred", prediction, "-threads", "1", "-f", "avi"]);
        if name == "bgr24" {
            command.args(["-pix_fmt", "rgb24"]);
        }
        if random.one_in(2) {
            command.args(["-flags", "+ilme"]);
        }
        if !has_old_format && random.one_in(2) {
            command.args(["-context", "1"]);
        }
        let mut child = command.arg(path).stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&samples).unwrap();
        assert!(child.wait().unwrap().success(), "{command:?}");
        let frames = decode_avi(Codec::HuffYuv, &fs::read(path).unwrap());
        assert!(frames.iter().all(|frame| !frame.is_damaged()));
        (frames, expected)
    });
}

/// Writes the lengths of codes that leave nothing out.
fn write_lengths(random: &mut Random, bits: &mut BitWriter, values: usize) {
    let mut lengths = vec![0u8];
    // Some have many long codes.
    let is_steep = random.one_in(3);
    while lengths.len() < values {
        let range = match is_steep {
            true => lengths.len().min(3),
            false => lengths.len(),
        };
        let place = lengths.len() - 1 - random.below(range as u32) as usize;
        let length = lengths[place] + 1;
        if length < 25 {
            lengths[place] = length;
            lengths.push(length);
        } else {
            lengths.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    for i in (1..values).rev() {
        lengths.swap(i, random.below(i as u32 + 1) as usize);
    }
    if random.one_in(2) {
        lengths.sort_unstable();
    }
    for run in lengths.chunk_by(|a, b| a == b) {
        for run in run.chunks(255) {
            if run.len() < 8 {
                bits.put(run.len() as u32, 3);
                bits.put(run[0].into(), 5);
            } else {
                bits.put(run[0].into(), 8);
                bits.put(run.len() as u32, 8);
            }
        }
    }
}

/// Codes and headers that the encoder of FFmpeg does not write.
#[test]
#[ignore = "needs FFmpeg"]
fn random_codes_match_ffmpeg() {
    for_each_seed("huffyuv.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let width = 4 * (1 + random.below(20) as usize);
        let highest = if random.one_in(3) { 180 } else { 40 };
        let mut height = 2 * (1 + random.below(highest) as usize);
        let mut config = Vec::new();
        let mut bits_per_pixel = [16, 24, 32][random.below(3) as usize];
        let mut own_codes = None;
        let mut planes = match bits_per_pixel {
            32 => 4,
            _ => 3,
        };
        let version = random.below(4);
        if version == 3 {
            // FFmpeg leaves out the last row of chroma if it is not a whole one.
            height *= 2;
        }
        match version {
            0 | 1 => {
                let kinds = if bits_per_pixel == 16 { 5 } else { 4 };
                bits_per_pixel += random.below(kinds) as usize;
                if version == 1 && bits_per_pixel % 8 > 0 {
                    config = vec![1; 4 + random.below(5) as usize];
                }
            }
            _ => {
                let mut method = random.below(3);
                let mut depth = bits_per_pixel as u32;
                let mut flags = random.below(3) << 4;
                let mut values = 256;
                let mut tables = 3;
                if version == 2 {
                    if bits_per_pixel == 16 && random.one_in(2) {
                        depth = 12;
                    }
                    if bits_per_pixel > 16 {
                        method = random.below(2) | random.below(2) << 6;
                    }
                } else {
                    let (name, bits, (x, y), count) =
                        KINDS[4 + random.below(KINDS.len() as u32 - 4) as usize];
                    depth = (bits - 1) << 4 | (x | y << 2) as u32;
                    flags |= match (count, name.starts_with("gbr")) {
                        (1, _) => 0,
                        (_, false) => 1,
                        (_, true) => 2,
                    };
                    flags |= u32::from(count == 4) << 2;
                    values = 1 << bits.min(14);
                    (planes, tables) = (count, count);
                }
                if random.one_in(3) {
                    flags |= 0x40;
                    own_codes = Some((tables, values));
                }
                config = [method, depth, flags, version - 2]
                    .map(|n| n as u8)
                    .to_vec();
                let mut bits = BitWriter::default();
                for _ in 0..tables {
                    write_lengths(random, &mut bits, values);
                }
                config.extend(bits.bytes);
            }
        }
        let size = (width, height);
        let count = 1 + random.below(3);
        let packets: Vec<Vec<u8>> = (0..count)
            .map(|_| {
                let mut bits = BitWriter::default();
                if let Some((tables, values)) = own_codes {
                    for _ in 0..tables {
                        write_lengths(random, &mut bits, values);
                    }
                }
                let mut data = bits.bytes;
                // Even the longest codes fit in.
                let size = data.len() + width * height * planes * 4 + 16;
                data.resize_with(size.next_multiple_of(4), || random.below(256) as u8);
                data.as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|b| b.reverse());
                data
            })
            .collect();
        let name = match own_codes {
            Some(_) => *b"FFVH",
            None => *b"HFYU",
        };
        let file = avi_with_depth(name, bits_per_pixel, size, &config, &packets);
        fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::HuffYuv, &file);
        let mut expected = ffmpeg(path, &[]);
        if bits_per_pixel >= 24 && version < 3 {
            expected = unpack(&expected, size, planes);
        }
        (frames, expected)
    });
}

/// Pictures of HuffYUV MT with several slices.
#[test]
#[ignore = "needs FFmpeg"]
fn random_slices_match_ffmpeg() {
    for_each_seed("slices.huffyuv.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let count = 1 + random.below(6) as usize;
        let most = if random.one_in(3) { 100 } else { 20 };
        let rows = 1 + random.below(most) as usize;
        let size @ (width, _) = (4 * (1 + random.below(20) as usize), count * rows);
        let depth = [16, 24, 32][random.below(3) as usize];
        // FFmpeg puts all slices at the top of the picture if the prediction is a median.
        let mut method = random.below(2);
        if depth > 16 {
            method |= random.below(2) << 6;
        }
        let mut config = vec![method as u8, depth as u8, (random.below(3) << 4) as u8, 0];
        let mut bits = BitWriter::default();
        (0..3).for_each(|_| write_lengths(random, &mut bits, 256));
        config.extend(bits.bytes);
        let mut packet = |_| {
            let (mut data, mut list) = (Vec::new(), Vec::new());
            for _ in 0..count {
                // Even the longest codes fit in.
                let size = (width * rows * 4 * 4 + 16) as u32;
                list.extend([data.len() as u32, size]);
                data.extend((0..size).map(|_| random.below(256) as u8));
            }
            list.extend([0, count as u32, rows as u32, data.len() as u32]);
            data.extend(list.iter().flat_map(|word| word.to_le_bytes()));
            data
        };
        let packets: Vec<_> = (0..2).map(&mut packet).collect();
        let file = avi_with_depth(*b"HYMT", depth, size, &config, &packets);
        fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::HuffYuvMt, &file);
        // With vector instructions, FFmpeg writes too much at the end of a row, which is in the
        // next slice.
        let mut expected = ffmpeg(path, &["-cpuflags", "0"]);
        if depth > 16 {
            expected = unpack(&expected, size, depth / 8);
        }
        (frames, expected)
    });
}
