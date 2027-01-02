//! Writes videos with random contents.

use super::huffman;
use crate::Codec;
use crate::old::{SmallBits, bytes, unpack};
use crate::random::{Random, add_index, avi, decode_avi, ffmpeg, for_each_seed};

/// Writes a value with its length. 0 has no such code.
fn put_value(bits: &mut SmallBits, value: i32) {
    const STARTS: [(u32, u32); 11] = [
        (1, 3),
        (5, 3),
        (2, 4),
        (6, 4),
        (10, 4),
        (14, 4),
        (3, 4),
        (7, 4),
        (11, 4),
        (15, 5),
        (31, 5),
    ];
    let length = value.unsigned_abs().ilog2();
    let (code, count) = STARTS[length as usize];
    bits.put(code, count);
    let value = match value {
        0.. => value,
        _ => -value - (1 << length),
    };
    bits.put(value as u32, length + 1);
}

/// Writes up to this many zeros, and returns how many.
fn put_zeros(random: &mut Random, bits: &mut SmallBits, is_mixed: bool, most: usize) -> usize {
    let most = random.below(most.min(1 << 16) as u32);
    if !is_mixed {
        let (code, count) = [(0, 4), (4, 10)][usize::from(most > 15 || random.one_in(5))];
        bits.put(code, 3);
        bits.put(most.min((1 << count) - 1), count);
        return 1 + most.min((1 << count) - 1) as usize;
    }
    if most == 0 && random.one_in(2) {
        bits.put(0, 3);
        return 1;
    }
    bits.put(4, 3);
    let zeros = match most {
        2..=15 if random.below(4) > 0 => {
            bits.put(most, 4);
            most
        }
        0..1024 if random.below(4) > 0 => {
            bits.put(0, 4);
            bits.put(most, 10);
            most
        }
        _ => {
            bits.put(1, 4);
            bits.put(most, 16);
            most
        }
    };
    1 + zeros as usize
}

/// One of the values that `put_value` can write, mostly a small one.
fn value(random: &mut Random) -> i32 {
    let most = [3, 3, 20, 20, 20, 2047][random.below(6) as usize];
    let value = 1 + random.below(most) as i32;
    if random.one_in(2) { -value } else { value }
}

/// Writes the blocks of a plane. `needs_values` tells which ones must have something, because
/// nothing else is known for them.
fn plane(
    random: &mut Random,
    columns: usize,
    is_mixed: bool,
    is_key: bool,
    needs_values: &[bool],
) -> Vec<u8> {
    let mut bits = SmallBits::default();
    let count = 64 * needs_values.len();
    // Which value of which block comes at a place.
    let find = |place: usize| match is_mixed {
        true => {
            let (row, rest) = (place / (64 * columns), place % (64 * columns));
            (row * columns + rest % columns, rest / columns)
        }
        false => (place / 64, place % 64),
    };
    let is_needed = |place: usize| {
        let (block, number) = find(place);
        number == 0 && needs_values[block]
    };
    let (mut place, mut average) = (0, 0);
    let density = 1 + random.below(12);
    while place < count {
        if is_needed(place) || random.one_in(density) {
            let mut value = value(random);
            if is_key && find(place).1 == 0 {
                // So that not everything is black or white.
                value = (1 + random.below(20) as i32) * if average > 0 { -1 } else { 1 };
                average += value;
            }
            put_value(&mut bits, value);
            place += 1;
        } else {
            let most = (place..count).take_while(|&place| !is_needed(place));
            let most = most
                .take([1, 20, 70, 700][random.below(4) as usize])
                .count();
            place += put_zeros(random, &mut bits, is_mixed, most);
        }
    }
    bits.bytes
}

/// Writes how blocks moved. A block of 16 columns and rows that does not come from the last
/// picture is marked in the list that is returned.
fn motion(random: &mut Random, (width, height): (usize, usize)) -> (Vec<u8>, Vec<bool>) {
    let (columns, rows) = (width / 16, height / 16);
    let most = [3, 40, 2000][random.below(3) as usize];
    let mut vectors = Vec::new();
    for number in 0..columns * rows {
        let (left, above) = (number % columns * 16, (rows - 1 - number / columns) * 16);
        let mut pick = |before: usize, after: usize| {
            let low = before.min(most) as i32;
            random.below(low as u32 + after.min(most) as u32 + 1) as i32 - low
        };
        // Vectors point to the top.
        let x = pick(left, width - 16 - left).max(-32);
        let y = -pick(above, height - 16 - above);
        vectors.push(match random.below(6) {
            0 => (-33 - random.below(2000) as i32, y),
            1 | 2 => (0, 0),
            _ => (x, y),
        });
    }
    let mut bits = SmallBits::default();
    let mut put = |values: Vec<i32>| {
        let mut number = 0;
        while number < values.len() {
            let zeros = values[number..].iter().take_while(|&&value| value == 0);
            number += match zeros.count() {
                0 => {
                    put_value(&mut bits, values[number]);
                    1
                }
                zeros => put_zeros(random, &mut bits, true, zeros),
            };
        }
    };
    put(vectors.iter().map(|vector| vector.0).collect());
    put(vectors.iter().map(|vector| vector.1).collect());
    // There is always a part of a byte after them.
    bits.put(0, 1);
    let is_new = vectors.iter().map(|vector| vector.0 < -32).collect();
    (bits.bytes, is_new)
}

fn blocks(random: &mut Random, size: (usize, usize), is_key: bool) -> Vec<u8> {
    let (width, height) = size;
    let (is_mixed, has_motion) = (random.one_in(2), random.one_in(2));
    let (columns, rows) = (width / 16, height / 16);
    let (vectors, is_new) = match has_motion && !is_key {
        true => motion(random, size),
        false => (Vec::new(), vec![false; columns * rows]),
    };
    let quality = [0, 50, 100, 80, random.below(101)][random.below(5) as usize];
    let planes = [0, 2, 1].map(|number| {
        if number > 0 {
            return plane(random, columns, is_mixed, is_key, &is_new);
        }
        let is_new: Vec<bool> = (0..4 * columns * rows)
            .map(|block| is_new[block / (4 * columns) * columns + block % (2 * columns) / 2])
            .collect();
        plane(random, 2 * columns, is_mixed, is_key, &is_new)
    });
    let sign = |side: usize, is_negative| match is_negative {
        true => -(side as i32),
        false => side as i32,
    };
    let sizes = planes.each_ref().map(|plane| plane.len() as i32);
    let numbers = [
        sign(width, has_motion),
        sign(height, is_mixed),
        quality as i32,
    ];
    let numbers = numbers.into_iter().chain(sizes).flat_map(i32::to_le_bytes);
    [numbers.collect(), vectors, planes.concat()].concat()
}

fn plain(random: &mut Random, count: usize, is_key: bool) -> Vec<u8> {
    if is_key {
        return bytes(random, count);
    }
    let mut data = Vec::new();
    for _ in 0..random.below(count as u32 / 2 + 2) {
        if random.one_in(2) {
            data.extend((random.below(40) | 0x77 << 24).to_le_bytes());
        }
        match random.one_in(4) {
            true => data.extend([0; 4]),
            false => data.extend(bytes(random, 4)),
        }
    }
    data.truncate(data.len().saturating_sub(random.below(4) as usize));
    data
}

/// Packs bytes with random codes.
fn pack(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut used: Vec<u8> = data.to_vec();
    used.extend(bytes(random, 2 + random.clone().below(20) as usize));
    used.extend([0, 1]);
    used.sort_unstable();
    used.dedup();
    let has_list = random.one_in(2);
    let longest = match has_list {
        true => 8,
        false => 8 + random.below(20),
    };
    let mut leaves = vec![0];
    while leaves.len() < used.len() {
        let place = random.below(leaves.len() as u32) as usize;
        if leaves[place] < longest {
            leaves[place] += 1;
            leaves.push(leaves[place]);
        }
    }
    let mut lengths = [0; 256];
    for &byte in &used {
        let place = random.below(leaves.len() as u32) as usize;
        lengths[usize::from(byte)] = leaves.swap_remove(place) as u8;
    }
    let mut list = lengths.to_vec();
    list.sort_unstable();
    list.dedup();
    let has_list = has_list && list.len() <= 8;

    let mut bits = SmallBits::default();
    bits.put(data.len() as u32, 32);
    bits.put(has_list.into(), 1);
    let is_long = lengths.iter().any(|&length| length > 15) || random.one_in(2);
    bits.put(is_long.into(), 1);
    let count = 4 + u32::from(is_long);
    if has_list {
        bits.put(list.len() as u32 - 1, 3);
        list.iter()
            .for_each(|&length| bits.put(length.into(), count));
        for length in &lengths {
            bits.put(
                list.iter().position(|other| other == length).unwrap() as u32,
                3,
            );
        }
    } else {
        lengths
            .iter()
            .for_each(|&length| bits.put(length.into(), count));
    }
    let codes = huffman::make_codes(&lengths).unwrap();
    for &byte in data {
        let byte = usize::from(byte);
        bits.put(codes[byte], lengths[byte].into());
    }
    bits.bytes
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_amuse_graphics_matches_ffmpeg() {
    for_each_seed("amuse.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let version = random.below(8) as u8;
        let is_plain = matches!(version, 4 | 5);
        let [width, height] = [(); 2].map(|()| 1 + random.below(70) as usize);
        let size = match version {
            5 => (width.next_multiple_of(2), height.next_multiple_of(2)),
            _ => (width, height),
        };
        // More than is shown.
        let mut whole = |side: usize| (side + random.below(20) as usize).next_multiple_of(16);
        let coded = (whole(width), whole(height));
        let keys: Vec<bool> = (0..1 + random.below(5))
            .map(|number| number == 0 || random.one_in(5))
            .collect();
        let packets = keys.iter().map(|&is_key| {
            let mut contents = match version {
                4 => plain(random, 3 * size.0 * size.1, is_key),
                5 => plain(random, size.0 * size.1 / 4 * 6, is_key),
                _ => blocks(random, coded, is_key),
            };
            let is_packed =
                version > 1 && random.one_in(2) && contents.len() <= 9 * size.0 * size.1 + 10000;
            if is_packed {
                contents = pack(random, &contents);
            } else if is_plain {
                contents.splice(0..0, [1, 2, 3, 4]);
            }
            let header = [is_packed.into(), contents.len() as u32];
            [&header.map(u32::to_le_bytes).concat(), &contents[..]].concat()
        });
        let packets: Vec<Vec<u8>> = packets.collect();
        let name = [b'A', b'G', b'M', b'0' + version];
        let file = add_index(avi(name, size, &[], &packets), keys);
        std::fs::write(path, &file).unwrap();
        let options = [
            "-cpuflags",
            "0",
            "-idct",
            "simple",
            "-flags",
            "+bitexact+unaligned",
        ];
        let mut expected = ffmpeg(path, &options);
        if version == 4 {
            expected = unpack(&expected, size.0 * size.1, "bgr24");
        }
        (decode_avi(Codec::AmuseGraphics, &file), expected)
    });
}
