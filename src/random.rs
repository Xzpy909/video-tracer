//! Tools for tests that write streams with random contents. These reach what
//! encoders hardly ever use.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use crate::{Codec, Decoder, Frame, packets, parallel};

/// Random numbers that are the same each time.
#[derive(Clone)]
pub(crate) struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Random {
        Random(seed.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// A number from 0 to `end - 1`.
    pub fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32 % end
    }

    /// Whether something happens that does so once in `n` times.
    pub fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }

    /// A number from `-range` to `range`, mostly a small one.
    pub fn signed(&mut self, range: i32) -> i32 {
        let range = self.below(range as u32 + 1);
        self.below(2 * range + 1) as i32 - range as i32
    }
}

/// Puts bits together.
#[derive(Default)]
pub(crate) struct BitWriter {
    pub bytes: Vec<u8>,
    /// How many bits of the last byte are used, or 0 for all.
    used: u32,
}

impl BitWriter {
    pub fn put(&mut self, value: u32, count: u32) {
        assert!(
            count == 32 || value < 1 << count,
            "{value} has more than {count} bits"
        );
        for bit in (0..count).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) << (7 - self.used)) as u8;
            self.used = (self.used + 1) % 8;
        }
    }

    pub fn flag(&mut self, value: bool) {
        self.put(value.into(), 1);
    }

    /// Writes the code for a value.
    pub fn code(&mut self, codes: &[(u32, u8, u16)], value: u16) {
        let found = codes.iter().find(|code| code.2 == value && code.1 > 0);
        let &(code, length, _) = found.unwrap_or_else(|| panic!("no code for {value}"));
        self.put(code, length.into());
    }

    /// How many bits there are.
    pub fn len(&self) -> usize {
        8 * self.bytes.len() - (8 - self.used as usize) % 8
    }

    pub fn is_aligned(&self) -> bool {
        self.used == 0
    }

    /// Fills the last byte with zeros.
    pub fn align(&mut self) {
        self.used = 0;
    }

    pub fn start_code(&mut self, code: u8) {
        self.align();
        self.bytes.extend([0, 0, 1, code]);
    }
}

/// All frames of a stream. Any error is a failure.
pub(crate) fn decode(codec: Codec, stream: &[u8]) -> Vec<Frame> {
    let mut decoder = Decoder::new(codec);
    for (number, packet) in packets(codec, stream).enumerate() {
        if let Err(error) = decoder.decode(packet, None) {
            panic!("packet {number}: {error}");
        }
    }
    decoder.flush();
    std::iter::from_fn(|| decoder.next_frame()).collect()
}

/// The samples of a frame, with two bytes each if they have more than 8 bits.
pub(crate) fn raw(frame: &Frame) -> Vec<u8> {
    let mut bytes = Vec::new();
    for plane in 0..frame.plane_count() {
        let rows = frame.rows(plane).into_iter().flatten().flatten();
        bytes.extend(rows);
        let rows = frame.rows_16(plane).into_iter().flatten().flatten();
        bytes.extend(rows.flat_map(|sample| sample.to_le_bytes()));
    }
    bytes
}

/// Writes streams with random contents and compares all frames with those of
/// FFmpeg. `VIDEO_TRACER_SEED` and `VIDEO_TRACER_ROUNDS` choose which streams.
/// If `VIDEO_TRACER_SAVE` is a folder, they are stored there with the checksums of
/// their frames.
pub(crate) fn compare_with_ffmpeg(
    codec: Codec,
    extension: &str,
    options: &[&str],
    write: impl Fn(u64) -> Vec<u8> + Sync,
) {
    compare(extension, options, write, |stream| decode(codec, stream));
}

/// The same with another way to decode the streams.
pub(crate) fn compare(
    extension: &str,
    options: &[&str],
    write: impl Fn(u64) -> Vec<u8> + Sync,
    decode: impl Fn(&[u8]) -> Vec<Frame> + Sync,
) {
    for_each_seed(extension, |seed, path| {
        let stream = write(seed);
        fs::write(path, &stream).unwrap();
        let frames = decode(&stream);
        (frames, ffmpeg(path, options))
    });
}

/// Does something for every stream, and then compares the frames with what they should
/// be. The stream has to be stored at the given path.
pub(crate) fn for_each_seed(
    extension: &str,
    work: impl Fn(u64, &Path) -> (Vec<Frame>, Vec<u8>) + Sync,
) {
    let number = |name: &str, default: u64| {
        env::var(name).map_or(default, |value| value.parse().expect("a number"))
    };
    let first = number("VIDEO_TRACER_SEED", 0);
    let seeds = first..first + number("VIDEO_TRACER_ROUNDS", 300);
    let save = env::var_os("VIDEO_TRACER_SAVE").map(PathBuf::from);
    let folder = env::temp_dir().join(format!("video-tracer-{extension}-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    parallel::for_each(4, seeds.collect(), |seed| {
        let path = folder.join(format!("{seed}.{extension}"));
        let (frames, expected) = work(seed, &path);
        compare_frames(seed, &frames, &expected);
        if let Some(save) = &save {
            let name = format!("random-{seed}.{extension}");
            let checksums = frames
                .iter()
                .map(|frame| format!("{:08x}\n", crc32(&raw(frame))));
            let checksums = checksums.collect::<String>();
            fs::write(save.join(format!("{name}.crc32")), checksums).unwrap();
            fs::copy(&path, save.join(name)).unwrap();
        }
        fs::remove_file(path).unwrap();
    });
    fs::remove_dir_all(folder).unwrap();
}

fn compare_frames(seed: u64, frames: &[Frame], expected: &[u8]) {
    let mut at = 0;
    for (number, frame) in frames.iter().enumerate() {
        let ours = raw(frame);
        let theirs = expected.get(at..at + ours.len());
        let theirs = theirs.unwrap_or_else(|| panic!("seed {seed}: FFmpeg has {number} frames"));
        if let Some(difference) = ours.iter().zip(theirs).position(|(a, b)| a != b) {
            panic!(
                "seed {seed}, frame {number} ({}x{}): sample {difference} is {} instead of {}",
                frame.width(),
                frame.height(),
                ours[difference],
                theirs[difference]
            );
        }
        at += ours.len();
    }
    assert_eq!(at, expected.len(), "seed {seed}: FFmpeg has more frames");
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// Whether FFmpeg has a decoder. Older versions do not have all of them.
pub(crate) fn ffmpeg_has(decoder: &str) -> bool {
    let output = Command::new(ffmpeg_program()).arg("-decoders").output();
    let output = output.expect("FFmpeg should be installed").stdout;
    let list = String::from_utf8_lossy(&output);
    list.split_whitespace().any(|name| name == decoder)
}

/// If FFmpeg is a release that is at least this new.
pub(crate) fn ffmpeg_is(version: (u32, u32)) -> bool {
    let output = Command::new(ffmpeg_program()).arg("-version").output();
    let output = output.expect("FFmpeg should be installed").stdout;
    let text = String::from_utf8_lossy(&output);
    let mut numbers = (text.split_whitespace().nth(2).unwrap_or_default())
        .split(|letter: char| !letter.is_ascii_digit())
        .map(|number| number.parse().unwrap_or(0));
    (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0)) >= version
}

fn ffmpeg_program() -> PathBuf {
    env::var_os("TRACER_FFMPEG").map_or_else(|| "ffmpeg".into(), PathBuf::from)
}

/// Decodes a file with FFmpeg.
pub(crate) fn ffmpeg(path: &Path, options: &[&str]) -> Vec<u8> {
    ffmpeg_as(path, options, &[])
}

/// The same with options for what comes out.
pub(crate) fn ffmpeg_as(path: &Path, options: &[&str], output: &[&str]) -> Vec<u8> {
    let output = Command::new(ffmpeg_program())
        .args([
            "-v", "error", "-flags", "bitexact", "-ec", "0", "-threads", "1",
        ])
        .args(options)
        .arg("-i")
        .arg(path)
        .args(output)
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "-"])
        .output()
        .expect("FFmpeg should be installed");
    let messages = String::from_utf8_lossy(&output.stderr);
    assert!(messages.is_empty(), "{messages}");
    output.stdout
}

/// Turns pixels with 16 bits into planes with green, blue and red, each with 8 bits. The masks
/// are for red, green and blue.
pub(crate) fn split_colors(
    data: &[u8],
    pixels: usize,
    is_big: bool,
    [red, green, blue]: [u16; 3],
) -> Vec<u8> {
    let planes = data.chunks_exact(2 * pixels).flat_map(|frame| {
        [green, blue, red].into_iter().flat_map(move |mask| {
            frame.as_chunks().0.iter().map(move |&pair| {
                let pixel = match is_big {
                    true => u16::from_be_bytes(pair),
                    false => u16::from_le_bytes(pair),
                };
                let value = u32::from((pixel & mask) >> mask.trailing_zeros());
                let bits = mask.count_ones();
                ((value << 8 | value << 8 >> bits) >> bits) as u8
            })
        })
    });
    planes.collect()
}

/// A little AVI file. FFmpeg needs a container for formats without raw streams.
/// `config` comes after the usual header of the video.
pub(crate) fn avi(
    fourcc: [u8; 4],
    size: (usize, usize),
    config: &[u8],
    packets: &[Vec<u8>],
) -> Vec<u8> {
    avi_with_depth(fourcc, 24, size, config, packets)
}

/// The same with a number of bits per pixel.
pub(crate) fn avi_with_depth(
    fourcc: [u8; 4],
    bits_per_pixel: usize,
    (width, height): (usize, usize),
    config: &[u8],
    packets: &[Vec<u8>],
) -> Vec<u8> {
    fn chunk(name: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let size = (contents.len() as u32).to_le_bytes();
        let gap = &[0][..contents.len() % 2];
        [name, &size, contents, gap].concat()
    }
    let numbers = |numbers: &[usize]| -> Vec<u8> {
        let bytes = numbers.iter().map(|&number| (number as u32).to_le_bytes());
        bytes.flatten().collect()
    };
    let count = packets.len();
    let largest = packets.iter().map(Vec::len).max().unwrap_or(0);
    let main = numbers(&[
        40000, 0, 0, 0, count, 0, 1, largest, width, height, 0, 0, 0, 0,
    ]);
    let name = u32::from_le_bytes(fourcc) as usize;
    let stream = [
        [*b"vids", fourcc].concat(),
        numbers(&[0, 0, 0, 1, 25, 0, count, largest, 0, 0, 0, 0]),
    ];
    let format = numbers(&[
        40 + config.len(),
        width,
        height,
        bits_per_pixel << 16 | 1,
        name,
        0,
        0,
        0,
        0,
        0,
    ]);
    let track = [
        &b"strl"[..],
        &chunk(b"strh", &stream.concat()),
        &chunk(b"strf", &[&format, config].concat()),
    ];
    let headers = [
        &b"hdrl"[..],
        &chunk(b"avih", &main),
        &chunk(b"LIST", &track.concat()),
    ];
    let mut movie = b"movi".to_vec();
    movie.extend(packets.iter().flat_map(|packet| chunk(b"00dc", packet)));
    let file = [
        &b"AVI "[..],
        &chunk(b"LIST", &headers.concat()),
        &chunk(b"LIST", &movie),
    ];
    chunk(b"RIFF", &file.concat())
}

/// Adds an index to an AVI file, which tells which packets are key frames.
pub(crate) fn add_index(mut file: Vec<u8>, is_key: impl IntoIterator<Item = bool>) -> Vec<u8> {
    let list = file.windows(4).position(|name| name == b"movi").unwrap();
    let mut entries = Vec::new();
    let mut at = list + 4;
    for is_key in is_key {
        let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap());
        entries.extend(b"00dc");
        let flags = if is_key { 0x10 } else { 0 };
        entries.extend(
            [flags, (at - list) as u32, size]
                .map(u32::to_le_bytes)
                .concat(),
        );
        at += 8 + (size as usize).next_multiple_of(2);
    }
    assert_eq!(at, file.len());
    file.extend(b"idx1");
    file.extend((entries.len() as u32).to_le_bytes());
    file.extend(entries);
    // The flag that there is an index is 16 bytes into the main header.
    file[44] |= 0x10;
    let size = (file.len() as u32 - 8).to_le_bytes();
    file[4..8].copy_from_slice(&size);
    file
}

/// Which packets of an AVI file are key frames, or nothing if it has no index.
fn key_frames(file: &[u8]) -> impl Iterator<Item = bool> {
    let start = file.windows(4).rposition(|name| name == b"idx1");
    let entries = start.map_or(&[][..], |start| &file[start + 8..]);
    let entries = entries.as_chunks::<16>().0;
    entries.iter().map(|entry| entry[4] & 0x10 != 0)
}

/// A packet of RealVideo, which starts with a table of its slices.
pub(crate) fn real_packet(slices: &[Vec<u8>]) -> Vec<u8> {
    let mut packet = vec![slices.len() as u8 - 1];
    let mut start = 0;
    for slice in slices {
        packet.extend(1u32.to_le_bytes());
        packet.extend((start as u32).to_le_bytes());
        start += slice.len();
    }
    packet.extend(slices.concat());
    packet
}

/// Gives a decoder what is in an AVI file, and returns the frames. Any error is a
/// failure.
pub(crate) fn decode_avi(codec: Codec, file: &[u8]) -> Vec<Frame> {
    let number = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let mut decoder = Decoder::new(codec);
    let mut key_frames = key_frames(file);
    let mut frames = Vec::new();
    let mut at = 12;
    while at + 8 <= file.len() {
        let size = number(at + 4);
        let contents = &file[at + 8..at + 8 + size];
        match &file[at..at + 4] {
            // Go inside.
            b"LIST" => {
                at += 12;
                continue;
            }
            b"strf" => {
                decoder.set_bits_per_pixel((number(at + 20) >> 16) as u16);
                decoder.set_size(number(at + 12), number(at + 16));
                decoder.set_fourcc(contents[16..20].try_into().unwrap());
                // There can be a byte more to make the size even.
                let end = number(at + 8);
                if end > 40 {
                    decoder.configure(&contents[40..end]).unwrap();
                }
            }
            b"00dc" => {
                if let Some(is_key) = key_frames.next() {
                    decoder.set_key_frame(is_key);
                }
                if let Err(error) = decoder.decode(contents, None) {
                    panic!("packet {}: {error}", frames.len());
                }
                frames.extend(std::iter::from_fn(|| decoder.next_frame()));
            }
            _ => {}
        }
        at += 8 + size.next_multiple_of(2);
    }
    decoder.flush();
    frames.extend(std::iter::from_fn(|| decoder.next_frame()));
    frames
}
