//! Random videos with all codes, whose frames are compared with those of FFmpeg.

use std::fs;

use super::tables::{CODED, HQ_COEFFICIENTS, HQX_COEFFICIENTS, SIZES};
use super::{hq, hqx, list_codes, planes};
use crate::codec::Codec;
use crate::picture::ChromaFormat;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed, raw};

type Codes = Vec<(u32, u8, u16)>;

/// Leaves out the code that is not valid.
fn valid_codes(codes: &[(u8, super::Codes)]) -> Codes {
    let mut codes = list_codes(codes);
    codes.retain(|code| code.2 != 0x7f);
    codes
}

fn pick(random: &mut Random, codes: &Codes) -> (u32, u8, u16) {
    codes[random.below(codes.len() as u32) as usize]
}

/// Writes coefficients until the block ends. `density` tells how many there are.
fn write_coefficients(
    bits: &mut BitWriter,
    random: &mut Random,
    codes: &Codes,
    last: usize,
    density: u32,
) {
    let mut at = 0;
    while at < last {
        let code = match random.one_in(density) {
            true => *codes.iter().find(|code| code.2 == 64).unwrap(),
            // Most codes that are picked should be short ones.
            false => (0..4)
                .map(|_| pick(random, codes))
                .min_by_key(|code| code.1)
                .unwrap(),
        };
        bits.put(code.0, code.1.into());
        at += usize::from(code.2 & 0x7f) + 1;
    }
}

/// Writes which blocks of a macroblock have something in them, if the video tells this.
fn write_coded(bits: &mut BitWriter, random: &mut Random, has_alpha: bool) -> u16 {
    if !has_alpha {
        return 15;
    }
    let (code, length, coded) = CODED[random.below(16) as usize];
    bits.put(code, length.into());
    coded
}

/// Puts the places of the slices after the header, and then the slices themselves. Each place has
/// `size` bytes.
fn join(mut header: Vec<u8>, slices: Vec<Vec<u8>>, size: usize) -> Vec<u8> {
    let mut at = header.len() + size * (slices.len() + 1);
    let mut places = vec![at];
    for slice in &slices {
        at += slice.len();
        places.push(at);
    }
    for place in places {
        header.extend(&(place as u32).to_be_bytes()[4 - size..]);
    }
    [header, slices.concat()].concat()
}

fn write_hq_block(bits: &mut BitWriter, random: &mut Random, codes: &Codes, has_alpha: bool) {
    let first = random.below(512);
    let quantizer = random.below(4);
    match has_alpha {
        true => {
            bits.put(quantizer, 2);
            bits.put(first, 9);
        }
        false => {
            bits.put(first, 9);
            bits.put(quantizer, 2);
        }
    }
    let density = 2 + random.below(12);
    write_coefficients(bits, random, codes, 64, density);
}

/// Writes a slice with this many macroblocks.
fn write_hq_slice(random: &mut Random, codes: &Codes, count: usize, has_alpha: bool) -> Vec<u8> {
    let mut bits = BitWriter::default();
    for _ in 0..count {
        let coded = write_coded(&mut bits, random, has_alpha);
        if coded == 0 {
            continue;
        }
        if !has_alpha {
            bits.put(random.below(16), 4);
        }
        bits.flag(random.one_in(2));
        let planes = planes(ChromaFormat::Yuv422, has_alpha);
        super::for_each_block(planes, coded, |_, _, is_coded| {
            if is_coded {
                write_hq_block(&mut bits, random, codes, has_alpha);
            }
            Ok(())
        })
        .unwrap();
    }
    // FFmpeg wants something in every slice.
    bits.bytes.resize(bits.bytes.len() + 1, 0);
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_hq_matches_ffmpeg() {
    let codes = valid_codes(HQ_COEFFICIENTS);
    for_each_seed("cuvc.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let small = [0, 10, 11, 13, 14, 15, 16];
        let number = match random.one_in(20) {
            true => random.below(SIZES.len() as u32) as usize,
            false => small[random.below(small.len() as u32) as usize],
        };
        let size = &SIZES[number];
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let places = hq::places(size);
                let slices = places.iter();
                let slices =
                    slices.map(|places| write_hq_slice(random, &codes, places.len(), false));
                join([b"UVC", &[number as u8][..]].concat(), slices.collect(), 3)
            })
            .collect();
        let file = avi(*b"CUVC", (size.width, size.height), &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::CanopusHq, &file), ffmpeg(path, &[]))
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_hqa_matches_ffmpeg() {
    let codes = valid_codes(HQ_COEFFICIENTS);
    for_each_seed("hqa.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(200) as usize);
        let size = (size[0].next_multiple_of(2), size[1]);
        let macroblocks = (size.0.div_ceil(16), size.1.div_ceil(16));
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let mut header = b"HQA1".to_vec();
                header.extend(
                    [size.0, size.1]
                        .map(|size| (size as u16).to_be_bytes())
                        .concat(),
                );
                header.extend([random.below(16) as u8, 0, 0, 0]);
                let slices = (0..8).map(|slice| {
                    let count = hq::places_with_alpha(slice, macroblocks).len();
                    write_hq_slice(random, &codes, count, true)
                });
                let slices = slices.collect();
                join(header, slices, 4)
            })
            .collect();
        let file = avi(*b"CUVC", size, &[], &packets);
        fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::CanopusHq, &file);
        // FFmpeg has another value where there is nothing.
        let mut expected = ffmpeg(path, &["-c:v", "hq_hqa"]);
        let ours = frames.iter().flat_map(raw);
        for (expected, ours) in expected.iter_mut().zip(ours) {
            if (*expected, ours) == (64, 0) {
                *expected = 0;
            }
        }
        (frames, expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_hqx_matches_ffmpeg() {
    let codes = HQX_COEFFICIENTS.map(valid_codes);
    let differences = [9, 10, 11].map(hqx::difference_codes);
    for_each_seed("chqx.avi", |seed, path| {
        let random = &mut Random::new(seed);
        // Now and then there is more than one group of macroblocks.
        let most = if random.one_in(40) { 800 } else { 200 };
        let size = [(); 2].map(|()| 1 + random.below(most) as usize);
        let size = (size[0].next_multiple_of(2), size[1]);
        let macroblocks = (size.0.div_ceil(16), size.1.div_ceil(16));
        let kind = random.below(4);
        let chroma = match kind & 1 {
            0 => ChromaFormat::Yuv422,
            _ => ChromaFormat::Yuv444,
        };
        let has_alpha = kind & 2 > 0;
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let is_interlaced = random.one_in(2);
                let first_bits = 1 + random.below(3);
                let differences = &differences[first_bits as usize - 1];
                let mut header = b"HQ".to_vec();
                header.push(if is_interlaced { 0 } else { 0x80 } | kind as u8);
                header.push(first_bits as u8);
                header.extend(
                    [size.0, size.1]
                        .map(|size| (size as u16).to_be_bytes())
                        .concat(),
                );
                let slices = (0..hqx::SLICES).map(|slice| {
                    let mut bits = BitWriter::default();
                    for _ in hqx::places(slice, macroblocks) {
                        let coded = write_coded(&mut bits, random, has_alpha);
                        if coded == 0 {
                            continue;
                        }
                        if is_interlaced {
                            bits.flag(random.one_in(2));
                        }
                        let quantizers = random.below(16);
                        bits.put(quantizers, 4);
                        super::for_each_block(
                            planes(chroma, has_alpha),
                            coded,
                            |_, _, is_coded| {
                                if !is_coded {
                                    return Ok(());
                                }
                                let (code, length, _) = pick(random, differences);
                                bits.put(code, length.into());
                                let choice = random.below(4);
                                bits.put(choice, 2);
                                let quantizer =
                                    hqx::QUANTIZERS[quantizers as usize][choice as usize];
                                let density = 2 + random.below(12);
                                let codes = &codes[hqx::table(quantizer)];
                                write_coefficients(&mut bits, random, codes, 63, density);
                                Ok(())
                            },
                        )
                        .unwrap();
                    }
                    bits.bytes.push(0);
                    bits.bytes
                });
                let slices = slices.collect();
                join(header, slices, 3)
            })
            .collect();
        let file = avi(*b"CHQX", size, &[], &packets);
        fs::write(path, &file).unwrap();
        // FFmpeg makes 16 bits out of the 12 that there are.
        let wide = ffmpeg(path, &[]);
        let samples = wide.as_chunks().0.iter().map(|&s| u16::from_le_bytes(s));
        let expected = samples.flat_map(|sample| (sample >> 4).to_le_bytes());
        (decode_avi(Codec::CanopusHqx, &file), expected.collect())
    });
}
