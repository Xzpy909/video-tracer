//! Writes videos with random blocks, for MSA1 and MTS2.

use std::fs;

use super::expression::{Codes, FIRST, State};
use super::screen_sharing::{BitModel, Blocks, Coder, LEAST, Model};
use crate::bits::BitReader;
use crate::error::Result;
use crate::old::bytes;
use crate::picture::{ChromaFormat, Picture};
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};
use crate::{Codec, mjpeg};

/// What follows after some coefficients: nothing, 16 zeros, or some zeros and the size of a value.
/// Returns the place after that too.
fn random_run(random: &mut Random, place: usize, largest: u32) -> (usize, usize) {
    match random.below(6) {
        0 => (0, 64),
        1 if place <= 48 => (0xf0, place + 16),
        _ => {
            let most = (63 - place).min(15) as u32;
            let zeros = match random.one_in(2) {
                true => random.below(most + 1),
                false => 0,
            } as usize;
            let size = 1 + random.below(largest) as usize;
            (zeros << 4 | size, place + zeros + 1)
        }
    }
}

/// Gives random values to the decoder of MSA1, and writes them.
struct Writer {
    random: Random,
    /// These can be too large before [`Writer::finish`].
    units: Vec<u32>,
    range: u32,
    /// How the next block is stored.
    way: Option<usize>,
    /// Where the next coefficient is, if the block has a transform.
    place: Option<usize>,
}

impl Writer {
    fn take(&mut self, start: u32, size: u32) {
        let at = self.units.len() - 4;
        for (unit, byte) in self.units[at..].iter_mut().zip(start.to_be_bytes()) {
            *unit += u32::from(byte);
        }
        self.range = size;
        while self.range < LEAST {
            self.range <<= 8;
            self.units.push(0);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for at in (1..self.units.len()).rev() {
            self.units[at - 1] += self.units[at] >> 8;
        }
        self.units.into_iter().map(|unit| unit as u8).collect()
    }
}

impl Coder for Writer {
    fn bits(&mut self, count: u32) -> u32 {
        let value = self.random.below(1 << count);
        let range = self.range >> count;
        self.take(value * range, range);
        value
    }

    fn symbol(&mut self, model: &mut Model) -> usize {
        let count = model.sums.len();
        let value = match (self.way.take(), &mut self.place) {
            (Some(way), _) => way,
            (None, Some(place)) if count == 256 => {
                let (value, next) = random_run(&mut self.random, *place, 10);
                *place = next;
                value
            }
            (None, place) => {
                *place = place.map(|_| 1);
                let value = self.random.below(0x8000);
                match self.random.one_in(2) {
                    true => value as usize % count,
                    false => model.sums.partition_point(|&sum| sum <= value) - 1,
                }
            }
        };
        let range = self.range >> 15;
        let start = model.sums[value] * range;
        let end = model.sums.get(value + 1);
        let end = end.map_or(self.range, |sum| sum * range);
        self.take(start, end - start);
        model.add(value);
        value
    }

    fn bit(&mut self, model: &mut BitModel) -> bool {
        let zero = model.zero * (self.range >> 13);
        let bit = self.random.one_in(2);
        match bit {
            true => self.take(zero, self.range - zero),
            false => self.take(0, zero),
        }
        model.add(bit);
        bit
    }

    fn check(&self) -> Result<()> {
        Ok(())
    }
}

fn random_quality(random: &mut Random) -> u8 {
    match random.one_in(4) {
        true => 100,
        false => 1 + random.below(100) as u8,
    }
}

fn write_msa1(random: &mut Random, size: (usize, usize), is_first: bool) -> Vec<u8> {
    let is_key = is_first || random.one_in(4);
    let mut part = (0, 0, size.0, size.1);
    if !is_first {
        let [x, y] = [size.0, size.1].map(|size| 2 * random.below(size as u32 / 2 - 7) as usize);
        let random = &mut *random;
        let [width, height] =
            [size.0 - x, size.1 - y].map(|size| 16 * (1 + random.below(size as u32 / 16) as usize));
        part = (x, y, width, height);
    }
    let quality = random_quality(random);
    let mut packet = (u32::from(!is_key) | random.below(4) << 8)
        .to_be_bytes()
        .to_vec();
    packet.extend(bytes(random, 6));
    for number in [part.0, part.1, part.2, part.3] {
        packet.extend((number as u16).to_be_bytes());
    }
    packet.extend(bytes(random, 4));
    packet.push(quality);
    packet.extend(bytes(random, 4));
    if !is_key && random.one_in(8) {
        return packet;
    }
    let mut writer = Writer {
        random: random.clone(),
        units: vec![0; 4],
        range: u32::MAX,
        way: None,
        place: None,
    };
    let mut picture = Picture::new(size.0, size.1, ChromaFormat::Yuv420, 3, 0).unwrap();
    let mut blocks = [0, 1, 2].map(|index| {
        let plane = &picture.planes[index];
        Blocks::new(quality, index > 0, plane.width, plane.height)
    });
    for y in 0..part.3 / 16 {
        for x in 0..part.2 / 16 {
            for (blocks, plane) in blocks.iter_mut().zip(&mut picture.planes) {
                // Blocks that stay the same need a picture before.
                let way = writer.random.below(5 - u32::from(is_first)) as usize;
                writer.way = Some(way);
                writer.place = (way == 2).then_some(1);
                blocks.read(&mut writer, plane, 0, (x, y)).unwrap();
            }
        }
    }
    *random = writer.random.clone();
    packet.extend(writer.finish());
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_msa1_matches_ffmpeg() {
    for_each_seed("msa1.avi", |seed, path| {
        let mut random = Random::new(seed);
        let size = [(); 2].map(|()| 16 * (1 + random.below(4)) as usize);
        let size = (size[0], size[1]);
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| write_msa1(&mut random, size, number == 0))
            .collect();
        let file = avi(*b"MSA1", size, &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Msa1, &file), ffmpeg(path, &[]))
    });
}

/// The codes with these lengths, in order.
fn list(lengths: &[u8]) -> Vec<(u32, u8, u16)> {
    let mut next = 0u32;
    let codes = lengths.iter().zip(0..).map(|(&length, value)| {
        let code = next >> (16 - length);
        next += 1 << (16 - length);
        (code, length, value)
    });
    codes.collect()
}

/// Writes a block with a transform.
fn write_transform(random: &mut Random, bits: &mut BitWriter, is_chroma: bool) {
    let most = if random.one_in(4) { 12 } else { 8 };
    let size = random.below(most);
    bits.code(&list(FIRST[usize::from(is_chroma)]), size as u16);
    bits.put(random.below(1 << size), size);
    let codes = mjpeg::usual_codes(is_chroma).unwrap();
    let mut place = 1;
    while place < 64 {
        let (value, next) = random_run(random, place, 10);
        place = next;
        bits.code(&codes, value as u16);
        let size = value as u32 & 15;
        bits.put(random.below(1 << size), size);
    }
}

fn write_mts2(
    random: &mut Random,
    codes: &[Codes; 2],
    size: (usize, usize),
    is_first: bool,
) -> Vec<u8> {
    let kind = match random.below(8) {
        _ if is_first => 0,
        0 => 0,
        1 => 2,
        _ => 1,
    };
    let quality = random_quality(random);
    let mut packet = Vec::new();
    for number in [size.0, size.1, random.below(1 << 16) as usize] {
        packet.extend((number as u16).to_be_bytes());
    }
    packet.extend([quality, kind]);
    if kind == 2 {
        return packet;
    }
    let mut bits = BitWriter::default();
    for _ in 0..size.0.div_ceil(16) * size.1.div_ceil(16) {
        if kind > 0 && random.one_in(3) {
            bits.put(0, 1);
        } else if random.one_in(2) {
            bits.put(2, 2);
            (0..4).for_each(|_| write_transform(random, &mut bits, false));
            (0..2).for_each(|_| write_transform(random, &mut bits, true));
        } else {
            bits.put(3, 2);
            // Everything is possible here. Only the size has to be known.
            let data = bytes(random, 1200);
            let mut reader = BitReader::new(&data);
            let mut picture = Picture::new(16, 16, ChromaFormat::Yuv444, 3, 0).unwrap();
            let mut state = State::new(codes, quality, 1);
            state.read_few(&mut reader, &mut picture.planes, 0).unwrap();
            reader.check().unwrap();
            let count = reader.position();
            let mut reader = BitReader::new(&data);
            (0..count).for_each(|_| bits.flag(reader.flag()));
        }
    }
    packet.extend(bits.bytes);
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mts2_matches_ffmpeg() {
    let codes = [false, true].map(|is_chroma| Codes::new(is_chroma).unwrap());
    for_each_seed("mts2.avi", |seed, path| {
        let mut random = Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(60) as usize);
        let size = (size[0], size[1]);
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| write_mts2(&mut random, &codes, size, number == 0))
            .collect();
        let file = avi(*b"MTS2", size, &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Mts2, &file), ffmpeg(path, &[]))
    });
}
