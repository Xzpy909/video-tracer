//! Writes videos in Indeo 2 with random contents.

use super::HEADER;
use super::tables::*;
use crate::Codec;
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

fn write_picture(random: &mut Random, (width, height): (usize, usize), is_key: bool) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let mut next = 0u32;
    let codes = CODES.map(|(value, length)| {
        let code = next >> (32 - u32::from(length));
        next += 1 << (32 - u32::from(length));
        (code, length, value.into())
    });
    for part in [0, 2, 2] {
        let most = 1 + random.below(127);
        for _ in 0..height >> part {
            let mut left = (width >> part) as u32;
            while left > 0 {
                let code = match random.one_in(3) {
                    true => 0x80 + random.below((left / 2).min(16)),
                    false => 1 + random.below(most),
                };
                bits.code(&codes, code as u16);
                left -= if code < 0x80 { 2 } else { 2 * (code - 0x7f) };
            }
        }
    }
    let mut data: Vec<_> = (0..HEADER).map(|_| random.below(256) as u8).collect();
    data[18] = is_key.into();
    data[34] = random.below(16) as u8;
    data.extend(bits.bytes.iter().map(|byte| byte.reverse_bits()));
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_indeo_2_matches_ffmpeg() {
    compare(
        "indeo2.avi",
        &[],
        |seed| {
            let mut random = Random::new(seed);
            let width = 8 * (1 + random.below(10)) as usize;
            let height = 4 * (1 + random.below(20)) as usize;
            let packets: Vec<_> = (0..1 + random.below(5))
                .map(|number| {
                    let is_key = number == 0 || random.one_in(4);
                    write_picture(&mut random, (width, height), is_key)
                })
                .collect();
            avi(*b"RT21", (width, height), &[], &packets)
        },
        |file| decode_avi(Codec::Indeo2, file),
    );
}
