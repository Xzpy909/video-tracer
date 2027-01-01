//! Compares random frames with FFmpeg, which has no encoder for this format.

use std::fs;

use crate::Codec;
use crate::random::{BitWriter, Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

use super::coder::Coder;
use super::read_runs;

/// Writes how many bits a number has, and the number.
fn write_number(bits: &mut BitWriter, number: u32) {
    let count = (number + 1).ilog2();
    let mut rest = count + 1;
    let mut weights = vec![1, 2];
    while weights[weights.len() - 1] <= rest {
        weights.push(weights[weights.len() - 1] + weights[weights.len() - 2]);
    }
    weights.retain(|&weight| weight <= rest);
    let mut code = vec![true];
    for &weight in weights.iter().rev() {
        code.push(weight <= rest);
        if weight <= rest {
            rest -= weight;
        }
    }
    code.iter().rev().for_each(|&bit| bits.flag(bit));
    bits.put(number + 1 - (1 << count), count);
}

/// Writes how often each value occurs.
fn write_frequencies(random: &mut Random) -> Vec<u8> {
    let mut frequencies = [0; 256];
    let size = 1 + random.below(18);
    // There have to be two values, and one of them in the first half.
    frequencies[random.below(128) as usize] = 1 + random.below(1 << size);
    for _ in 0..=random.below(400) {
        let size = random.below(size + 1).min(14);
        frequencies[random.below(256) as usize] = 1 + random.below(1 << size);
    }
    if random.one_in(2) {
        // Zeros occur the most often in real files.
        frequencies[0] = 1 + random.below(1 << 18);
    }
    let mut bits = BitWriter::default();
    let mut value = 0;
    while value < 256 {
        write_number(&mut bits, frequencies[value]);
        value += 1;
        if frequencies[value - 1] == 0 {
            let rest = frequencies[value..].iter();
            let zeros = rest.take_while(|&&frequency| frequency == 0).count();
            let zeros = random.below(zeros as u32 + 1);
            write_number(&mut bits, zeros);
            value += zeros as usize;
        }
    }
    bits.bytes
}

/// Writes a plane. Any bytes stand for some samples.
fn write_plane(random: &mut Random, samples: usize) -> Vec<u8> {
    let mut noise = |count: usize| (0..count).map(|_| random.below(256) as u8).collect();
    let (plain, payload): (Vec<u8>, Vec<u8>) = (noise(samples), noise(8 * samples + 16));
    match random.below(10) {
        0 => return vec![0xff, random.below(256) as u8],
        1 => return [vec![4], plain].concat(),
        _ => {}
    }
    loop {
        let zeros = random.below(4) as usize;
        let mut contents = write_frequencies(random);
        contents.extend(&payload[random.below(16) as usize..]);
        let Ok(mut coder) = Coder::new(&contents) else {
            continue;
        };
        let mut data = vec![zeros as u8];
        if zeros > 0 {
            // FFmpeg goes on with a run in the next plane if it is too long.
            let mut room = vec![0; samples];
            if read_runs(&mut room, zeros, || coder.next()) != Ok(0) {
                continue;
            }
            let start = u32::from_le_bytes(contents[..4].try_into().unwrap());
            if (start as usize) < samples || random.one_in(2) {
                data.extend(random.below(samples as u32).to_le_bytes());
            }
        }
        data.extend(contents);
        return data;
    }
}

fn write_frame(random: &mut Random, kind: u8, planes: &[usize]) -> Vec<u8> {
    let mut data = vec![kind];
    if [5, 6, 9].contains(&kind) {
        data.extend((0..12).map(|_| random.below(256) as u8));
        return data;
    }
    let mut contents = Vec::new();
    for (index, &samples) in planes.iter().enumerate() {
        if index > 0 {
            let place = 4 * (planes.len() - 1) + 1 + contents.len();
            data.extend((place as u32).to_le_bytes());
        }
        contents.extend(write_plane(random, samples));
    }
    [data, contents].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_frames_match_ffmpeg() {
    for_each_seed("lagarith.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let [mut width, height] = [0; 2].map(|_| 1 + random.below(50) as usize);
        let (bits, kinds): (usize, &[u8]) = match random.below(4) {
            0 => (24, &[2, 4, 4, 4, 5, 6]),
            1 => (32, &[8, 8, 8, 5, 6, 9]),
            2 => (16, &[3]),
            _ => (12, &[10]),
        };
        if bits == 16 {
            width = 4 + width / 2 * 2;
        }
        let luma = width * height;
        let planes = match bits {
            24 => vec![luma; 3],
            32 => vec![luma; 4],
            16 => vec![luma, luma / 2, luma / 2],
            _ => {
                let chroma = width.div_ceil(2) * height.div_ceil(2);
                vec![luma, chroma, chroma]
            }
        };
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let kind = kinds[random.below(kinds.len() as u32) as usize];
                write_frame(random, kind, &planes)
            })
            .collect();
        let file = avi_with_depth(*b"LAGS", bits, (width, height), &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(Codec::Lagarith, &file), ffmpeg(path, &[]))
    });
}
