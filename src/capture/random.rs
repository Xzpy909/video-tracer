//! Writes pictures with random contents.

use super::{asus, imm4, mimic, prosumer};
use crate::Codec;
use crate::mpeg4::macroblocks::split;
use crate::mpeg4::tables::{
    COEFFICIENTS_INTER, ESCAPE, INTRA, PATTERNS_I, PATTERNS_LUMA, PATTERNS_P, QUANT, event,
};
use crate::old::{SmallBits, lzo};
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

type Size = (usize, usize);

fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

/// Compares a video in an AVI file. Sides are a multiple of `multiple`.
fn compare_video(
    codec: Codec,
    name: &str,
    fourcc: [u8; 4],
    multiple: usize,
    write: impl Fn(&mut Random, Size) -> (Vec<u8>, Vec<Vec<u8>>) + Sync,
) {
    let write = |seed: u64| {
        let random = &mut Random::new(seed);
        let most = (100 / multiple) as u32;
        let size = [(); 2].map(|()| multiple * (1 + random.below(most) as usize));
        let size = match codec {
            Codec::Mimic => [(160, 120), (320, 240)][usize::from(random.one_in(8))],
            // FFmpeg wants this many samples for a macroblock.
            Codec::NuppelVideo => (size[0] + 16, size[1] + 16),
            _ => size.into(),
        };
        let (config, packets) = write(random, size);
        avi(fourcc, size, &config, &packets)
    };
    // With AVX, FFmpeg limits large values in the transform to 16 bits, which the C code does not.
    let options = ["-cpuflags", "0", "-c:v", name, "-idct", "simple"];
    let decode = |file: &[u8]| decode_avi(codec, file);
    // Tests at the same time need different names.
    let name = if fourcc == *b"RJPG" { "rjpg" } else { name };
    compare(&format!("{name}.avi"), &options, write, decode);
}

/// For formats where any data has a meaning. `packet_size` gives its size.
fn compare_simple(
    codec: Codec,
    name: &str,
    fourcc: [u8; 4],
    multiple: usize,
    packet_size: impl Fn(&mut Random, Size) -> usize + Sync,
) {
    compare_video(codec, name, fourcc, multiple, |random, size| {
        let packets = (0..1 + random.below(3)).map(|_| {
            let count = packet_size(random, size);
            bytes(random, count)
        });
        (Vec::new(), packets.collect())
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vcr1_matches_ffmpeg() {
    compare_simple(Codec::AtiVcr1, "vcr1", *b"VCR1", 8, |_, (w, h)| {
        32 + h + w * h * 5 / 8
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_aura1_matches_ffmpeg() {
    compare_simple(Codec::Aura1, "aura", *b"AURA", 4, |_, (w, h)| {
        48 + h * w / 4 * 3
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_aura2_matches_ffmpeg() {
    compare_simple(Codec::Aura2, "aura2", *b"AUR2", 4, |_, (w, h)| 48 + w * h);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_creative_yuv_matches_ffmpeg() {
    compare_simple(Codec::CreativeYuv, "cyuv", *b"CYUV", 4, |_, (w, h)| {
        48 + h * w / 4 * 3
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_accupak_matches_ffmpeg() {
    compare_simple(Codec::AccuPak, "cljr", *b"CLJR", 4, |_, (w, h)| w * h);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_video_xl_matches_ffmpeg() {
    compare_simple(Codec::VideoXl, "xl", *b"VIXL", 4, |_, (w, h)| w * h);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_winnov_matches_ffmpeg() {
    compare_video(
        Codec::Winnov,
        "wnv1",
        *b"WNV1",
        2,
        |random, (width, height)| {
            let packet = |_| {
                let mut data = bytes(random, 8 + width * height * 9 / 4 + 8);
                data[2] = (4 + random.below(4) as u8) << 4;
                data
            };
            (Vec::new(), (0..2).map(packet).collect())
        },
    );
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_prosumer_matches_ffmpeg() {
    let codes: Vec<(u32, u32, u16)> = {
        let codes = prosumer::codes();
        let used = codes
            .iter()
            .enumerate()
            .filter(|(at, (_, count))| *count > 0 && at.is_multiple_of(1 << (12 - count)));
        used.map(|(at, &(value, count))| (at as u32 >> (12 - count), count.into(), value))
            .collect()
    };
    compare_video(
        Codec::ProSumer,
        "prosumer",
        *b"BT20",
        2,
        |random, (width, height)| {
            let size = width.next_multiple_of(8) / 2 * 3 * height;
            let short = random.one_in(2);
            let mut packet = |_| {
                let mut bits = BitWriter::default();
                let mut count = 0;
                while count + 4 < size {
                    if random.one_in(20) {
                        // A value without a code.
                        bits.put(0, 8);
                        bits.put(0x1234, 16);
                        count += 2;
                        continue;
                    }
                    let most = if short { 50 } else { codes.len() };
                    let (code, length, value) = codes[random.below(most as u32) as usize];
                    let bytes = match value.to_le_bytes() {
                        [zeros, 0x80] => 4 * usize::from(zeros),
                        _ => 2,
                    };
                    // Near the end, FFmpeg loses values that it reads together.
                    if count + bytes + 4 > size {
                        break;
                    }
                    bits.put(code, length);
                    count += bytes;
                }
                // The rest is 0.
                while count < size {
                    bits.put(6, 4);
                    count += 4;
                }
                bits.align();
                let size = bits.bytes.len().next_multiple_of(4);
                bits.bytes.resize(size, 0);
                [vec![0; 32], super::swap(&bits.bytes)].concat()
            };
            (Vec::new(), (0..2).map(&mut packet).collect())
        },
    );
}

/// How often there are coefficients, and how large they are.
fn write_asus_1(random: &mut Random, bits: &mut BitWriter, rare: u32) {
    bits.put(random.below(256), 8);
    for group in 0..11 {
        if group == 10 || random.one_in(rare) {
            let (code, length) = asus::GROUPS_1[16];
            bits.put(code, length);
            return;
        }
        let coded = random.below(16);
        let (code, length) = asus::GROUPS_1[coded as usize];
        bits.put(code, length);
        for _ in 0..coded.count_ones() {
            let value = random.below(7);
            let (code, length) = asus::VALUES_1[value as usize];
            bits.put(code, length);
            if value == 3 {
                bits.put(random.signed(20) as u32 & 255, 8);
            }
        }
    }
}

fn write_asus_2(random: &mut Random, bits: &mut SmallBits) {
    let count = random.below(16);
    bits.put(count, 4);
    bits.put(random.below(256), 8);
    for group in 0..=count {
        let most = if group == 0 { 8 } else { 16 };
        let coded = random.below(most);
        let (code, length) = match group {
            0 => asus::FIRST_GROUPS_2[coded as usize],
            _ => asus::GROUPS_2[coded as usize],
        };
        bits.put(code, length);
        for _ in 0..coded.count_ones() {
            let value = (31 + random.signed(8)) as usize;
            let (code, length) = asus::VALUES_2[value];
            bits.put(code, length);
            if value == 31 {
                bits.put(random.signed(40) as u32 & 255, 8);
            }
        }
    }
}

fn blocks((width, height): Size) -> usize {
    6 * width.div_ceil(16) * height.div_ceil(16)
}

fn asus_config(random: &mut Random) -> Vec<u8> {
    vec![1 + random.below(40) as u8, 0, 0, 0, b'A', b'S', b'U', b'S']
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_asus_v1_matches_ffmpeg() {
    compare_video(Codec::AsusV1, "asv1", *b"ASV1", 1, |random, size| {
        let config = asus_config(random);
        let mut packet = |_| {
            let mut bits = BitWriter::default();
            let rare = 2 + random.below(10);
            (0..blocks(size)).for_each(|_| write_asus_1(random, &mut bits, rare));
            bits.align();
            let size = bits.bytes.len().next_multiple_of(4) + 4;
            bits.bytes.resize(size, 0);
            super::swap(&bits.bytes)
        };
        (config, (0..2).map(&mut packet).collect())
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_asus_v2_matches_ffmpeg() {
    compare_video(Codec::AsusV2, "asv2", *b"ASV2", 1, |random, size| {
        let config = asus_config(random);
        let mut packet = |_| {
            let mut bits = SmallBits::default();
            (0..blocks(size)).for_each(|_| write_asus_2(random, &mut bits));
            bits.align(32);
            bits.bytes
        };
        (config, (0..2).map(&mut packet).collect())
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_cpia_matches_ffmpeg() {
    compare_video(
        Codec::Cpia,
        "cpia",
        *b"CPIA",
        2,
        |random, (width, height)| {
            let mut packet = |number: usize| {
                let is_compressed = number > 0 && !random.one_in(4);
                let mut out = vec![0; 64];
                (out[0], out[1], out[28]) = (0x19, 0x68, is_compressed.into());
                for y in 0..height {
                    let mut row = Vec::new();
                    let mut x = 0;
                    while x < width {
                        if is_compressed && random.one_in(2) {
                            let most = ((width - x) / 2).min(63) as u32;
                            let count = 2 * (random.below(most + 1) as usize);
                            row.push((count << 1 | 1) as u8);
                            x += count;
                            continue;
                        }
                        let mut luma = || {
                            let value = random.below(256) as u8;
                            if is_compressed { value & 0xfe } else { value }
                        };
                        if y % 2 == 1 {
                            row.push(luma());
                            x += 1;
                        } else {
                            let first = luma();
                            row.push(first);
                            row.extend(bytes(random, 3));
                            x += 2;
                        }
                    }
                    row.push(0xfd);
                    out.extend((row.len() as u16).to_le_bytes());
                    out.extend(row);
                }
                // FFmpeg does not take less than this.
                out.resize(out.len().max(64 + 3 * height), 0);
                out
            };
            (Vec::new(), (0..4).map(&mut packet).collect())
        },
    );
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mimic_matches_ffmpeg() {
    let codes: Vec<(u32, u8, u16)> = mimic::codes().collect();
    compare_video(
        Codec::Mimic,
        "mimic",
        *b"LM20",
        1,
        |random, (width, height)| {
            let block = |random: &mut Random, bits: &mut BitWriter, count: usize| {
                bits.put(random.below(256), 8);
                let mut at = 1;
                while at < count {
                    // Mostly short codes.
                    let most = [12, 40, codes.len() as u32][random.below(3) as usize];
                    let (code, length, value) = codes[random.below(most) as usize];
                    let zeros = usize::from(value & 15);
                    if value != 0 && at + zeros >= 64 {
                        continue;
                    }
                    bits.put(code, length.into());
                    if value == 0 {
                        return;
                    }
                    let size = u32::from(value >> 4);
                    bits.put(random.below(1 << size), size);
                    at += zeros + 1;
                }
            };
            let (quality, count) = (random.below(10001) as u16, 1 + random.below(64) as usize);
            let mut packets = Vec::new();
            let mut known = 0;
            for number in 0..1 + random.below(20) {
                let is_key = number == 0 || random.one_in(10);
                let mut bits = BitWriter::default();
                for plane in 0..3 {
                    let shift = plane.min(1) + 3;
                    for _ in 0..(height.div_ceil(1 << shift)) * (width >> shift) {
                        if is_key {
                            block(random, &mut bits, count);
                            continue;
                        }
                        let is_new = random.one_in(3);
                        bits.flag(is_new == (plane > 0));
                        if !is_new {
                            continue;
                        }
                        if plane == 0 {
                            let is_old = random.one_in(2);
                            bits.flag(is_old);
                            if is_old {
                                bits.put(1 + random.below(known), 4);
                                continue;
                            }
                        }
                        block(random, &mut bits, count);
                    }
                }
                bits.align();
                let size = bits.bytes.len().next_multiple_of(4) + 4;
                bits.bytes.resize(size, 0);
                let mut out = vec![0, 1];
                for value in [quality, width as u16, height as u16, 0, 0] {
                    out.extend(value.to_le_bytes());
                }
                out.extend(u32::from(!is_key).to_le_bytes());
                out.extend([count as u8, 0, 0, 0]);
                out.extend(super::swap(&bits.bytes));
                packets.push(out);
                known = (known + 1).min(15);
            }
            (Vec::new(), packets)
        },
    );
}

/// A block of RTJPEG.
fn write_rtjpeg(random: &mut Random, bits: &mut BitWriter) {
    if random.one_in(4) {
        bits.put(255, 8);
        return;
    }
    let count = random.below(64);
    bits.put(random.below(255), 8);
    bits.put(count, 6);
    let mut left = count;
    for size in [2, 4, 8] {
        while !bits.len().is_multiple_of(size as usize) {
            bits.flag(false);
        }
        while left > 0 {
            if size < 8 && random.one_in(8 * size) {
                // The others have more bits.
                bits.put(1 << (size - 1), size);
                break;
            }
            let range = if size == 8 { 20 } else { (1 << (size - 1)) - 1 };
            bits.put(random.signed(range) as u32 & ((1 << size) - 1), size);
            left -= 1;
        }
    }
}

/// Data of LZO that has everything as it is.
fn store(data: &[u8]) -> Vec<u8> {
    let rest = data.len() - 3 - 16;
    let mut out = vec![0];
    out.extend(vec![0; rest / 255]);
    out.push((rest % 255 + 1) as u8);
    [&out[..], data, &[17, 0, 0]].concat()
}

/// Gives the weights and the packets. Programs like MythTV put a second header into each packet.
fn write_nuppel_video(
    random: &mut Random,
    (width, height): Size,
    has_headers: bool,
) -> (Vec<u8>, Vec<Vec<u8>>) {
    let weights = |random: &mut Random| -> Vec<u8> {
        let weights = (0..128).flat_map(|_| (1 + random.below(60)).to_le_bytes());
        weights.collect()
    };
    let (width, height) = (width.next_multiple_of(2), height.next_multiple_of(2));
    let size = width * height * 3 / 2;
    let config = weights(random);
    let mut packets = Vec::new();
    for number in 0..1 + random.below(6) {
        if random.one_in(5) && !has_headers {
            packets.push([&b"DR\0\0\0\0\0\0\0\0\0\0"[..], &weights(random)].concat());
        }
        let kind = b"1111220333NL"[random.below(if number == 0 { 10 } else { 12 }) as usize];
        let is_key = number == 0 || random.one_in(3);
        let mut contents = Vec::new();
        if has_headers {
            contents = vec![b'V', 0, 0, 0, 12, 0];
            contents.extend((width as u16).to_le_bytes());
            contents.extend((height as u16).to_le_bytes());
            contents.extend([1 + random.below(255) as u8, 0]);
        }
        match kind {
            b'1' | b'2' => {
                let mut bits = BitWriter::default();
                (0..6 * (width / 16) * (height / 16)).for_each(|_| write_rtjpeg(random, &mut bits));
                contents.extend(bits.bytes);
                // FFmpeg does not take less than this.
                contents.resize(contents.len().max(size / 4 + 20), 0);
            }
            b'0' => contents.extend(bytes(random, size)),
            _ => {}
        }
        let contents = match kind {
            b'2' => store(&contents),
            b'3' if !has_headers => lzo(random, size),
            b'3' => store(&[contents, bytes(random, size)].concat()),
            _ => contents,
        };
        let mut packet = vec![b'V', kind, u8::from(!is_key), 0];
        packet.extend([0; 8]);
        packet.extend(contents);
        packets.push(packet);
    }
    (config, packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_nuppel_video_matches_ffmpeg() {
    compare_video(Codec::NuppelVideo, "nuv", *b"NUV1", 1, |random, size| {
        write_nuppel_video(random, size, false)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_nuppel_video_with_headers_matches_ffmpeg() {
    compare_video(Codec::NuppelVideo, "nuv", *b"RJPG", 1, |random, size| {
        write_nuppel_video(random, size, true)
    });
}

/// Writes the coefficients of a block from `at` on.
fn write_imm4_block(random: &mut Random, bits: &mut BitWriter, mut at: usize) {
    loop {
        let code = COEFFICIENTS_INTER[random.below(103) as usize].2;
        let (is_last, run, _) = split(code);
        if code == ESCAPE {
            let is_last = random.one_in(3);
            let run = random.below(10) as usize;
            bits.code(&COEFFICIENTS_INTER, code);
            bits.flag(is_last);
            bits.put(run as u32, 6);
            bits.put(random.signed(50) as u32 & 255, 8);
            at += run + 1;
            if is_last || at >= 64 {
                return;
            }
            continue;
        }
        if at + run >= 64 && !random.one_in(10) {
            bits.code(&COEFFICIENTS_INTER, event(true, 0, 1));
            bits.flag(false);
            return;
        }
        bits.code(&COEFFICIENTS_INTER, code);
        bits.put(random.below(2), 1);
        at += run + 1;
        if is_last || at >= 64 {
            return;
        }
    }
}

fn write_imm4_macroblock(random: &mut Random, bits: &mut BitWriter, is_key: bool) {
    let chroma = random.below(4) as u16;
    let luma = random.below(16) as u16;
    let mut is_intra = is_key;
    if is_key {
        let quant = [0, QUANT][random.below(2) as usize];
        bits.code(&PATTERNS_I, INTRA | quant | chroma);
    } else {
        let is_skipped = random.one_in(3);
        bits.flag(is_skipped);
        if is_skipped {
            return;
        }
        is_intra = random.one_in(3);
        bits.code(&PATTERNS_P, if is_intra { INTRA } else { 0 } | chroma);
    }
    if is_intra {
        bits.put(random.below(2), 1);
        bits.code(&PATTERNS_LUMA, luma);
    } else {
        bits.code(&PATTERNS_LUMA, luma ^ 15);
        bits.put(random.below(4), 2);
    }
    for index in 0..6 {
        if is_intra {
            let mean = if random.one_in(10) {
                255
            } else {
                random.below(256)
            };
            bits.put(mean, 8);
        }
        if (luma << 2 | chroma) >> (5 - index) & 1 != 0 {
            write_imm4_block(random, bits, is_intra.into());
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_imm4_matches_ffmpeg() {
    compare_video(Codec::Imm4, "imm4", *b"IMM4", 1, |random, size| {
        let version = random.below(3);
        // The packets can have a size, but FFmpeg would change the size of all frames.
        let count = 1 + random.below(4);
        let packets = (0..count).map(|number| {
            let is_key = number == 0 || random.one_in(4);
            let mut bits = BitWriter::default();
            (0..8).for_each(|_| bits.put(random.below(256), 8));
            bits.put(2 + random.below(254), 32);
            (0..12).for_each(|_| bits.put(random.below(256), 8));
            bits.put(if is_key { imm4::KEY } else { imm4::INTER }, 32);
            bits.put(version, 16);
            let most = if version == 0 { 3 } else { 20 };
            bits.put(random.below(most), 16);
            for _ in 0..blocks(size) / 6 {
                write_imm4_macroblock(random, &mut bits, is_key);
            }
            bits.align();
            let size = bits.bytes.len().next_multiple_of(4) + 8;
            bits.bytes.resize(size, 0);
            super::swap(&bits.bytes)
        });
        (Vec::new(), packets.collect())
    });
}
