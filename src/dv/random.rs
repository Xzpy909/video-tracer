//! Writes frames of DV with random contents.

use super::layout::{BLOCK, Kind, MACROBLOCKS};
use super::{Steps, tables};
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

/// What is in the headers of each kind: the bit for 50 Hz, the application number and the
/// type of the signal.
const KINDS: [(bool, u8, u8); 9] = [
    (false, 0, 0),
    (true, 0, 0),
    (true, 1, 0),
    (false, 1, 4),
    (true, 1, 4),
    (false, 1, 0x18),
    (true, 1, 0x18),
    (false, 1, 0x14),
    (true, 1, 0x14),
];

/// Bits that can still be used, and where they are in the frame.
type Space = std::collections::VecDeque<usize>;

struct Writer {
    random: Random,
    codes: Vec<(u32, u8, u16)>,
    steps: Steps,
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let (is_50, application, signal) = KINDS[seed as usize % KINDS.len()];
    let mut header = vec![0; 6 * BLOCK];
    let first = if is_50 { 0xbf } else { 0x3f };
    // One of the two halves of a frame with 720 lines.
    let half = if signal == 0x18 && random.one_in(2) {
        0x0c
    } else {
        0
    };
    header[..5].copy_from_slice(&[0x1f, 7 | half, 0, first, application]);
    header[5 * BLOCK..][..3].copy_from_slice(&[0x56, 7, 0]);
    let source = u8::from(is_50) << 5 | signal;
    header[5 * BLOCK + 48..][..5].copy_from_slice(&[0x60, 0xff, 0xff, source, 0xff]);
    let fields = random.below(256) as u8;
    header[5 * BLOCK + 53..][..5].copy_from_slice(&[0x61, 0xff, 0xc8, fields, 0xff]);

    let kind = Kind::find(&header).unwrap();
    let mut out = vec![0; kind.bytes()];
    out[..header.len()].copy_from_slice(&header);
    let mut writer = Writer {
        random,
        codes: tables::codes(),
        steps: Steps::new(kind),
    };
    for segment in kind.segments() {
        writer.segment(&mut out[segment.start..][..MACROBLOCKS * BLOCK]);
    }
    out
}

fn put(out: &mut [u8], space: &mut Space, bits: &mut Space) {
    while !space.is_empty() && !bits.is_empty() {
        let at = space.pop_front().unwrap();
        out[at / 8] |= (bits.pop_front().unwrap() as u8) << (7 - at % 8);
    }
}

impl Writer {
    fn segment(&mut self, out: &mut [u8]) {
        let kind = self.steps.kind;
        // The number of bits that the segment has for coefficients.
        let mut left = 0;
        for index in 0..kind.blocks() {
            left += MACROBLOCKS * (8 * kind.block_size(index) - 12);
        }
        let mut waiting = Vec::new();
        let mut rest = Space::new();
        let mut blocks_left = MACROBLOCKS * kind.blocks();
        for macroblock in 0..MACROBLOCKS {
            let start = macroblock * BLOCK;
            let quantizer = self.random.below(16) as usize;
            out[start + 3] = quantizer as u8;
            let mut at = 8 * (start + 4);
            let mut pool = Space::new();
            let mut unfinished = Vec::new();
            for index in 0..kind.blocks() {
                let size = 8 * kind.block_size(index);
                let by_fields = self.random.one_in(3);
                let class = self.random.below(4) as usize;
                let steps = *self.steps.find(index, class, quantizer, by_fields);
                let mut head = BitWriter::default();
                let dc = self.random.signed(200);
                head.put(dc as u32 & 0x1ff, 9);
                head.flag(by_fields);
                head.put(class as u32, 2);
                // Each block must at least be able to end.
                blocks_left -= 1;
                let most = left - 4 * blocks_left;
                let mut bits = self.block(&steps, most);
                left -= bits.len();
                let mut space: Space = (at..at + size).collect();
                let mut head_bits = unpack(&head);
                put(out, &mut space, &mut head_bits);
                put(out, &mut space, &mut bits);
                match bits.is_empty() {
                    true => pool.extend(space),
                    false => unfinished.push(bits),
                }
                at += size;
            }
            for bits in &mut unfinished {
                put(out, &mut pool, bits);
            }
            unfinished.retain(|bits| !bits.is_empty());
            if unfinished.is_empty() {
                rest.extend(pool);
            }
            waiting.extend(unfinished);
        }
        for bits in &mut waiting {
            put(out, &mut rest, bits);
            assert!(bits.is_empty());
        }
    }

    /// The codes for a block, with at most this many bits.
    fn block(&mut self, steps: &[u32; 64], most: usize) -> Space {
        let mut bits = BitWriter::default();
        let count = match self.random.below(6) {
            0 => 0,
            1 => 63,
            2 => 20,
            _ => self.random.below(12),
        };
        // So that the values stay in the range of the transform.
        let mut room = 1000;
        let mut at = 0;
        for _ in 0..count {
            let range = [self.codes.len() as u32, 150, 20][self.random.below(3) as usize];
            let (code, length, value) = self.codes[self.random.below(range) as usize];
            let next = at + usize::from(value >> 9) + 1;
            // The code with 15 bits for a value of 0 has no meaning in the standard, and FFmpeg
            // takes it for something else.
            if next > 63 || length == 15 || bits.len() + usize::from(length) + 4 > most {
                continue;
            }
            let size = (u64::from(value >> 1 & 0xff) * u64::from(steps[next])) >> 14;
            if size > room {
                continue;
            }
            room -= size;
            at = next;
            bits.put(code, length.into());
        }
        bits.put(0b0110, 4);
        unpack(&bits)
    }
}

/// Every bit on its own.
fn unpack(bits: &BitWriter) -> Space {
    let bit = |at: usize| usize::from(bits.bytes[at / 8] >> (7 - at % 8) & 1);
    (0..bits.len()).map(bit).collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dv_matches_ffmpeg() {
    let options = "-idct simple -f image2 -pattern_type none -c:v dvvideo";
    let options: Vec<_> = options.split(' ').collect();
    compare_with_ffmpeg(Codec::Dv, "dv", &options, write);
}
