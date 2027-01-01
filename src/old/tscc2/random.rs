//! Writes videos with random contents.

use std::fs;

use super::tables::{COUNT_LENGTHS, COUNTS, FIRST, FIRST_LENGTHS, OTHER_LENGTHS, OTHERS, QUANTS};
use super::{BLOCK, number};
use crate::Codec;
use crate::old::SmallBits;
use crate::random::{Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Writes the code for a value. Returns whether there is one.
fn write_code(bits: &mut SmallBits, lengths: &str, values: &[u16], value: u16) -> bool {
    let mut next = 0u64;
    for (length, &own) in lengths.bytes().map(number).zip(values) {
        if own == value {
            (1..=length).for_each(|bit| bits.put((next >> (32 - bit)) as u32 & 1, 1));
            return true;
        }
        next += 1 << (32 - length);
    }
    false
}

/// Writes a plane of a block.
fn write_block(random: &mut Random, bits: &mut SmallBits, quality: usize) {
    if random.one_in(4) {
        let is_plain = random.one_in(2);
        bits.put(1 | u32::from(is_plain) << 1, 2);
        let count = if is_plain { 1 } else { BLOCK.0 * BLOCK.1 };
        (0..count).for_each(|_| bits.put(random.below(256), 8));
        return;
    }
    bits.put(0, 1);
    let mut last = None;
    // FFmpeg does not limit samples to 8 bits, so they must not get too large. This is how much a
    // coefficient can change them.
    let effect = |quant: i32| f64::from(quant) * 25.0 / 16384.0;
    for _ in 0..8 {
        let most = (250.0 / effect(QUANTS[quality][0])) as u32;
        let first = random.below(most.min(255) + 1);
        match last {
            None => bits.put(first, 8),
            Some(last) => {
                let change = first.wrapping_sub(last) & 255;
                if random.one_in(8) || !write_code(bits, FIRST_LENGTHS, &FIRST, change as u16) {
                    write_code(bits, FIRST_LENGTHS, &FIRST, 256);
                    bits.put(change, 8);
                }
            }
        }
        last = Some(first);
        let sample = f64::from(first) * effect(QUANTS[quality][0]);
        let mut left = (sample.min(255.0 - sample) - 3.0) / effect(QUANTS[quality][2]);
        let mut others = Vec::new();
        let mut at = 1;
        while at < 16 && random.below(5) > 0 {
            let zeros = random.below(16 - at);
            let zeros = if random.one_in(2) { 0 } else { zeros };
            let value = random.signed(left.clamp(0.0, 127.0) as i32);
            left -= f64::from(value.abs()) + 1.0;
            others.push((value as u32 & 255) << 4 | zeros);
            at += zeros + 1;
        }
        let counts: Vec<u16> = COUNTS[quality].bytes().map(|c| number(c).into()).collect();
        write_code(bits, COUNT_LENGTHS[quality], &counts, others.len() as u16);
        let (lengths, values) = (OTHER_LENGTHS[quality], OTHERS[quality]);
        for other in others {
            if random.one_in(8) || !write_code(bits, lengths, values, other as u16) {
                write_code(bits, lengths, values, 0x1000);
                bits.put(other, 12);
            }
        }
    }
}

fn write_picture(random: &mut Random, size: (usize, usize), is_first: bool) -> Vec<u8> {
    if !is_first && random.one_in(5) {
        return vec![0];
    }
    let (across, down) = (size.0.div_ceil(BLOCK.0), size.1.div_ceil(BLOCK.1));
    let qualities = [(); 2].map(|()| random.below(QUANTS.len() as u32) as usize);
    let mut packet = vec![1, qualities[0] as u8 + 2, qualities[1] as u8 + 2, 0];
    let mut kinds: Vec<u8> = Vec::new();
    let mut runs = Vec::new();
    while kinds.len() < across * down {
        let most = (across * down - kinds.len()).min(63) as u32;
        let count = random.below(most + 1) as u8;
        let kind = match is_first {
            true => 1 + random.below(2),
            false => random.below(4),
        } as u8;
        runs.push(kind << 6 | count);
        kinds.resize(kinds.len() + usize::from(count), kind);
    }
    packet.extend((runs.len() as u32).to_le_bytes());
    packet.extend(runs);
    for kinds in kinds.chunks_exact(across) {
        let mut bits = SmallBits::default();
        for kind in kinds {
            if let 1 | 2 = kind {
                let quality = qualities[usize::from(kind - 1)];
                (0..3).for_each(|_| write_block(random, &mut bits, quality));
            }
        }
        let row = bits.bytes;
        match row.len() {
            length @ 0..255 if length % 2 == 0 => packet.push(length as u8 + 1),
            length => packet.extend((2 * length as u32).to_le_bytes()),
        }
        packet.extend(row);
    }
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tscc2_matches_ffmpeg() {
    for_each_seed("tscc2.avi", |seed, path| {
        let mut random = Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(70) as usize);
        let size = (size[0], size[1]);
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| write_picture(&mut random, size, number == 0))
            .collect();
        let file = avi(*b"TSC2", size, &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Tscc2, &file), ffmpeg(path, &[]))
    });
}
