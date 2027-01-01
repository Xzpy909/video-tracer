//! Writes frames of APV with random contents.

use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};
use crate::scan::ZIGZAG;

fn put_code(bits: &mut BitWriter, size: u32, value: u32) {
    let (part, low) = (value >> size, value & ((1 << size) - 1));
    match part {
        0 => bits.put(1, 1),
        1 => bits.put(0, 2),
        _ => {
            bits.put(1, 2);
            let zeros = (part - 1).ilog2();
            bits.put(1, zeros + 1);
            bits.put(part - 1 - (1 << zeros), zeros);
        }
    }
    bits.put(low, size);
}

/// The data of one plane in a tile.
fn write_plane(
    random: &mut Random,
    blocks: usize,
    weights: &[u32],
    bit_depth: u32,
) -> (Vec<u8>, u8) {
    let most = if random.one_in(3) {
        4 + 6 * bit_depth
    } else {
        30
    };
    let quantizer = random.below(most);
    let scale = [40, 45, 51, 57, 64, 71][quantizer as usize % 6] << (quantizer / 6);
    // How large a coefficient becomes.
    let size = |level: i32, place: usize| {
        (i64::from(level.abs()) * i64::from(weights[place]) * scale) >> (bit_depth - 2)
    };
    let mut bits = BitWriter::default();
    let (mut first, mut first_code, mut level_code) = (0i32, 5, 0);
    let density = random.below(4);
    for _ in 0..blocks {
        // Decoders may calculate with 16 bits, so that blocks cannot have any large coefficients.
        let mut room = 30000;
        let most = if random.one_in(4) { 3000 } else { 3 };
        let mut change = random.signed(most);
        if size(first + change, 0) > 16000 || (first + change).abs() > 32767 {
            // Towards 0.
            change = -first;
        }
        put_code(&mut bits, first_code, change.unsigned_abs());
        if change != 0 {
            bits.flag(change < 0);
        }
        first += change;
        first_code = (change.unsigned_abs() >> 1).min(5);
        room -= size(first, 0);
        let (mut at, mut run_code, mut code) = (1, 0, level_code);
        let mut is_first = true;
        loop {
            let run = match random.below(4) >= density {
                true if random.one_in(2) => 64,
                _ => random.below(4) * random.below(8),
            };
            let run = run.min(64 - at);
            at += run;
            // The level is not written if there is no place for it.
            let place = (at < 64).then(|| usize::from(ZIGZAG[at as usize]));
            let most = if random.one_in(10) { 2000 } else { 5 };
            let level = 1 + random.below(most) as i32;
            let (run, at_end) = match place {
                Some(place) if size(level, place) > room => (run + 64 - at, true),
                place => (run, place.is_none()),
            };
            put_code(&mut bits, run_code, run);
            if at_end {
                break;
            }
            run_code = (run >> 2).min(2);
            room -= size(level, place.unwrap());
            put_code(&mut bits, code, level as u32 - 1);
            bits.flag(random.one_in(2));
            code = (level as u32 >> 2).min(4);
            if is_first {
                level_code = code;
                is_first = false;
            }
            at += 1;
            if at == 64 {
                break;
            }
        }
    }
    (bits.bytes, quantizer as u8)
}

fn sized(data: Vec<u8>) -> Vec<u8> {
    [&(data.len() as u32).to_be_bytes()[..], &data].concat()
}

fn write(seed: u64) -> Vec<u8> {
    let random = &mut Random::new(seed);
    let most = [
        if random.one_in(3) { 40 } else { 6 },
        if random.one_in(3) { 20 } else { 5 },
    ];
    let [columns, rows] = most.map(|most| 1 + random.below(most) as usize);
    let size = [columns, rows].map(|count| 16 * count as u32 - random.below(16));
    let tile = [16 + random.below(10), 8 + random.below(6)];
    let format = [0, 2, 3, 4][random.below(4) as usize];
    let planes = [1, 0, 3, 3, 4][format as usize];
    // FFmpeg does not have transparency with 16 bits.
    let bit_depth = [10, 12, 14, 16][random.below(if format == 4 { 3 } else { 4 }) as usize];
    let color = random.one_in(2).then(|| random.one_in(2));
    let count = 1 + random.below(2);
    let frames = (0..count).flat_map(|_| {
        let mut bits = BitWriter::default();
        // The kind of unit, a group, and a zero. Then the profile, the level, and the band.
        bits.put(1, 8);
        bits.put(1, 16);
        bits.put(0, 8);
        bits.put(33, 8);
        bits.put(60, 8);
        bits.put(0, 8);
        bits.put(size[0], 24);
        bits.put(size[1], 24);
        bits.put(format, 4);
        bits.put(bit_depth - 8, 4);
        bits.put(1, 8);
        bits.put(0, 16);
        bits.flag(color.is_some());
        if let Some(is_full) = color {
            bits.put(0x01_01_01, 24);
            bits.flag(is_full);
        }
        let has_matrices = random.one_in(2);
        bits.flag(has_matrices);
        let weights = (0..64 * planes).map(|_| {
            if has_matrices {
                1 + random.below(60)
            } else {
                16
            }
        });
        let weights: Vec<_> = weights.collect();
        if has_matrices {
            weights.iter().for_each(|&weight| bits.put(weight, 8));
        }
        bits.put(tile[0], 20);
        bits.put(tile[1], 20);

        let (mut tiles, mut number) = (Vec::new(), 0u16);
        for y in (0..rows).step_by(tile[1] as usize) {
            for x in (0..columns).step_by(tile[0] as usize) {
                let size = (columns - x).min(tile[0] as usize) * (rows - y).min(tile[1] as usize);
                let parts = (0..planes).map(|plane| {
                    let blocks = size * if format == 2 && plane > 0 { 2 } else { 4 };
                    write_plane(random, blocks, &weights[64 * plane..][..64], bit_depth)
                });
                let parts: Vec<_> = parts.collect();
                let mut data = (4 + 5 * planes as u16 + 1).to_be_bytes().to_vec();
                data.extend(number.to_be_bytes());
                for part in &parts {
                    data.extend((part.0.len() as u32).to_be_bytes());
                }
                data.extend(parts.iter().map(|part| part.1));
                data.push(0);
                data.extend(parts.into_iter().flat_map(|part| part.0));
                tiles.push(sized(data));
                number += 1;
            }
        }
        let has_sizes = random.one_in(2);
        bits.flag(has_sizes);
        if has_sizes {
            tiles
                .iter()
                .for_each(|tile| bits.put(tile.len() as u32 - 4, 32));
        }
        bits.put(0, 8);
        let mut packet = super::SIGNATURE.to_vec();
        let frame = sized([bits.bytes, tiles.concat()].concat());
        packet.extend(&frame);
        if random.one_in(3) {
            // Another picture, which is not for the same purpose.
            let mut preview = frame;
            preview[4] = 25;
            packet.extend(preview);
        }
        sized(packet)
    });
    frames.collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_apv_matches_ffmpeg() {
    let options = ["-f", "apv"];
    compare_with_ffmpeg(Codec::Apv, "apv", &options, write);
}
