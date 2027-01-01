//! Writes videos with random contents and compares all frames with FFmpeg.
//!
//! Coefficients stay small. Where numbers of 16 bits overflow, FFmpeg differs from the
//! specification, and with vector code also from itself.

use std::fs;

use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

use super::blocks::{LONGEST_RUN, Layout, MODE_ORDERS, MODES, Mode, luma_blocks};
use super::headers::Info;
use super::{vp3, vp4};

type Codes = Vec<(u32, u8, u16)>;

fn start_header(kind: u8) -> BitWriter {
    let mut bits = BitWriter::default();
    bits.bytes.push(kind);
    bits.bytes.extend(b"theora");
    bits
}

fn write_info(random: &mut Random) -> Vec<u8> {
    let mut bits = start_header(0x80);
    bits.put(0x03_02_01, 24);
    // Now and then there are enough blocks for the longest runs.
    let size = match random.one_in(40) {
        true => [30, 24],
        false => [2, 1].map(|least| least + random.below(8)),
    };
    for size in size {
        bits.put(size, 16);
    }
    // FFmpeg refuses pictures that are less than 18 pixels wide.
    let hidden = [15, 16].map(|end| random.below(2) * random.below(end));
    bits.put(16 * size[0] - hidden[0], 24);
    bits.put(16 * size[1] - hidden[1], 24);
    for hidden in hidden {
        bits.put(random.below(hidden + 1), 8);
    }
    // The frame rate, the shape of a sample, the color space, the bit rate, a hint about
    // the quality, and how far key frames are apart.
    for (value, count) in [
        (25, 32),
        (1, 32),
        (0, 24),
        (0, 24),
        (0, 8),
        (0, 24),
        (0, 6),
        (0, 5),
    ] {
        bits.put(value, count);
    }
    bits.put([0, 2, 3][random.below(3) as usize], 2);
    bits.put(0, 3);
    bits.bytes
}

/// Makes codes for a few tokens. There is always one that ends a block, and one that is
/// possible everywhere.
fn random_codes(random: &mut Random) -> Codes {
    let mut tokens: Vec<u16> = (0..32).collect();
    for i in (1..32).rev() {
        tokens.swap(i, random.below(i as u32 + 1) as usize);
    }
    tokens.retain(|token| ![0, 9].contains(token));
    tokens.truncate(random.below(31) as usize);
    tokens.extend([0, 9]);
    let mut codes = vec![(0, 0, tokens[0])];
    for &token in &tokens[1..] {
        let place = random.below(codes.len() as u32) as usize;
        let (code, length, first) = codes[place];
        codes[place] = (code << 1, length + 1, first);
        codes.push((code << 1 | 1, length + 1, token));
    }
    codes
}

fn write_tree(bits: &mut BitWriter, codes: &Codes, code: u32, length: u8) {
    let leaf = codes.iter().find(|leaf| (leaf.0, leaf.1) == (code, length));
    bits.flag(leaf.is_some());
    match leaf {
        Some(&(_, _, token)) => bits.put(token.into(), 5),
        None => {
            write_tree(bits, codes, code << 1, length + 1);
            write_tree(bits, codes, code << 1 | 1, length + 1);
        }
    }
}

fn write_tables(random: &mut Random) -> (Vec<u8>, Vec<Codes>) {
    let mut bits = start_header(0x82);
    let size = random.below(8);
    bits.put(size, 3);
    for _ in 0..64 {
        bits.put(random.below(1 << size), size);
    }
    for _ in 0..2 {
        let size = 1 + random.below(4);
        bits.put(size - 1, 4);
        for _ in 0..64 {
            bits.put(random.below(1 << size), size);
        }
    }
    let count = 2 + random.below(6);
    let length = |most: u32| 32 - most.leading_zeros();
    bits.put(count - 1, 9);
    for _ in 0..64 * count {
        bits.put(random.below(256), 8);
    }
    for index in 0..6 {
        if index > 0 {
            let is_new = random.one_in(2);
            bits.flag(is_new);
            if !is_new {
                if index >= 3 {
                    bits.flag(random.one_in(2));
                }
                continue;
            }
        }
        let mut quality = 0;
        while quality < 63 {
            bits.put(random.below(count), length(count - 1));
            let size = loop {
                let size = 1 + random.below(63 - quality);
                // FFmpeg takes another number of bits after these.
                if !(64 - (quality + size)).is_power_of_two()
                    && !(63 - (quality + size)).is_power_of_two()
                    || quality + size == 63
                {
                    break size;
                }
            };
            bits.put(size - 1, length(62 - quality));
            quality += size;
        }
        bits.put(random.below(count), length(count - 1));
    }
    let codes: Vec<_> = (0..80).map(|_| random_codes(random)).collect();
    for codes in &codes {
        write_tree(&mut bits, codes, 0, 0);
    }
    (bits.bytes, codes)
}

/// Writes the first bit, and then the length of each run.
fn write_runs(bits: &mut BitWriter, values: &[bool], is_long: bool, is_vp3: bool) {
    let ones = |bits: &mut BitWriter, count: u32, most: u32| {
        bits.put((1 << count) - 1, count);
        if count < most {
            bits.flag(false);
        }
    };
    let ranges: &[(u32, u32)] = match is_long {
        true => &[(1, 0), (2, 1), (4, 1), (6, 2), (10, 3), (18, 4), (34, 12)],
        false => &[(1, 1), (3, 1), (5, 1), (7, 2), (11, 2), (15, 4)],
    };
    let mut has_bit = true;
    for run in values.chunk_by(|a, b| a == b) {
        for run in run.chunks(LONGEST_RUN as usize) {
            if has_bit {
                bits.flag(run[0]);
            }
            let length = run.len() as u32;
            let index = ranges.partition_point(|&(first, _)| first <= length) - 1;
            ones(bits, index as u32, ranges.len() as u32 - 1);
            bits.put(length - ranges[index].0, ranges[index].1);
            has_bit = is_long && length == LONGEST_RUN && !is_vp3;
        }
    }
}

fn write_component(bits: &mut BitWriter, value: i32, has_fixed_length: bool) {
    let size = value.unsigned_abs();
    if has_fixed_length {
        bits.put(size, 5);
        bits.flag(value < 0);
        return;
    }
    match size {
        0 => return bits.put(0, 3),
        1 => return bits.put(if value < 0 { 2 } else { 1 }, 3),
        2 | 3 => bits.put(size + 1, 3),
        4..8 => bits.put(5 << 2 | (size - 4), 5),
        8..16 => bits.put(6 << 3 | (size - 8), 6),
        _ => bits.put(7 << 4 | (size - 16), 7),
    }
    bits.flag(value < 0);
}

/// Writes how the macroblocks are predicted.
fn write_predictions(
    random: &mut Random,
    bits: &mut BitWriter,
    layout: &Layout,
    is_coded: &[bool],
) {
    let scheme = random.below(8);
    bits.put(scheme, 3);
    let mut order = MODES;
    match scheme {
        0 => {
            for i in (1..8).rev() {
                order.swap(i, random.below(i as u32 + 1) as usize);
            }
            for mode in MODES {
                let place = order.iter().position(|&other| other == mode);
                bits.put(place.unwrap() as u32, 3);
            }
        }
        7 => {}
        _ => order = MODE_ORDERS[scheme as usize - 1],
    }
    let blocks = |place| luma_blocks(place, layout.planes[0].width);
    let count = |place| {
        blocks(place)
            .iter()
            .filter(|&&block| is_coded[block])
            .count()
    };
    let mut modes = Vec::new();
    for &place in &layout.macroblocks {
        let count = count(place);
        if count == 0 {
            continue;
        }
        let number = random.below(8);
        let mode = order[number as usize];
        match scheme {
            7 => bits.put(number, 3),
            _ => {
                bits.put((1 << number) - 1, number);
                if number < 7 {
                    bits.flag(false);
                }
            }
        }
        modes.push((mode, count));
    }
    if layout.is_vp4 {
        return write_near_vectors(random, bits, &modes);
    }
    let count = |&(mode, count)| match mode {
        Mode::Vector | Mode::GoldenVector => 1,
        Mode::FourVectors => count,
        _ => 0,
    };
    let vectors: usize = modes.iter().map(count).sum();
    let has_fixed_length = random.one_in(2);
    bits.flag(has_fixed_length);
    for _ in 0..2 * vectors {
        write_component(bits, random.signed(31), has_fixed_length);
    }
}

/// Writes vectors for VP4, where the codes depend on an earlier vector.
fn write_near_vectors(random: &mut Random, bits: &mut BitWriter, modes: &[(Mode, usize)]) {
    let codes = vp4::VECTORS.map(|codes| codes.map(|codes| fixed_codes(&codes)));
    let mut write = |near: [i32; 2]| {
        let mut vector = [0; 2];
        for ((part, near), codes) in vector.iter_mut().zip(near).zip(&codes) {
            *part = random.signed(31);
            let kind = [1, 2, 4, 8, 16, 24].partition_point(|&least| least <= near.abs());
            let value = if near < 0 { -*part } else { *part };
            bits.code(&codes[kind], (value + 31) as u16);
        }
        vector
    };
    let [mut last, mut second_last, mut last_golden] = [[0; 2]; 3];
    for &(mode, count) in modes {
        match mode {
            Mode::Vector => (last, second_last) = (write(last), last),
            Mode::GoldenVector => last_golden = write(last_golden),
            Mode::SecondLastVector => (last, second_last) = (second_last, last),
            Mode::FourVectors => {
                second_last = last;
                for _ in 0..count {
                    last = write(second_last);
                }
            }
            _ => {}
        }
    }
}

/// Writes which blocks are coded in VP4.
fn write_patterns(random: &mut Random, bits: &mut BitWriter, layout: &Layout) -> [Vec<bool>; 3] {
    let orders = [
        &layout.macroblocks,
        &layout.chroma_macroblocks,
        &layout.chroma_macroblocks,
    ];
    let mut kind = 0;
    let rarity = [1, 3, 200][random.below(3) as usize];
    let kinds: Vec<_> = (0..orders.iter().map(|order| order.len()).sum())
        .map(|_| {
            if random.one_in(rarity) {
                kind = random.below(3);
            }
            kind
        })
        .collect();
    let mut write_flags = |flags: Vec<bool>| {
        let Some(&first) = flags.first() else {
            return;
        };
        bits.flag(first);
        for run in flags.chunk_by(|a, b| a == b) {
            let mut left = run.len() as u32 - 1;
            while left >= 256 {
                bits.put(0x1ff, 9);
                left -= 256;
            }
            if left == 0 {
                bits.flag(false);
                continue;
            }
            let count = left.ilog2();
            bits.put((1 << (count + 2)) - 2, count + 2);
            bits.put(left - (1 << count), count);
        }
    };
    write_flags(kinds.iter().map(|&kind| kind == 2).collect());
    let others = kinds.iter().filter(|&&kind| kind != 2);
    write_flags(others.map(|&kind| kind == 1).collect());

    let mut kinds = kinds.into_iter();
    let mut set = 0;
    [0, 1, 2].map(|plane| {
        let order = orders[plane];
        let layout = &layout.planes[plane];
        let mut is_coded = vec![false; layout.order.len()];
        for (&(x, y), kind) in order.iter().zip(&mut kinds) {
            let pattern = match kind {
                0 => 0,
                1 => {
                    let index = random.below(14) as usize;
                    let (code, length) = vp4::PATTERNS[set][index];
                    bits.put(code, length.into());
                    set = vp4::NEXT_PATTERNS[index];
                    index + 1
                }
                _ => 15,
            };
            for block in 0..4 {
                let (x, y) = (2 * x + block % 2, 2 * y + block / 2);
                if x < layout.width && y < layout.height {
                    is_coded[y * layout.width + x] = pattern & (8 >> block) > 0;
                }
            }
        }
        is_coded
    })
}

/// Writes coefficients for VP4, where each block has all of its own together.
fn write_blocks(random: &mut Random, bits: &mut BitWriter, codes: &[Codes], coded: [usize; 3]) {
    let sets = [0; 4].map(|_| {
        let set = random.below(16);
        bits.put(set, 4);
        set as usize
    });
    let rarity = 1 + random.below(24);
    let has_large = random.one_in(4) && rarity < 3;
    for (plane, count) in coded.into_iter().enumerate() {
        let kind = plane.min(1);
        let mut ends = [0; 64];
        for _ in 0..count {
            let mut place = 0;
            while place < 64 {
                if ends[place] > 0 {
                    ends[place] -= 1;
                    break;
                }
                let group = [1, 6, 15, 28].partition_point(|&first| first <= place);
                let codes = &codes[16 * group + sets[if place > 0 { 2 + kind } else { kind }]];
                let token = random_token(random, codes, place, rarity, has_large);
                bits.code(codes, token);
                let (count, zeros) = write_token(random, bits, token);
                ends[place] = count;
                if count == 0 {
                    place += zeros + 1;
                }
            }
        }
    }
}

/// Chooses a token that is possible at a place.
fn random_token(
    random: &mut Random,
    codes: &Codes,
    place: usize,
    rarity: u32,
    has_large: bool,
) -> u16 {
    let wants_end = random.one_in(rarity);
    loop {
        let token = codes[random.below(codes.len() as u32) as usize].2;
        // FFmpeg does not see that there is nothing else in a block of zeros.
        let fits = most_zeros(token) <= 63 - place && !(token == 8 && place < 2);
        let is_large = (18..=22).contains(&token) && !(has_large && token < 21);
        // These can end everything that is left.
        let is_long = matches!(token, 5 | 6) && !random.one_in(20);
        if (token < 7) == wants_end && fits && !is_large && !is_long {
            return token;
        }
    }
}

/// The codes of tokens with these lengths.
fn fixed_codes(tokens: &[(u8, u8)]) -> Codes {
    let mut next = 0u64;
    let code = |&(token, length): &(u8, u8)| {
        let code = next >> (32 - length);
        next += 1 << (32 - length);
        (code as u32, length, token.into())
    };
    tokens.iter().map(code).collect()
}

fn write_token(random: &mut Random, bits: &mut BitWriter, token: u16) -> (usize, usize) {
    let mut put = |count: u32| {
        let value = random.below(1 << count);
        bits.put(value, count);
        value as usize
    };
    // The number of blocks that end, and the number of zeros.
    match token {
        0..=2 => (usize::from(token) + 1, 0),
        3 => (4 + put(2), 0),
        4 => (8 + put(3), 0),
        5 => (16 + put(4), 0),
        6 => match put(12) {
            0 => (usize::MAX, 0),
            count => (count, 0),
        },
        _ => {
            // The sign and the value.
            put(match token {
                7..=12 => 0,
                13..=16 | 23..=29 => 1,
                17..=21 => u32::from(token) - 15,
                22 => 10,
                _ => 2,
            });
            let zeros = match token {
                7 => put(3),
                8 => put(6),
                23..=27 => usize::from(token) - 22,
                28 => 6 + put(2),
                29 => 10 + put(3),
                30 => 1,
                31 => 2 + put(1),
                _ => 0,
            };
            (0, zeros)
        }
    }
}

/// The most zeros that a token can stand for.
fn most_zeros(token: u16) -> usize {
    match token {
        7 => 7,
        8 => 63,
        23..=27 => usize::from(token) - 22,
        28 => 9,
        29 => 17,
        30 => 1,
        31 => 3,
        _ => 0,
    }
}

fn write_coefficients(
    random: &mut Random,
    bits: &mut BitWriter,
    codes: &[Codes],
    coded: [usize; 3],
) {
    let mut counts = coded.map(|count| [count; 64]);
    let mut ends = 0;
    let mut sets = [0; 2];
    let rarity = 1 + random.below(24);
    let has_large = random.one_in(4) && rarity < 3;
    for place in 0..64 {
        if place < 2 {
            sets = [0; 2].map(|_| {
                let set = random.below(16);
                bits.put(set, 4);
                set as usize
            });
        }
        let group = [1, 6, 15, 28]
            .iter()
            .filter(|&&first| place >= first)
            .count();
        for (plane, counts) in counts.iter_mut().enumerate() {
            let codes = &codes[16 * group + sets[plane.min(1)]];
            let mut left = counts[place];
            while left > 0 {
                if ends == 0 {
                    let token = random_token(random, codes, place, rarity, has_large);
                    bits.code(codes, token);
                    let (count, zeros) = write_token(random, bits, token);
                    ends = count;
                    if count == 0 {
                        for count in &mut counts[place + 1..=place + zeros] {
                            *count -= 1;
                        }
                        left -= 1;
                        continue;
                    }
                }
                let here = ends.min(left);
                ends -= here;
                left -= here;
                for count in &mut counts[place + 1..] {
                    *count -= here;
                }
            }
        }
    }
}

fn write_picture(random: &mut Random, layout: &Layout, codes: &[Codes], is_key: bool) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let mut qualities = 1;
    if layout.is_vp3 {
        bits.flag(!is_key);
        bits.flag(random.one_in(2));
        // The lowest ones multiply with a lot.
        bits.put(32 + random.below(32), 6);
        if is_key {
            // The version is in the second byte.
            bits.put(if layout.is_vp4 { 3 << 3 } else { 1 << 3 }, 16);
            if layout.is_vp4 {
                let [width, height] = [layout.planes[0].width, layout.planes[0].height];
                bits.put(height as u32 / 2, 8);
                bits.put(width as u32 / 2, 8);
                // It is shown with the same size.
                for (value, count) in [(1, 5), (1, 3), (1, 5), (1, 3), (0, 2)] {
                    bits.put(value, count);
                }
            }
        }
    } else {
        bits.flag(false);
        bits.flag(!is_key);
        qualities += random.below(3);
        for number in 1..=qualities {
            bits.put(random.below(64), 6);
            if number < 3 {
                bits.flag(number < qualities);
            }
        }
    }
    let mut is_coded = layout
        .planes
        .each_ref()
        .map(|plane| vec![is_key; plane.order.len()]);
    if is_key {
        bits.put(0, if layout.is_vp3 { 0 } else { 3 });
    } else if layout.is_vp4 {
        is_coded = write_patterns(random, &mut bits, layout);
        write_predictions(random, &mut bits, layout, &is_coded[0]);
    } else {
        let [mut is_partial, mut is_full, mut flags] = [const { Vec::new() }; 3];
        let mut run = 0;
        for (is_coded, plane) in is_coded.iter_mut().zip(&layout.planes) {
            for superblock in &plane.superblocks {
                let kind = random.below(3);
                is_partial.push(kind == 0);
                if kind > 0 {
                    is_full.push(kind == 1);
                }
                for &block in &plane.order[superblock.clone()] {
                    let mut flag = kind == 1;
                    if kind == 0 {
                        flag = random.one_in(2);
                        // There are no longer runs.
                        if run == 30 && flags.last() == Some(&flag) {
                            flag = !flag;
                        }
                        run = if flags.last() == Some(&flag) {
                            run + 1
                        } else {
                            1
                        };
                        flags.push(flag);
                    }
                    is_coded[block as usize] = flag;
                }
            }
        }
        write_runs(&mut bits, &is_partial, true, layout.is_vp3);
        write_runs(&mut bits, &is_full, true, layout.is_vp3);
        write_runs(&mut bits, &flags, false, layout.is_vp3);
        write_predictions(random, &mut bits, layout, &is_coded[0]);
    }
    let coded = is_coded.map(|plane| plane.iter().filter(|&&flag| flag).count());
    let mut left: usize = coded.iter().sum();
    for _ in 1..qualities {
        let rarity = [1, 2, 20, 10_000][random.below(4) as usize];
        let flags: Vec<_> = (0..left).map(|_| random.one_in(rarity)).collect();
        write_runs(&mut bits, &flags, true, layout.is_vp3);
        left = flags.iter().filter(|&&flag| flag).count();
    }
    match layout.is_vp4 {
        true => write_blocks(random, &mut bits, codes, coded),
        false => write_coefficients(random, &mut bits, codes, coded),
    }
    bits.bytes
}

/// Puts headers together in one of the two usual ways.
fn join(random: &mut Random, headers: [&[u8]; 3]) -> Vec<u8> {
    let mut config = Vec::new();
    if random.one_in(2) {
        for header in headers {
            config.extend((header.len() as u16).to_be_bytes());
            config.extend(header);
        }
        return config;
    }
    config.push(2);
    for header in &headers[..2] {
        config.resize(config.len() + header.len() / 255, 255);
        config.push((header.len() % 255) as u8);
    }
    config.extend(headers.concat());
    config
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_theora_matches_ffmpeg() {
    for_each_seed("theora.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let first = write_info(random);
        let info = Info::new(&first[7..]).unwrap();
        let layout = Layout::new(&info);
        let (tables, codes) = write_tables(random);
        let name = vec![b' '; random.below(600) as usize];
        let length = (name.len() as u32).to_le_bytes();
        let comments = [b"\x81theora", &length[..], &name, &[0; 4]].concat();
        let config = join(random, [&first, &comments, &tables]);
        let count = 1 + random.below(6);
        let packets: Vec<_> = (0..count)
            .map(|number| {
                let is_key = number == 0 || random.one_in(5);
                write_picture(random, &layout, &codes, is_key)
            })
            .collect();
        let file = avi(*b"theo", (info.width, info.height), &config, &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &["-flags", "+unaligned"]);
        (decode_avi(Codec::Theora, &file), expected)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vp3_matches_ffmpeg() {
    compare(Codec::Vp3);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vp4_matches_ffmpeg() {
    compare(Codec::Vp4);
}

/// Compares random videos in VP3 or VP4.
fn compare(codec: Codec) {
    let is_vp4 = codec == Codec::Vp4;
    let (name, id, codes) = match is_vp4 {
        true => ("vp4.avi", *b"VP40", vp4::CODES),
        false => ("vp3.avi", *b"VP31", vp3::CODES),
    };
    let codes = codes.map(|codes| fixed_codes(&codes));
    for_each_seed(name, |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let most = if random.one_in(40) { 480 } else { 130 };
        // FFmpeg refuses less than 18 pixels here too.
        let size = [18, 1].map(|least| least + random.below(most) as usize);
        let layout = Layout::new(&Info::for_vp3(size[0], size[1], is_vp4).unwrap());
        let count = 1 + random.below(6);
        let packets: Vec<_> = (0..count)
            .map(|number| {
                let is_key = number == 0 || random.one_in(5);
                write_picture(random, &layout, &codes, is_key)
            })
            .collect();
        let file = avi(id, (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        (decode_avi(codec, &file), ffmpeg(path, &[]))
    });
}
