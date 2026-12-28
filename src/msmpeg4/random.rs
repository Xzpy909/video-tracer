//! Compares videos of FFmpeg's encoders and streams with random contents with FFmpeg.

use std::cell::Cell;
use std::process::Command;

use super::{Decoder, Version};
use crate::Codec;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::idct::Block;
use crate::output::Output;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// FFmpeg cannot write version 1.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_videos_match_ffmpeg() {
    const ENCODERS: [(&str, Codec); 4] = [
        ("msmpeg4v2", Codec::MsMpeg4V2),
        ("msmpeg4", Codec::MsMpeg4V3),
        ("wmv1", Codec::Wmv1),
        ("wmv2", Codec::Wmv2),
    ];
    for_each_seed("encoded.msmpeg4.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (encoder, codec) = ENCODERS[random.below(4) as usize];
        let size = [0; 2].map(|_| 2 * (8 + random.below(100)));
        let source = ["testsrc2", "mandelbrot"][random.below(2) as usize];
        let noise = random.below(30);
        let mut command = Command::new("ffmpeg");
        command
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("{source}=size={}x{}:rate=25", size[0], size[1]))
            .args(["-vf", &format!("noise=alls={noise}:allf=t,format=yuv420p")])
            .args(["-frames:v", "12", "-g", "7", "-threads", "1"])
            .args(["-c:v", encoder]);
        match random.one_in(2) {
            true => command.args(["-q:v", &(1 + random.below(31)).to_string()]),
            false => command.args(["-b:v", ["40k", "200k", "4M"][random.below(3) as usize]]),
        };
        if encoder == "wmv2" && random.one_in(2) {
            command.args(["-flags", "+loop"]);
        }
        assert!(command.arg(path).status().unwrap().success(), "{command:?}");
        let file = std::fs::read(path).unwrap();
        (decode_avi(codec, &file), ffmpeg(path, &["-idct", "simple"]))
    });
}

// Almost all combinations of bits have a meaning in these formats, so random bits are good
// streams too. The decoder tells here where a macroblock cannot be right, and then it gets
// other bits.
thread_local! {
    /// Where the last macroblock starts.
    static START: Cell<usize> = const { Cell::new(0) };
    /// Where the picture ends.
    static END: Cell<Option<usize>> = const { Cell::new(None) };
    static IS_STRICT: Cell<bool> = const { Cell::new(false) };
}

pub fn start_macroblock(position: usize) {
    START.set(position);
}

/// Where the last macroblock starts.
pub fn last_macroblock() -> usize {
    START.get()
}

pub fn end_picture(position: usize) {
    END.set(Some(position));
}

/// FFmpeg warns about first coefficients outside of what samples can have.
pub fn check_dc(dc: i32, scale: i32) -> Result<()> {
    match is_strict() && !(0..2048).contains(&(dc * scale)) {
        true => Err(Error::Invalid("the first coefficient is wrong")),
        false => Ok(()),
    }
}

/// Very large values are too much for 16 bits, and FFmpeg does not do the same with them on all
/// computers. Only the transform of WMV2 is defined for them.
pub fn check_block(values: &Block, version: Version) -> Result<()> {
    let sum: i32 = values.iter().map(|&value| i32::from(value).abs()).sum();
    match is_strict() && version != Version::Wmv2 && sum > 2900 {
        true => Err(Error::Invalid("the coefficients are too large")),
        false => Ok(()),
    }
}

/// Whether the decoder looks for what encoders do not write.
pub fn is_strict() -> bool {
    IS_STRICT.get()
}

const VERSIONS: [(Version, Codec, [u8; 4]); 5] = [
    (Version::V1, Codec::MsMpeg4V1, *b"MPG4"),
    (Version::V2, Codec::MsMpeg4V2, *b"MP42"),
    (Version::V3, Codec::MsMpeg4V3, *b"DIV3"),
    (Version::Wmv1, Codec::Wmv1, *b"WMV1"),
    (Version::Wmv2, Codec::Wmv2, *b"WMV2"),
];

/// Writes a header up to where random bits can follow.
fn write_header(random: &mut Random, version: Version, is_key: bool, rows: u32) -> BitWriter {
    let mut bits = BitWriter::default();
    if version == Version::V1 {
        bits.put(0x100, 32);
        bits.put(random.below(32), 5);
    }
    bits.put(
        u32::from(!is_key),
        if version == Version::Wmv2 { 1 } else { 2 },
    );
    if version == Version::Wmv2 && is_key {
        bits.put(random.below(128), 7);
    }
    let most = [4, 12, 31][random.below(3) as usize];
    bits.put(1 + random.below(most), 5);
    if is_key {
        match version {
            Version::V1 => bits.put(1 + random.below(rows), 5),
            Version::Wmv2 => {}
            _ => bits.put(0x17 + random.below(rows.min(9)), 5),
        }
    }
    if is_key && version == Version::Wmv1 {
        bits.put(random.below(32), 5);
        let most = [40, 128, 2048][random.below(3) as usize];
        bits.put(random.below(most), 11);
    }
    bits
}

/// Puts random bits behind a header until a picture is complete.
fn write_picture(
    random: &mut Random,
    decoder: &mut Decoder,
    header: &BitWriter,
    is_key: bool,
) -> Vec<u8> {
    let mut bits: Vec<bool> = (0..header.len())
        .map(|i| header.bytes[i / 8] >> (7 - i % 8) & 1 != 0)
        .collect();
    let mut start = bits.len();
    for _ in 0..3000 {
        bits.resize(start, false);
        bits.extend((0..120_000).map(|_| random.below(2) != 0));
        let packed = |bits: &[bool]| -> Vec<u8> {
            let byte = |bits: &[bool]| {
                let bits = bits.iter().zip((0..8).rev());
                bits.map(|(&bit, place)| u8::from(bit) << place).sum()
            };
            bits.chunks(8).map(byte).collect()
        };
        let mut attempt = decoder.clone();
        let mut output = Output::default();
        END.set(None);
        START.set(start);
        IS_STRICT.set(true);
        let result = attempt.decode(&packed(&bits), None, &mut output);
        IS_STRICT.set(false);
        if result.is_err() {
            start = START.get().max(header.len());
            continue;
        }
        // Without an end it was only a copy of the last picture.
        let Some(end) = END.get() else {
            continue;
        };
        bits.truncate(end);
        // FFmpeg warns if there is nothing more at the end of an I picture.
        let more = match decoder.version {
            Version::V1 if is_key => 16,
            Version::V3 if is_key => 17,
            _ => 0,
        };
        bits.extend((0..more).map(|_| random.below(2) != 0));
        let packet = packed(&bits);
        decoder.decode(&packet, None, &mut output).unwrap();
        return packet;
    }
    panic!("no picture came out");
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_msmpeg4_matches_ffmpeg() {
    for_each_seed("msmpeg4.avi", |seed, path| {
        let mut random = Random::new(seed);
        let (version, codec, fourcc) = VERSIONS[random.below(5) as usize];
        let size = [0; 2].map(|_| 8 + 4 * random.below(20) as usize);
        let rows = size[1].div_ceil(16) as u32;
        let mut decoder = Decoder::new(version);
        decoder.set_size(size[0], size[1]);
        let mut config = Vec::new();
        if version == Version::Wmv2 {
            let flags = random.below(64) << 3 | (1 + random.below(rows.min(7)));
            let rate = random.below(1 << 16);
            config = (rate << 16 | flags << 7).to_be_bytes().to_vec();
            decoder.configure(&config).unwrap();
        }
        let packets: Vec<Vec<u8>> = (0..5)
            .map(|number| {
                let is_key = number == 0 || random.one_in(4);
                if version == Version::Wmv2 && !is_key && random.one_in(8) {
                    // All rows are copies, so there is no picture.
                    let mut bits = BitWriter::default();
                    bits.put(0b1001_0010, 8);
                    bits.put((1 << rows) - 1, rows);
                    return bits.bytes;
                }
                let header = write_header(&mut random, version, is_key, rows);
                write_picture(&mut random, &mut decoder, &header, is_key)
            })
            .collect();
        let file = avi(fourcc, (size[0], size[1]), &config, &packets);
        std::fs::write(path, &file).unwrap();
        (decode_avi(codec, &file), ffmpeg(path, &["-idct", "simple"]))
    });
}
