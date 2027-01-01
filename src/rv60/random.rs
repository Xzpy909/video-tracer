//! Writes videos with random contents.
//!
//! Nearly all bits stand for something in this format. So the blocks are just random bits, and
//! the decoder tells where a row of them ends.

use std::fs;

use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed, real_packet};

/// More than a row of blocks needs.
const ROOM: usize = 40_000;

/// Writes 0, 1 or 2.
fn write_012(bits: &mut BitWriter, number: u32) {
    match number {
        0 => bits.flag(false),
        _ => bits.put(1 + number, 2),
    }
}

fn write_header(random: &mut Random, bits: &mut BitWriter, header: &Header) {
    bits.put(3, 2);
    bits.put(random.below(64), 6);
    bits.put(header.kind as u32, 2);
    bits.put(header.quant, 6);
    bits.put(random.below(8), 3);
    bits.put(header.code_change, 2);
    bits.put(random.below(8), 3);
    // The time. FFmpeg uses it, so it must not disagree with the times in the file.
    bits.put(0, 24);
    bits.put(header.size.0 as u32 / 4 - 1, 11);
    bits.put(header.size.1 as u32 / 4, 11);
    bits.put(random.below(2), 1);
    if header.kind != PictureKind::I {
        let has_more = random.one_in(2);
        bits.flag(has_more);
        if has_more {
            bits.put(random.below(8), 3);
        }
        bits.flag(header.has_older);
    }
    write_012(bits, random.below(3));
    write_012(bits, random.below(3));
    write_012(bits, header.quant_change);
    bits.flag(header.has_filter);
    if header.has_filter {
        bits.flag(!header.filters_chroma);
    }
    let has_more = random.one_in(2);
    bits.flag(has_more);
    if has_more {
        let count = random.below(4);
        bits.put(count, 2);
        if count > 0 {
            bits.put(random.below(4), 2);
            for _ in 0..(2 << count) - 2 {
                bits.put(random.below(256), 8);
            }
        }
    }
}

/// Writes a picture. `number` counts those before it that others are predicted from.
fn write_picture(
    random: &mut Random,
    kind: PictureKind,
    size: (usize, usize),
    number: u32,
) -> Vec<u8> {
    let has_filter = !random.one_in(4);
    let header = Header {
        kind,
        quant: 2 + random.below(28),
        code_change: random.below(4),
        size,
        has_older: kind != PictureKind::I && number > 1 && random.one_in(2),
        quant_change: random.below(3),
        has_filter,
        filters_chroma: has_filter && random.one_in(2),
    };
    let [width, height] = [size.0, size.1].map(|size| size.next_multiple_of(16));
    let gray = Picture::new(width, height, ChromaFormat::Yuv420, 3, 128).unwrap();
    let mut reading = Reading::new(&header, gray.clone(), [Some(&gray); 3]);
    let rows: Vec<_> = (0..height)
        .step_by(LARGEST)
        .map(|y| {
            // Many ones or zeros make for other blocks.
            let bias = random.below(4);
            loop {
                let data: Vec<u8> = (0..ROOM)
                    .map(|_| {
                        let [a, b] = [(); 2].map(|()| random.below(256) as u8);
                        match bias {
                            0 => a & b,
                            1 => a | b,
                            _ => a,
                        }
                    })
                    .collect();
                let mut bits = BitReader::new(&data);
                if reading.read_row(&mut bits, y).is_ok() {
                    return data[..bits.position().div_ceil(8)].to_vec();
                }
            }
        })
        .collect();

    let mut bits = BitWriter::default();
    write_header(random, &mut bits, &header);
    let length = 20 + random.below(12);
    bits.put(length - 1, 5);
    let sizes: Vec<_> = rows.iter().map(|row| row.len() as i32).collect();
    let changes = sizes.windows(2).map(|pair| pair[1] - pair[0]);
    let changes: Vec<_> = [sizes[0]].into_iter().chain(changes).collect();
    for &change in &changes {
        bits.flag(change > 0);
    }
    for change in changes {
        bits.put(change.unsigned_abs(), length);
    }
    bits.align();
    bits.bytes.extend(rows.concat());
    real_packet(&[bits.bytes])
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_real6_matches_ffmpeg() {
    for_each_seed("real6.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let most = if random.one_in(4) { 50 } else { 20 };
        let size = [(); 2].map(|()| 4 * (1 + random.below(most) as usize));
        let size = (size[0], size[1]);
        let has_b_pictures = random.one_in(2);
        let mut packets = Vec::new();
        for number in 0..1 + random.below(5) {
            let kind = match number == 0 || random.one_in(5) {
                true => PictureKind::I,
                false => PictureKind::P,
            };
            packets.push(write_picture(random, kind, size, number));
            while has_b_pictures && number > 0 && random.one_in(2) {
                packets.push(write_picture(random, PictureKind::B, size, number));
            }
        }
        let file = avi(*b"RV60", size, &[], &packets);
        fs::write(path, &file).unwrap();
        let options = ["-fflags", "+nofillin+noparse", "-c:v", "rv60"];
        (decode_avi(Codec::RealVideo6, &file), ffmpeg(path, &options))
    });
}
