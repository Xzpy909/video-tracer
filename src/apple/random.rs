//! Writes videos with random contents.

use std::fs;

use super::intermediate::{COUNTS, HEADER, slice_width};
use super::pixlet::{LEVELS, MAGIC};
use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Writes a number of Apple Intermediate Codec, if the kind of code has one for it.
fn write_number(bits: &mut BitWriter, (is_golomb, size): (bool, u32), number: u32) {
    let first = number >> size;
    if is_golomb {
        let length = (first + 1).ilog2();
        bits.put(first + 1, 2 * length + 1);
    } else {
        bits.put(1, first + 1);
    }
    bits.put(number & ((1 << size) - 1), size);
}

fn write_slice(random: &mut Random, width: usize, quantizer: u32) -> Vec<u8> {
    let mut bits = BitWriter::default();
    // The result of the transform must not get too large, as FFmpeg has only 16 bits for it.
    let largest = (600 / (quantizer * 5)).clamp(1, 30);
    for count in COUNTS {
        let has_zeros = random.one_in(2);
        // Codes without a size of their own can only count to 31.
        let mut code = || match random.one_in(2) {
            true => (true, random.below(8)),
            false => (false, 1 + random.below(7)),
        };
        let (code, zeros) = (code(), code());
        bits.flag(has_zeros);
        for (is_golomb, size) in [code, zeros].into_iter().take(1 + usize::from(has_zeros)) {
            bits.flag(is_golomb);
            bits.put(size, 3);
        }
        for _ in 0..width {
            let mut at = 0;
            while at < count {
                let mut number = match random.one_in(5) {
                    true => random.below(2 * largest),
                    false => 0,
                };
                if has_zeros {
                    let run = random.below(30);
                    write_number(&mut bits, zeros, run);
                    at += run as usize;
                    if at >= count {
                        break;
                    }
                    number = random.below(2 * largest);
                }
                write_number(&mut bits, code, number);
                at += 1;
            }
        }
    }
    while bits.bytes.len() % 4 != 0 {
        bits.bytes.push(0);
    }
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_intermediate_matches_ffmpeg() {
    for_each_seed("icod.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        // FFmpeg does not clear all coefficients if there is only one column.
        let size = [17, 16].map(|least| least + random.below(50) as usize);
        let (columns, rows) = (size[0].div_ceil(16), size[1].div_ceil(16));
        let step = slice_width(columns);
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let quantizer = 1 + random.below(40);
                let (mut sizes, mut data) = (Vec::new(), Vec::new());
                for _ in 0..rows {
                    for x in (0..columns).step_by(step) {
                        let slice = write_slice(random, step.min(columns - x), quantizer);
                        sizes.extend((slice.len() as u16 / 4).to_le_bytes());
                        data.extend(slice);
                    }
                }
                sizes.resize((HEADER + sizes.len()).next_multiple_of(4) - HEADER, 0);
                let all = (HEADER + sizes.len() + data.len()) as u32;
                let mut packet = vec![1, HEADER as u8 - 2];
                packet.extend(all.to_be_bytes());
                packet.extend(size.iter().flat_map(|&size| (size as u16).to_be_bytes()));
                packet.extend([0; 5]);
                packet.push(quantizer as u8);
                packet.push(if random.one_in(2) { 0x30 } else { 0x10 });
                packet.resize(HEADER, 0);
                [packet, sizes, data].concat()
            })
            .collect();
        let file = avi(*b"icod", (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        let codec = Codec::AppleIntermediate;
        (decode_avi(codec, &file), ffmpeg(path, &[]))
    });
}

/// Writes a number with the codes of Pixlet. From `most` ones on it has `large` bits instead.
fn write_code(bits: &mut BitWriter, number: u32, size: u32, (most, large): (u32, u32)) {
    let step = (1 << size) - 1;
    let ones = number / step;
    if ones >= most {
        bits.put((1 << most) - 1, most);
        return bits.put(number, large);
    }
    bits.put((1 << (ones + 1)) - 2, ones + 1);
    match number % step {
        0 => bits.put(0, size - 1),
        rest => bits.put(rest + 1, size),
    }
}

/// Writes the coefficients of a band. `large` and `speed` are only there for details.
fn write_band(random: &mut Random, total: usize, details: Option<(u32, i64)>) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let (mut state, mut extra, mut at) = (3i64, 0, 0);
    let speed = details.map_or(120, |(_, speed)| speed);
    while at < total {
        let size = (((state >> 8) + 3) as u32).ilog2().min(14);
        let large = details.map_or(16, |(large, _)| large);
        let most = match details {
            Some(_) => 25 - large,
            None => 8,
        };
        let limit = match random.below(20) {
            0 => 1 << large,
            1..8 => 1,
            _ => 20,
        };
        let number = random.below(limit.min(1 << large));
        write_code(&mut bits, number, size, (most, large));
        let number = number + extra;
        state += speed * i64::from(number) - ((speed * state) >> 8);
        extra = 0;
        at += 1;
        if !(0..64).contains(&state) || at >= total {
            continue;
        }
        let size = ((state as u32 + 8) >> 5) + (state as u32).leading_zeros() - 24;
        let longest = if random.one_in(3) { total - at } else { 6 };
        let run = random.below(longest.min(total - at) as u32 + 1);
        let least = 8 * ((1 << size) - 1);
        if details.is_some() && run >= least {
            bits.put(0xff, 8);
            let is_long = run - least > 255 || random.one_in(2);
            bits.flag(is_long);
            bits.put(run - least, if is_long { 16 } else { 8 });
        } else {
            write_code(&mut bits, run, size, (8, 16));
        }
        at += run as usize;
        (state, extra) = (0, 1);
    }
    bits.bytes
}

fn write_plane(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..2 * LEVELS {
        data.extend((400_000 + random.below(2_000_000)).to_be_bytes());
    }
    data.extend([0; 4]);
    data.extend((random.below(1 << 10) as u16).to_be_bytes());
    let (small_width, small_height) = ((width >> LEVELS) - 1, (height >> LEVELS) - 1);
    for total in [small_width, small_height, small_width * small_height] {
        data.extend(write_band(random, total, None));
    }
    for index in 0..3 * LEVELS {
        let shift = LEVELS - index / 3;
        let large = 2 + random.below(10);
        let largest = 1 << (large - 2);
        let speed = 1 + random.below(200);
        let (a, b) = match random.below(3) {
            0 => (largest, 0),
            // What counts here is one less than the number without its sign.
            1 => (-largest - 1, 0),
            _ => (1 - largest, largest),
        };
        for number in [a, b, 1 + random.below(60) as i32, speed as i32] {
            data.extend(number.to_be_bytes());
        }
        data.extend(MAGIC.to_be_bytes());
        let total = (width >> shift) * (height >> shift);
        data.extend(write_band(random, total, Some((large, speed.into()))));
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_pixlet_matches_ffmpeg() {
    for_each_seed("pxlt.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        // FFmpeg reads what it has not set if the smallest version of chroma has one column.
        let size = [(); 2].map(|()| 33 + random.below(70) as usize);
        let whole = size.map(|size| size.next_multiple_of(2 << LEVELS));
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| {
                let depth = 8 + random.below(8);
                let [width, height] = size.map(|size| size as u32);
                let mut packet = vec![1, 0, 0, 0, 0, 0, 0, 0];
                for number in [1, 0, width, height, LEVELS as u32, depth, 0, 0] {
                    packet.extend(number.to_be_bytes());
                }
                for shift in [0, 1, 1] {
                    packet.extend(write_plane(random, (whole[0] >> shift, whole[1] >> shift)));
                }
                let all = (packet.len() as u32 + 4).to_be_bytes();
                [&all[..], &packet].concat()
            })
            .collect();
        let file = avi(*b"pxlt", (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Pixlet, &file), ffmpeg(path, &[]))
    });
}
