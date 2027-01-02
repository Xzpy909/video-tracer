//! Writes JPEG XS with random contents.

use std::ops::Range;
use std::path::Path;
use std::process::Command;

use super::Reader;
use super::header::Header;
use crate::Codec;
use crate::random::{BitWriter, Random, decode, for_each_seed};

/// A segment with its marker.
fn segment(marker: u8, contents: &[u8]) -> Vec<u8> {
    let size = (contents.len() as u16 + 2).to_be_bytes();
    [&[0xff, marker], &size[..], contents].concat()
}

/// How many ones are in the code for the number of bits of a group.
fn count_ones(value: i32, near: i32, cut: i32) -> i32 {
    let (below, difference) = (near - cut, value - near);
    if difference > below {
        difference + below
    } else if difference > 0 {
        2 * difference
    } else {
        // 0 has no ones.
        (-2 * difference - 1).max(0)
    }
}

fn write_count(bits: &mut BitWriter, ones: i32) {
    bits.put((1 << ones) - 1, ones as u32);
    bits.put(0, 1);
}

/// What the precincts have in common.
struct Shape {
    /// How many more bits groups have than those that are left out.
    loudness: u32,
    /// How often a group has none.
    silence: u32,
    /// Packets can choose whether the numbers of bits are stored as they are.
    has_raw_packets: bool,
    /// How many bytes without a meaning there can be.
    filler: u32,
}

/// The precinct above: the numbers of bits of its last rows, and how many bits were left out.
#[derive(Clone, Default)]
struct Above {
    counts: Vec<Vec<i32>>,
    cuts: Vec<i32>,
}

fn write_precinct(
    random: &mut Random,
    header: &Header,
    shape: &Shape,
    (column, row): (usize, usize),
    above: &mut Option<Above>,
) -> Vec<u8> {
    let quantization = random.below(14);
    let refined = random.below(header.bands.len() as u32);
    let cuts = header
        .bands
        .iter()
        .map(|band| band.cut(quantization, refined) as i32);
    let cuts: Vec<i32> = cuts.collect();
    let kinds: Vec<(bool, bool)> = (header.bands.iter())
        .map(|_| (random.one_in(2), above.is_some() && random.one_in(2)))
        .collect();
    let old = above.take();
    let mut now = Above {
        counts: vec![Vec::new(); header.bands.len()],
        cuts: cuts.clone(),
    };
    let is_all_raw = random.one_in(4);
    let most = ((1 << header.count_bits) - 1).min(31);
    let filler = |random: &mut Random| match random.one_in(4) {
        true => vec![0xa5; random.below(shape.filler + 1) as usize],
        false => Vec::new(),
    };
    let columns = |band: usize| -> Range<usize> { header.columns(&header.bands[band], column) };

    let mut packets = Vec::new();
    for packet in &header.packets {
        let rows = packet.iter().filter(|(band, line)| {
            let band = &header.bands[*band];
            row * band.rows + line < band.height
        });
        let rows: Vec<(usize, usize)> = rows.copied().collect();
        if rows.is_empty() {
            continue;
        }
        let (mut flags, mut coded) = (BitWriter::default(), BitWriter::default());
        let (mut raw, mut values) = (BitWriter::default(), BitWriter::default());
        let mut signs = BitWriter::default();
        for (band, line) in rows {
            let count = columns(band).len() / 4;
            let (has_flags, has_above) = kinds[band];
            let cut = cuts[band];
            let mut least = cut;
            let mut before = vec![0; count];
            if let (0, Some(old)) = (line, &old) {
                least = least.max(old.cuts[band]);
                before.clone_from(&old.counts[band]);
            } else if line > 0 {
                before.clone_from(&now.counts[band]);
            }
            let mut counts = Vec::new();
            for before in before.chunks(8) {
                let near = |before: i32| if has_above { before.max(least) } else { cut };
                let empty = |before| {
                    if header.is_empty_zero {
                        cut
                    } else {
                        near(before)
                    }
                };
                let is_empty = has_flags && random.one_in(3);
                if has_flags {
                    flags.flag(is_empty);
                }
                for &before in before {
                    if is_empty {
                        counts.push(empty(before));
                        continue;
                    }
                    let mut value = cut;
                    if !random.one_in(shape.silence) {
                        value += random.below(shape.loudness + 1) as i32;
                    }
                    // More is not for real samples, and decoders limit it in different ways.
                    let usual = (header.bits - header.fraction) as i32 + 4;
                    value = value.min(most).min(usual.max(cut));
                    // There are no codes for larger differences.
                    if random.one_in(3) || count_ones(value, near(before), cut) > 31 {
                        value = near(before);
                    }
                    write_count(&mut coded, count_ones(value, near(before), cut));
                    counts.push(value);
                }
            }
            for &count in &counts {
                raw.put(count as u32, header.count_bits);
                let rows = (count - cut).max(0) as u32;
                if rows == 0 {
                    continue;
                }
                if !header.has_own_signs {
                    values.put(random.below(16), 4);
                }
                let mut is_used = 0;
                for _ in 0..rows {
                    let row = random.below(16);
                    is_used |= row;
                    values.put(row, 4);
                }
                if header.has_own_signs {
                    (0..is_used.count_ones()).for_each(|_| signs.flag(random.one_in(2)));
                }
            }
            now.counts[band] = counts;
        }
        let is_long = flags.bytes.len() + coded.bytes.len() > raw.bytes.len();
        let is_raw = match shape.has_raw_packets {
            true => is_long || random.one_in(4),
            false => is_all_raw,
        };
        let (flags, counts) = match is_raw {
            true => (Vec::new(), raw.bytes),
            false => (flags.bytes, coded.bytes),
        };
        let values = [values.bytes, filler(random)].concat();
        let signs = match header.has_own_signs {
            true => [signs.bytes, filler(random)].concat(),
            false => Vec::new(),
        };
        let mut bits = BitWriter::default();
        bits.flag(is_raw);
        let sizes = match header.has_long_sizes {
            true => [20, 20, 15],
            false => [15, 13, 11],
        };
        for (size, count) in [&values, &counts, &signs].into_iter().zip(sizes) {
            bits.put(size.len() as u32, count);
        }
        packets.extend([bits.bytes, flags, counts, values, signs].concat());
    }
    packets.extend(filler(random));
    *above = Some(now);
    let mut bits = BitWriter::default();
    bits.put(packets.len() as u32, 24);
    bits.put(quantization, 8);
    bits.put(refined, 8);
    for (has_flags, has_above) in kinds {
        bits.flag(has_flags);
        bits.flag(has_above);
    }
    [bits.bytes, packets].concat()
}

/// A random number below the first of two ends, once in `n` times, and else below the other.
fn rarely(random: &mut Random, n: u32, rare: u32, usual: u32) -> u32 {
    let end = if random.one_in(n) { rare } else { usual };
    random.below(end)
}

/// A picture with everything that this decoder knows.
fn write(seed: u64) -> Vec<u8> {
    let random = &mut Random::new(seed);
    let split = 1 + rarely(random, 3, 8, 5);
    let down = rarely(random, 3, split.min(6) + 1, split.min(2) + 1);
    let count = [1, 2, 3, 3, 3, 4, 4][random.below(7) as usize] as usize;
    let small = match count {
        3 | 4 => [(1, 1), (1, 1), (2, 1), (2, 2), (1, 2), (4, 1), (4, 4)][random.below(7) as usize],
        _ => (1, 1),
    };
    let small = if small.1 > 1 << down { (1, 1) } else { small };
    let has_differences = count > 2 && small == (1, 1) && random.one_in(2);
    let most_whole = if has_differences { count - 2 } else { count };
    let whole = match count > 3 && random.one_in(2) {
        true => random.below(most_whole as u32) as usize,
        false => 0,
    };
    // Components that are not split have as many samples as the picture.
    let small = if whole > 1 { (1, 1) } else { small };
    let is_sensor = count == 4 && small == (1, 1) && !has_differences && random.one_in(2);
    let has_prediction = is_sensor && !random.one_in(4);

    let depth = 8 + random.below(9);
    let has_all_bits = random.one_in(3);
    let curve = if has_all_bits { 0 } else { random.below(3) };
    let (bits, fraction) = match (has_all_bits, curve) {
        (true, _) => (depth, 0),
        (false, 0) => (20, 8),
        _ => [(18, 6), (20, 8)][random.below(2) as usize],
    };
    let least = (small.0 << split, small.1 << down);
    let mut width = least.0 + rarely(random, 8, 700, 100);
    let height = least.1.max(2) + random.below(70);
    let column = if random.one_in(2) {
        1 + random.below(2)
    } else {
        0
    };
    let rest = width % (8 * column * least.0).max(1);
    if column > 0 && rest < least.0 {
        width -= rest;
        width = width.max(8 * column * least.0);
    }

    let has_raw_packets = random.one_in(2);
    let mut flags = BitWriter::default();
    flags.flag(random.one_in(3));
    flags.flag(has_raw_packets);
    flags.put(random.below(2), 2);
    flags.put(random.below(2), 2);
    flags.put(random.below(2), 2);

    let features = [
        false,
        has_prediction,
        curve == 1,
        curve == 2,
        small.1 > 1,
        whole > 0,
        has_all_bits,
        false,
        has_raw_packets,
    ];
    let mut abilities = BitWriter::default();
    features.iter().for_each(|&feature| abilities.flag(feature));
    let mut abilities = abilities.bytes;
    while abilities.last() == Some(&0) {
        abilities.pop();
    }

    let count_bits = if random.one_in(3) { 5 } else { 4 };
    let slice = 1 + random.below(6);
    let mut picture = vec![0; 8];
    for number in [width, height, column, slice] {
        picture.extend((number as u16).to_be_bytes());
    }
    picture.extend([count as u8, 4, 8, bits as u8]);
    picture.extend([
        (fraction << 4 | count_bits) as u8,
        match has_prediction {
            true => 3,
            false => has_differences.into(),
        },
    ]);
    picture.push((split << 4 | down) as u8);
    picture.extend(flags.bytes);
    let channels = (0..count).flat_map(|number| {
        let own = match has_all_bits || random.one_in(2) {
            true => depth,
            false => 8 + random.below(9),
        };
        let scale = if matches!(number, 1 | 2) {
            small
        } else {
            (1, 1)
        };
        [own as u8, (scale.0 << 4 | scale.1) as u8]
    });
    let channels: Vec<u8> = channels.collect();
    let mut stream = [
        vec![0xff, 0x10],
        segment(0x50, &abilities),
        segment(0x12, &picture),
        segment(0x13, &channels),
    ]
    .concat();
    if whole > 0 {
        stream.extend(segment(0x17, &[whole as u8]));
    }
    match curve {
        0 => {}
        1 => {
            let offset = [1, random.below(0x10000) as u16][random.below(2) as usize];
            stream.extend(segment(0x16, &[&[1], &offset.to_be_bytes()[..]].concat()));
        }
        _ => {
            let first = 1 + random.below(1 << (bits - 1));
            let second = first + 1 + random.below((1 << bits) - 1 - first);
            let power = 1 + random.below(4) as u8;
            let numbers = [first.to_be_bytes(), second.to_be_bytes()].concat();
            stream.extend(segment(0x16, &[&[2], &numbers[..], &[power]].concat()));
        }
    }
    if has_prediction {
        let rows = if random.one_in(2) { 0 } else { 3 };
        let weights = random.below(4) << 4 | random.below(4);
        stream.extend(segment(0x18, &[rows, weights as u8]));
    }
    if is_sensor {
        let patterns = [
            [0, 0, 1, 0, 0, 1, 1, 1],
            [1, 1, 1, 0, 0, 1, 0, 0],
            [1, 0, 0, 0, 1, 1, 0, 1],
            [0, 1, 0, 0, 1, 1, 1, 0],
        ];
        let pattern = patterns[random.below(4) as usize];
        stream.extend(segment(0x19, &pattern.map(|half| [half << 7, 0]).concat()));
    }
    if random.one_in(4) {
        stream.extend(segment(0x15, &[0, 1, b'x']));
    }

    // The decoder knows how many bands there are.
    let weights: Vec<u8> = (0..400)
        .map(|place| match place % 2 {
            0 => [0, random.below(4), random.below(16)][random.below(3) as usize] as u8,
            _ => random.below(40) as u8,
        })
        .collect();
    let all = [&stream[2..], &segment(0x14, &weights), &[0xff, 0x20]].concat();
    let header = Header::read(&mut Reader(&all)).unwrap();
    stream.extend(segment(0x14, &weights[..2 * header.bands.len()]));

    let shape = Shape {
        loudness: 1 + rarely(random, 6, 16, 7),
        silence: 1 + random.below(6),
        has_raw_packets,
        filler: if random.one_in(3) { 5 } else { 0 },
    };
    let columns = header.width.div_ceil(header.precinct.0);
    let rows = header.height.div_ceil(header.precinct.1);
    let mut above = vec![None; columns];
    for row in 0..rows {
        if row.is_multiple_of(header.slice) {
            let number = (row / header.slice) as u16;
            stream.extend(segment(0x20, &number.to_be_bytes()));
            above.fill(None);
        }
        for (column, above) in above.iter_mut().enumerate() {
            stream.extend(write_precinct(
                random,
                &header,
                &shape,
                (column, row),
                above,
            ));
        }
    }
    stream.extend([0xff, 0x11]);
    stream
}

/// Decodes a file with another decoder, which writes the planes as this library has them.
fn reference(program: &str, path: &Path) -> Vec<u8> {
    let output = Command::new(program).arg(path).output().unwrap();
    let messages = String::from_utf8_lossy(&output.stderr);
    assert!(messages.is_empty(), "{}: {messages}", path.display());
    output.stdout
}

#[test]
#[ignore = "needs another decoder"]
fn random_jpeg_xs_matches_the_reference() {
    // It is no part of common systems.
    let Ok(program) = std::env::var("TRACER_JPEG_XS") else {
        return println!("TRACER_JPEG_XS does not name a program to compare with");
    };
    for_each_seed("jxs", |seed, path| {
        let stream = write(seed);
        std::fs::write(path, &stream).unwrap();
        (decode(Codec::JpegXs, &stream), reference(&program, path))
    });
}
