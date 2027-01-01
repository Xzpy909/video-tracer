//! Writes videos with random contents. The decoder runs with numbers that are made up, and then
//! the same numbers are packed.

use super::super::super::rare::random::{Video, compare, size, some};
use super::*;
use crate::Codec;
use crate::random::Random;

/// A number that was made up.
enum Made {
    /// Where its part starts, how large that is, and the sum of all.
    Part(u64, u64, u64),
    Byte(u8),
}

struct Maker<'a> {
    random: &'a mut Random,
    made: Vec<Made>,
    /// The numbers of the first and of the last block, in two halves each.
    blocks: [usize; 4],
    has_slopes: bool,
    is_key: bool,
    /// The width of the last block of each row.
    last_width: u32,
}

impl Maker<'_> {
    fn choose(&mut self, kind: Kind) -> usize {
        let random = &mut *self.random;
        let most = match kind {
            Kind::Length(_) if random.one_in(8) => return some(random, 255),
            Kind::Length(_) => return some(random, 4),
            Kind::Run(_) => {
                let run = random.below(6) as usize;
                return match run {
                    4 if !self.has_slopes => 0,
                    3 if self.is_key => 0,
                    _ => run,
                };
            }
            Kind::Block => {
                self.blocks.rotate_left(1);
                return self.blocks[3];
            }
            Kind::Blocks => return some(random, 3),
            Kind::Change => 5,
            Kind::Side(0) => self.last_width,
            Kind::Side(_) => 16,
            Kind::Motion(_) => return 246 + random.below(20) as usize,
        };
        random.below(most) as usize
    }
}

impl Source for Maker<'_> {
    fn place(&mut self, total: u32) -> Result<u32> {
        Ok(self.random.below(total))
    }

    fn skip(&mut self, start: u32, size: u32, total: u32) {
        let [start, size, total] = [start, size, total].map(u64::from);
        self.made.push(Made::Part(start, size, total));
    }

    fn byte(&mut self) -> u8 {
        let few = self.random.below(8) as u8;
        let most = [1, 3, 31][self.random.below(3) as usize];
        let byte = few.wrapping_mul(most) % if self.has_slopes { 255 } else { 32 };
        self.made.push(Made::Byte(byte));
        byte
    }

    fn part(&mut self, model: &mut Color) -> Result<u8> {
        loop {
            // A few places do not have a value.
            let Ok(found) = model.clone().take(self.random.below(models::ALL)) else {
                continue;
            };
            let (value, start, size) = found;
            // FFmpeg does not remove the higher bits if there are only 5.
            if value < 32 || self.has_slopes {
                self.skip(start, size, models::ALL);
                return model.take(start).map(|_| value as u8);
            }
        }
    }

    fn number(&mut self, kind: Kind, table: &mut Table) -> Result<usize> {
        let wanted = self.choose(kind);
        let total = table.total();
        let (mut low, mut high) = (0, total);
        while low < high {
            let middle = (low + high) / 2;
            let (value, start, size) = table.clone().take(middle)?;
            if value == wanted {
                self.skip(start, size, total);
                return table.take(middle).map(|_| wanted);
            }
            match value < wanted {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        panic!("there is no place for {wanted}");
    }
}

/// Packs numbers as versions 1 and 2 do.
fn pack_old(made: &[Made], version: Version) -> Vec<u8> {
    let (mut low, mut range) = (0u64, u64::from(u32::MAX));
    let mut out = Vec::new();
    for made in made {
        let &Made::Part(start, size, total) = made else {
            panic!("there are no plain bytes");
        };
        if version == Version::One {
            let first = range * start / total + 1;
            range = range * (start + size) / total - first;
            low += first;
        } else {
            range /= total;
            low += range * start;
            range *= size;
        }
        if low >> 32 > 0 {
            carry(&mut out);
            low &= u64::from(u32::MAX);
        }
        while range < 1 << 24 {
            out.push((low >> 24) as u8);
            low = low << 8 & u64::from(u32::MAX);
            range <<= 8;
        }
    }
    out.extend((low as u32).to_be_bytes());
    out
}

/// Adds one to the last byte.
fn carry(out: &mut [u8]) {
    for byte in out.iter_mut().rev() {
        *byte = byte.wrapping_add(1);
        if *byte > 0 {
            break;
        }
    }
}

/// Packs numbers as version 3 does, which goes from the last one to the first.
fn pack_new(made: &[Made]) -> Vec<u8> {
    let pack = |made: &[Made]| {
        let mut code = 1u64 << 23;
        let mut out = Vec::new();
        for made in made.iter().rev() {
            match *made {
                Made::Byte(byte) => out.push(byte),
                Made::Part(start, size, _) => {
                    while code >= size << 19 {
                        out.push(code as u8);
                        code >>= 8;
                    }
                    code = ((code / size) << 12) + code % size + start;
                }
            }
        }
        out.extend((code as u32).to_be_bytes());
        out.reverse();
        out
    };
    made.chunks(0x20000).flat_map(pack).collect()
}

fn write(random: &mut Random) -> Video {
    let size = size(random, 1);
    // The first two rows start with colors.
    let size = (size.0, size.1.max(2));
    let has_5_bits = random.one_in(3);
    let mut pressor = Pressor {
        known: None,
        pixels: vec![0; size.0 * size.1],
        width: size.0,
        height: size.1,
    };
    let mut version = Version::One;
    let mut packets = Vec::new();
    for number in 0..some(random, 6) {
        let is_key = number == 0 || random.one_in(5);
        if number > 0 && random.one_in(6) {
            // All of it has a color, or nothing has changed.
            let color = [33, random.below(128) as u8, random.below(128) as u8, 7];
            let count = if has_5_bits { 3 } else { 4 };
            let packet = match random.one_in(2) {
                true => vec![0],
                false => color[..count].to_vec(),
            };
            if packet[0] > 0 {
                pressor.read(&packet, has_5_bits).unwrap();
            }
            packets.push(packet);
            continue;
        }
        if is_key {
            version = [Version::One, Version::Two, Version::Three][random.below(3) as usize];
        }
        let known = match is_key {
            true => Known::new(version, has_5_bits),
            false => pressor.known.take().unwrap(),
        };
        // What was made up can be wrong, such as a run that is too long.
        let (known, pixels, made) = loop {
            let count = size.0.div_ceil(16) * size.1.div_ceil(16);
            let first = random.below(count as u32) as usize;
            let last = first + random.below((count - first) as u32) as usize;
            let mut known = known.clone();
            let before = pressor.pixels.clone();
            let mut maker = Maker {
                random,
                made: Vec::new(),
                blocks: [last >> 8, first & 255, first >> 8, last & 255],
                has_slopes: !has_5_bits,
                is_key,
                last_width: (size.0 as u32 - 1) % 16 + 1,
            };
            maker.blocks.rotate_right(3);
            let read = match is_key {
                true => pressor.read_key(&mut known, &mut maker),
                false => pressor.read_changes(&mut known, &mut maker),
            };
            let made = maker.made;
            let pixels = std::mem::replace(&mut pressor.pixels, before);
            if read.is_ok() {
                break (known, pixels, made);
            }
        };
        (pressor.known, pressor.pixels) = (Some(known), pixels);
        let start = match (is_key, version) {
            (false, _) => 1,
            (_, Version::One) => 2,
            (_, Version::Two) => 18,
            _ => 34,
        };
        packets.push(match version {
            Version::Three => [vec![start], pack_new(&made)].concat(),
            _ => [vec![start, 0], pack_old(&made, version)].concat(),
        });
    }
    Video {
        bits: if has_5_bits { 16 } else { 24 },
        ..Video::new(
            size,
            packets,
            if has_5_bits {
                "rgb0 with 5 bits"
            } else {
                "bgr0"
            },
        )
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_screen_pressor_matches_ffmpeg() {
    compare(Codec::ScreenPressor, "scpr", write);
}
