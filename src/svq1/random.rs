//! Writes videos in Sorenson Video 1 with random contents.

use super::tables::*;
use crate::Codec;
use crate::mpeg4::tables::MOTION_CODES;
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

fn put<T: Copy + Into<u32>>(bits: &mut BitWriter, codes: &[(T, u8)], value: u32) {
    let (code, length) = codes[value as usize];
    bits.put(code.into(), length.into());
}

fn write_area(random: &mut Random, bits: &mut BitWriter, is_predicted: bool) {
    let mut count = 1;
    for level in (0..6).rev() {
        let mut smaller = 0;
        for _ in 0..count {
            if level > 0 {
                let is_split = random.one_in(if level > 3 { 2 } else { 3 });
                bits.flag(is_split);
                if is_split {
                    smaller += 2;
                    continue;
                }
            }
            // Only small areas can have blocks.
            let stages = random.below(if level < 4 { 8 } else { 2 });
            match is_predicted {
                true => put(bits, &INTER_STAGES[level], stages),
                false => put(bits, &INTRA_STAGES[level], stages),
            }
            if stages == 0 {
                continue;
            }
            match is_predicted {
                true if random.one_in(4) => put(bits, &INTER_MEANS, random.below(512)),
                true => put(bits, &INTER_MEANS, (256 + random.signed(10)) as u32),
                false => put(bits, &INTRA_MEANS, random.below(256)),
            }
            for _ in 1..stages {
                bits.put(random.below(16), 4);
            }
        }
        count = smaller;
    }
}

fn write_vector(random: &mut Random, bits: &mut BitWriter) {
    for _ in 0..2 {
        let most = if random.one_in(3) { 33 } else { 4 };
        let change = random.below(most) as u16;
        bits.code(&MOTION_CODES, change);
        if change > 0 {
            bits.flag(random.one_in(2));
        }
    }
}

fn write_picture(random: &mut Random, size: (u32, u32), number: u32) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let is_key = number == 0;
    let code = match random.below(3) {
        0 => 0x20,
        1 => 0x50,
        _ => 0x60,
    };
    bits.put(code, 22);
    // Twice 0 is the sign of an old encoder.
    bits.put(number / 2, 8);
    bits.put(if is_key { 0 } else { 1 + random.below(2) }, 2);
    if is_key {
        if code != 0x20 {
            bits.put(random.below(1 << 16), 16);
        }
        if code ^ 0x10 >= 0x50 {
            let count = random.below(5);
            bits.put(count, 8);
            (0..count).for_each(|_| bits.put(random.below(256), 8));
        }
        bits.put(random.below(32), 5);
        bits.put(7, 3);
        bits.put(size.0, 12);
        bits.put(size.1, 12);
    }
    let has_checksums = random.one_in(3);
    bits.flag(has_checksums);
    if has_checksums {
        bits.put(random.below(4) << 2, 4);
    }
    let has_more = random.one_in(3);
    bits.flag(has_more);
    if has_more {
        bits.put(random.below(256), 8);
        for _ in 0..random.below(3) {
            bits.put(0x100 | random.below(256), 9);
        }
        bits.flag(false);
    }
    for plane in 0..3 {
        let part = if plane == 0 { 1 } else { 4 };
        let blocks = (size.0 / part).div_ceil(16) * (size.1 / part).div_ceil(16);
        for _ in 0..blocks {
            if is_key {
                write_area(random, &mut bits, false);
                continue;
            }
            let kind = random.below(4) as u16;
            bits.code(&KINDS, kind);
            let vectors = [0, 1, 4, 0][usize::from(kind)];
            (0..vectors).for_each(|_| write_vector(random, &mut bits));
            if kind > 0 {
                write_area(random, &mut bits, kind < 3);
            }
        }
    }
    let mut data = bits.bytes;
    data.resize(data.len().max(36), 0);
    if code != 0x20 {
        // This undoes what decoders do.
        let words = data[4..36].as_chunks_mut::<4>().0;
        for i in 0..4 {
            let other = words[7 - i];
            let [a, b, c, d]: [u8; 4] = std::array::from_fn(|at| words[i][at] ^ other[at]);
            words[i] = [c, d, a, b];
        }
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_sorenson_video_1_matches_ffmpeg() {
    compare(
        "svq1.avi",
        &[],
        |seed| {
            let mut random = Random::new(seed);
            let size = [0; 2].map(|_| 4 * (1 + random.below(20)));
            let count = 1 + random.below(5);
            let packets: Vec<_> = (0..count)
                .map(|number| write_picture(&mut random, (size[0], size[1]), number))
                .collect();
            avi(
                *b"SVQ1",
                (size[0] as usize, size[1] as usize),
                &[],
                &packets,
            )
        },
        |file| decode_avi(Codec::SorensonVideo1, file),
    );
}
