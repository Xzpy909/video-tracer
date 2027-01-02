//! Compares random pictures and random coefficients with FFmpeg.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crate::Codec;
use crate::random::{BitWriter, Random, avi, compare, decode_avi, ffmpeg, for_each_seed};

use super::tables::{FIRST, SECOND, codes};
use super::{Colors, START_OF_LOW, level, tag};

/// Pictures from the encoder of FFmpeg, which are not the same as before.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_pictures_match_ffmpeg() {
    for_each_seed("encoded.cineform.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (name, bits, width_step) = [
            ("yuv422p10le", 10, 2),
            ("gbrp12le", 12, 1),
            ("gbrap12le", 12, 1),
        ][random.below(3) as usize];
        // With an odd number of samples in the smallest version, FFmpeg writes files that it
        // cannot read itself.
        let width = 64 + 32 * random.below(4) as usize;
        let height = 32 + random.below(80) as usize;
        let chroma = width / width_step;
        let planes = match name {
            "gbrap12le" => vec![width; 4],
            _ => vec![width, chroma, chroma],
        };
        let mut samples = Vec::new();
        for width in planes {
            let noise = 1 << random.below(bits + 1);
            let slopes = [random.below(30), random.below(30)];
            for i in 0..(width * height) as u32 {
                let (x, y) = (i % width as u32, i / width as u32);
                let sample = slopes[0] * x + slopes[1] * y + random.below(noise);
                samples.extend(((sample % (1 << bits)) as u16).to_le_bytes());
            }
        }
        let quality = ["film3+", "film1", "high", "medium", "low"][random.below(5) as usize];
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", name])
            .args(["-s", &format!("{width}x{height}"), "-i", "-"])
            .args(["-c:v", "cfhd", "-quality", quality, "-threads", "1"]);
        let command = command.args(["-f", "avi"]).arg(path);
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(&samples).unwrap();
        assert!(child.wait().unwrap().success(), "{command:?}");
        let frames = decode_avi(Codec::CineForm, &fs::read(path).unwrap());
        (frames, ffmpeg(path, &[]))
    });
}

fn put(data: &mut Vec<u8>, tag: i16, value: usize) {
    data.extend(tag.to_be_bytes());
    data.extend((value as u16).to_be_bytes());
}

/// Writes coefficients up to a size.
fn write_runs(
    random: &mut Random,
    data: &mut Vec<u8>,
    count: usize,
    (kind, most): (usize, u16),
    is_positive: bool,
) {
    let lengths = [FIRST, SECOND][kind];
    let codes = codes(lengths);
    let mut bits = BitWriter::default();
    // All of them, because FFmpeg keeps old ones otherwise.
    let mut left = count;
    while left > 0 {
        let index = random.below(lengths.len() as u32) as usize;
        let (run, size, _) = lengths[index];
        if run == 0 || usize::from(run) > left || size > most || size == 0 && random.one_in(2) {
            continue;
        }
        left -= usize::from(run);
        bits.put(codes[index].0, codes[index].1.into());
        if size > 0 {
            bits.flag(!is_positive && random.one_in(2));
        }
    }
    let end = lengths.iter().position(|code| code.0 == 0).unwrap();
    bits.put(codes[end].0, codes[end].1.into());
    data.extend(&bits.bytes);
    data.resize(data.len().next_multiple_of(4), 0);
}

fn write_band(
    random: &mut Random,
    data: &mut Vec<u8>,
    band: usize,
    (width, height): (usize, usize),
) {
    put(data, tag::BAND, band);
    put(data, tag::HIGH_WIDTH, width);
    put(data, tag::HIGH_HEIGHT, height);
    let count = width.next_multiple_of(8) * height;
    // Decoders take the second codes for the difference of two frames anyway.
    let kind = if band == 7 {
        1
    } else {
        random.below(2) as usize
    };
    if random.one_in(6) {
        // The lower bits, and then the higher ones.
        put(data, tag::ENCODING, 5);
        put(data, tag::QUANTIZER, 1 + random.below(3) as usize);
        for (pass, most) in [(tag::COEFFICIENTS, 255), (tag::SECOND_PASS, 1)] {
            put(data, tag::CODES, 1);
            put(data, pass, 0);
            let is_first = pass == tag::COEFFICIENTS;
            write_runs(random, data, count, (1, most), is_first);
        }
        return;
    }
    put(data, tag::ENCODING, 3);
    put(data, tag::QUANTIZER, 1 + random.below(4) as usize);
    let has_differences = width % 8 == 0 && random.one_in(5);
    let most = if has_differences {
        3
    } else {
        1 << random.below(8)
    };
    let has_peaks = random.one_in(5);
    if has_peaks {
        // The large ones are in a chunk that is skipped otherwise.
        let size = 2 * count.next_multiple_of(2);
        put(data, tag::PEAK_PLACE_LOW, 12);
        put(data, tag::PEAK_PLACE_HIGH, 0);
        put(data, tag::PEAK_LEVEL, 1 + random.below(40) as usize);
        put(data, 0x4002, size / 4);
        for _ in 0..size / 2 {
            data.extend((random.signed(900) as i16).to_le_bytes());
        }
    }
    put(data, tag::CODES, kind + 16 * usize::from(has_differences));
    put(data, tag::COEFFICIENTS, 0);
    write_runs(random, data, count, (kind, most), false);
    if has_peaks {
        put(data, 0x4001, 0);
    }
}

/// Other tags that the decoder of FFmpeg needs.
const BAND_NUMBER: i16 = 48;
const FRAME_TYPE: i16 = 19;
const FRAME_INDEX: i16 = 23;

/// Writes a packet, or two if they have two frames. `low` is the size of the smallest version
/// of Cb and Cr, or of red, green and blue.
fn write_frame(
    random: &mut Random,
    colors: Colors,
    low: (usize, usize),
    shown_height: usize,
    has_two_frames: bool,
) -> Vec<Vec<u8>> {
    let is_yuv = colors == Colors::Yuv422;
    let is_progressive = !is_yuv || random.one_in(2);
    let bit_depth = if is_yuv { 10 } else { 12 };
    let luma_width = low.0 << usize::from(is_yuv);
    let mut data = Vec::new();
    put(&mut data, tag::SAMPLE_TYPE, 2);
    put(
        &mut data,
        tag::TRANSFORM,
        if has_two_frames { 2 } else { 0 },
    );
    put(&mut data, tag::CHANNELS, colors.channels());
    put(&mut data, tag::WIDTH, 8 * luma_width);
    put(&mut data, tag::HEIGHT, 8 * low.1);
    put(&mut data, tag::SHOWN_HEIGHT, shown_height);
    put(&mut data, tag::FLAGS, is_progressive.into());
    put(&mut data, tag::PRECISION, bit_depth);
    let format = match colors {
        Colors::Yuv422 => 1,
        Colors::Raw => 2,
        Colors::Rgb => 3,
        _ => 4,
    };
    put(&mut data, tag::FORMAT, format);
    for channel in 0..colors.channels() {
        let width = if channel == 0 { luma_width } else { low.0 };
        put(&mut data, tag::CHANNEL, channel);
        put(&mut data, tag::LOW_WIDTH, width);
        put(&mut data, tag::LOW_HEIGHT, low.1);
        put(&mut data, tag::MARKER, START_OF_LOW.into());
        let noise = 1 << random.below(10);
        let base = random.below(if bit_depth == 10 { 9000 } else { 5000 });
        for _ in 0..width * low.1 {
            data.extend(((base + random.below(noise)) as u16).to_be_bytes());
        }
        data.resize(data.len().next_multiple_of(4), 0);
        for band in 1..if has_two_frames { 17 } else { 10 } {
            // The difference of two frames comes between their details.
            let number = match band {
                1..=7 => (band - 1) % 3 + 1,
                _ if has_two_frames => (band - 8) % 3 + 1,
                _ => (band - 1) % 3 + 1,
            };
            put(&mut data, BAND_NUMBER, number);
            let shift = 3 - level(band, has_two_frames);
            write_band(random, &mut data, band, (width << shift, low.1 << shift));
        }
    }
    let mut packets = vec![data];
    if has_two_frames {
        let mut data = Vec::new();
        put(&mut data, tag::SAMPLE_TYPE, 1);
        put(&mut data, FRAME_TYPE, 2);
        // FFmpeg forgets this.
        put(&mut data, tag::PRECISION, bit_depth);
        put(&mut data, FRAME_INDEX, 1);
        packets.push(data);
    }
    packets
}

/// Two frames in a packet, fields, and ways to store coefficients that the encoder of FFmpeg
/// does not have.
#[test]
#[ignore = "needs FFmpeg"]
fn random_coefficients_match_ffmpeg() {
    compare(
        "cineform.avi",
        &[],
        |seed| {
            let mut random = Random::new(seed);
            let colors = [Colors::Yuv422, Colors::Yuv422, Colors::Rgb, Colors::Rgba];
            let colors = colors[random.below(4) as usize];
            let low = (3 + random.below(4) as usize, 3 + random.below(4) as usize);
            let height = 8 * low.1 - random.below(8) as usize;
            let count = 1 + random.below(2);
            // FFmpeg expects that this stays the same.
            let has_pairs = colors == Colors::Yuv422 && random.one_in(3);
            let frames =
                (0..count).flat_map(|_| write_frame(&mut random, colors, low, height, has_pairs));
            let packets: Vec<_> = frames.collect();
            let width = low.0 << (3 + usize::from(colors == Colors::Yuv422));
            avi(*b"CFHD", (width, height), &[], &packets)
        },
        |file| decode_avi(Codec::CineForm, file),
    );
}

/// What a sensor sees. FFmpeg always gives 16 bits.
#[test]
#[ignore = "needs FFmpeg"]
fn random_raw_samples_match_ffmpeg() {
    for_each_seed("raw.cineform.avi", |seed, path| {
        let mut random = Random::new(seed);
        let low = (3 + random.below(4) as usize, 3 + random.below(4) as usize);
        let height = 8 * low.1 - random.below(8) as usize;
        let has_pairs = random.one_in(3);
        let packets: Vec<_> = (0..1 + random.below(2))
            .flat_map(|_| write_frame(&mut random, Colors::Raw, low, height, has_pairs))
            .collect();
        let file = avi(*b"CFHD", (16 * low.0, 2 * height), &[], &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &[]);
        let expected = expected.as_chunks().0.iter().flat_map(|&bytes| {
            let sample = u16::from_le_bytes(bytes) >> 4;
            sample.to_le_bytes()
        });
        (decode_avi(Codec::CineForm, &file), expected.collect())
    });
}
