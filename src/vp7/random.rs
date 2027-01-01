//! Writes videos with random contents.
//!
//! All bits stand for something in this format. So everything after the header is just random.

use std::fs;

use crate::Codec;
use crate::error::Error;
use crate::random::{Random, avi, decode_avi, ffmpeg, for_each_seed};
use crate::vp6::random::RangeWriter;

use super::tables::{TOKEN_UPDATES, VECTOR_UPDATES};
use super::*;

/// Writes the header of a picture. Only key frames have a size.
fn write_header(
    random: &mut Random,
    range: &mut RangeWriter,
    size: Option<[usize; 2]>,
    profile: u32,
    is_last_golden: &mut bool,
) {
    for part in size.into_iter().flatten() {
        range.number(part as u32, 12);
    }
    if size.is_some() {
        range.number(0, 4);
    }
    for size in [7, 6, 0, if profile == 0 { 8 } else { 5 }] {
        // FFmpeg does not support them, so they are there, but hardly any macroblock has one.
        let is_there = random.one_in(20);
        range.flag(is_there);
        if !is_there {
            continue;
        }
        range.number(255, 8);
        for bits in [8, 8, 8, size, size, size, size] {
            let has_value = bits > 0 && random.one_in(2);
            if bits > 0 {
                range.flag(has_value);
            }
            if has_value {
                range.number(random.below(1 << bits), bits);
            }
        }
    }
    range.number(random.below(128), 7);
    for _ in 0..5 {
        let is_other = random.one_in(2);
        range.flag(is_other);
        if is_other {
            range.number(random.below(128), 7);
        }
    }
    let is_key = size.is_some();
    // FFmpeg also fades the picture that it has already given away, unless it keeps it as the
    // golden one. Then it depends on luck whether the changes are seen.
    let may_fade = is_key || *is_last_golden;
    *is_last_golden = is_key || random.one_in(3);
    if !is_key {
        range.flag(*is_last_golden);
    }
    let mut can_fade = true;
    if profile > 0 {
        range.flag(random.one_in(2));
        if !is_key {
            can_fade = random.one_in(2);
            range.flag(can_fade);
        }
    }
    if can_fade {
        let fades = may_fade && random.one_in(3);
        range.flag(fades);
        if fades {
            range.number(random.below(1 << 16), 16);
        }
    }
    let is_simple = random.one_in(3);
    if profile == 0 {
        range.flag(is_simple);
    }
    let has_order = random.one_in(3);
    range.flag(has_order);
    if has_order {
        // Every place once. FFmpeg has its own way with a mean that is there twice.
        let mut order: [u32; 15] = std::array::from_fn(|place| place as u32 + 1);
        for last in (1..15).rev() {
            order.swap(last, random.below(last as u32 + 1) as usize);
        }
        for place in order {
            range.number(place, 4);
        }
    }
    if profile > 0 {
        range.flag(is_simple);
    }
    range.number(random.below(64), 6);
    range.number(random.below(8), 3);
    let rarity = [2, 10, 50, 1000][random.below(4) as usize];
    for &stays in TOKEN_UPDATES.as_flattened().as_flattened().as_flattened() {
        let is_new = random.one_in(rarity);
        range.put(is_new, stays);
        if is_new {
            range.number(random.below(256), 8);
        }
    }
    if is_key {
        return;
    }
    range.number(random.below(1 << 16), 16);
    for count in [4, 3] {
        let is_new = random.one_in(2);
        range.flag(is_new);
        for _ in 0..if is_new { count } else { 0 } {
            range.number(random.below(256), 8);
        }
    }
    for &stays in VECTOR_UPDATES.as_flattened() {
        let is_new = random.one_in(rarity);
        range.put(is_new, stays);
        if is_new {
            range.number(random.below(128), 7);
        }
    }
}

fn bytes(random: &mut Random, count: u32) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let random = &mut random;
    // With a single column, FFmpeg takes vectors from the picture before.
    let size = [17, 1].map(|least| least + random.below(80) as usize);
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut is_last_golden = true;
    for number in 0..1 + random.below(6) {
        let is_key = number == 0 || random.one_in(5);
        // So many bytes that none are missing.
        let mut counts = [20, 20];
        loop {
            let mut is_golden = is_last_golden;
            let profile = random.below(2);
            let mut range = RangeWriter::default();
            write_header(
                random,
                &mut range,
                is_key.then_some(size),
                profile,
                &mut is_golden,
            );
            for byte in bytes(random, counts[0]) {
                range.number(byte.into(), 8);
            }
            let mut parts = [range.bytes(), bytes(random, counts[1])];
            // An arithmetic coder never starts with 255.
            parts[1][0] = parts[1][0].min(254);
            let packet = |[modes, coefficients]: &[Vec<u8>; 2]| {
                let start = (modes.len() as u32) << 4 | profile << 1 | u32::from(!is_key);
                let start = &start.to_le_bytes()[..4 - profile as usize];
                [start, modes, coefficients].concat()
            };
            packets.push(packet(&parts));
            render::HAS_OVERFLOW.set(false);
            let mut decoder = super::Decoder::default();
            let mut output = Output::default();
            let result = packets
                .iter()
                .try_for_each(|packet| decoder.decode(packet, None, &mut output));
            packets.pop();
            match result {
                // FFmpeg keeps only 16 bits in some places.
                Ok(()) if !render::HAS_OVERFLOW.get() => {
                    // FFmpeg is more strict about the end. What is missing counts as zeros anyway.
                    for part in &mut parts {
                        part.extend([0; 50]);
                    }
                    packets.push(packet(&parts));
                    is_last_golden = is_golden;
                    break;
                }
                Err(Error::UnexpectedEnd) => counts = counts.map(|count| count + count / 2),
                _ => {}
            }
        }
    }
    avi(*b"VP70", (size[0], size[1]), &[], &packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vp7_matches_ffmpeg() {
    for_each_seed("vp7.avi", |seed, path| {
        let file = write(seed);
        fs::write(path, &file).unwrap();
        (
            decode_avi(Codec::Vp7, &file),
            ffmpeg(path, &["-cpuflags", "0"]),
        )
    });
}
