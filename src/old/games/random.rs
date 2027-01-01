//! Writes videos in the formats of games with random contents.

use std::fs;

use super::super::{SmallBits, bytes, unpack};
use crate::Codec;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg, for_each_seed};

/// A video: the size, what comes before the packets, and the packets.
pub(super) struct Video {
    pub size: (usize, usize),
    pub config: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
    /// The name of FFmpeg for the pixels.
    pub kind: &'static str,
}

pub(super) fn compare(codec: Codec, name: &str, write: fn(&mut Random) -> Video) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let video = write(&mut Random::new(seed));
        let bits = match (codec, video.kind) {
            (Codec::InterplayMve, "pal8") => 8,
            (Codec::InterplayMve, _) => 16,
            _ => 24,
        };
        let file = avi_with_depth(*b"GAME", bits, video.size, &video.config, &video.packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &["-r", "15", "-c:v", name]);
        let mut kind = video.kind;
        if kind == "bgr555" {
            for pixel in expected.as_chunks_mut::<2>().0 {
                let old = u16::from_le_bytes(*pixel);
                *pixel = (old << 10 & 0x7c00 | old & 0x3e0 | old >> 10 & 31).to_le_bytes();
            }
            kind = "rgb555";
        }
        if kind != "yuv420p" {
            expected = unpack(&expected, video.size.0 * video.size.1, kind);
        }
        (decode_avi(codec, &file), expected)
    });
}

/// Random bytes that often repeat.
pub(super) fn simple(random: &mut Random, count: usize, colors: u32) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::with_capacity(count);
    while data.len() < count {
        let length = 1 + random.below(40) as usize;
        if random.one_in(3) && !data.is_empty() {
            let start = random.below(data.len() as u32) as usize;
            (start..start + length).for_each(|at| data.push(data[at]));
        } else if random.one_in(3) {
            data.resize(data.len() + length, random.below(colors) as u8);
        } else {
            data.extend((0..length).map(|_| random.below(colors) as u8));
        }
    }
    data.truncate(count);
    data
}

/// Looks for an earlier place with the same data. Returns how far back it is, and how many bytes
/// are the same.
fn find(random: &mut Random, data: &[u8], at: usize, most: usize) -> (usize, usize) {
    let tries = (0..20).map(|_| {
        let most = most.min(at) as u32;
        if most == 0 {
            return (0, 0);
        }
        let distance = match random.one_in(2) {
            true => 1 + random.below(most.min(60)) as usize,
            false => 1 + random.below(most) as usize,
        };
        let pairs = data[at..].iter().zip(&data[at - distance..]);
        (distance, pairs.take_while(|(a, b)| a == b).count())
    });
    tries.max_by_key(|(_, count)| *count).unwrap()
}

pub(super) fn word(value: usize) -> [u8; 2] {
    (value as u16).to_le_bytes()
}

/// A palette with 6 bits for each of the 256 colors.
fn vga(random: &mut Random) -> Vec<u8> {
    (0..768).map(|_| random.below(64) as u8).collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_c93_matches_ffmpeg() {
    compare(Codec::InterplayC93, "c93", |random| {
        let packets = (0..1 + random.below(5))
            .map(|number| {
                let has_palette = number == 0 || random.one_in(3);
                let first = if number == 0 { 2 } else { 0 };
                let mut packet = vec![first | u8::from(has_palette)];
                // The first two pictures have nothing below them.
                let kinds: &[u8] = match number {
                    0 => &[8, 10, 11, 13, 15],
                    1 => &[2, 6, 8, 10, 11, 13, 15],
                    _ => &[2, 6, 7, 8, 10, 11, 13, 14, 15],
                };
                let mut kind = || kinds[random.below(kinds.len() as u32) as usize];
                let kinds: Vec<_> = (0..480).map(|_| [kind(), kind()]).collect();
                for (at, kind) in kinds.iter().flatten().enumerate() {
                    if at % 2 == 0 {
                        packet.push(kind | kinds[at / 2][1] << 4);
                    }
                    let mut place = |size: u32| word(random.below(320 * (193 - size)) as usize);
                    match kind {
                        2 => packet.extend(place(8)),
                        6 => (0..4).for_each(|_| packet.extend(place(4))),
                        7 => {
                            for quarter in 0..4 {
                                let (x, y) = (at % 40 * 8 + quarter % 2 * 4, at / 40 * 8);
                                let y = y + quarter / 2 * 4;
                                let (left, top) = loop {
                                    let left = random.below(317) as usize;
                                    let top = random.below(189) as usize;
                                    if top != y || left.abs_diff(x) >= 4 {
                                        break (left, top);
                                    }
                                };
                                packet.extend(word(top * 320 + left));
                            }
                        }
                        8 => packet.extend(bytes(random, 10)),
                        10 => packet.extend(bytes(random, 16)),
                        11 => packet.extend(bytes(random, 24)),
                        13 => packet.extend(bytes(random, 32)),
                        14 => {}
                        _ => packet.extend(bytes(random, 64)),
                    }
                }
                if has_palette {
                    packet.extend(bytes(random, 768));
                }
                packet
            })
            .collect();
        Video {
            size: (320, 192),
            config: Vec::new(),
            packets,
            kind: "pal8",
        }
    });
}

/// Packs data as VQA does.
fn pack_vqa(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let is_relative = random.one_in(2);
    // Without this, the first byte must not be 0. It never is with pixels that are new.
    let mut packed = vec![0; usize::from(is_relative)];
    let mut at = 0;
    while at < data.len() {
        let left = data.len() - at;
        let (distance, same) = find(random, data, at, 0xffff);
        let run = data[at..].iter().take_while(|next| **next == data[at]);
        let run = run.count().min(0xffff);
        let mut place = word(if is_relative { distance } else { at - distance });
        let count = match random.below(5) {
            0 if run > 2 => {
                packed.push(0xfe);
                packed.extend(word(run));
                packed.push(data[at]);
                run
            }
            1 if same > 0 && at > 0 && (is_relative || at - distance < 0x1_0000) => {
                packed.push(0xff);
                packed.extend(word(same.min(0xffff)));
                packed.append(&mut place.to_vec());
                same.min(0xffff)
            }
            2 if same > 2 && (is_relative || at - distance < 0x1_0000) => {
                let count = same.min(64);
                packed.push(0xc0 | (count - 3) as u8);
                if packed.last() == Some(&0xfe) || packed.last() == Some(&0xff) {
                    unreachable!("the most is 61");
                }
                place.iter().for_each(|byte| packed.push(*byte));
                count
            }
            3 if same > 2 && distance < 0x1000 && at > 0 => {
                let count = same.min(10);
                packed.extend([((count - 3) << 4 | distance >> 8) as u8, distance as u8]);
                count
            }
            _ => {
                let count = (1 + random.below(63) as usize).min(left);
                packed.push(0x80 | count as u8);
                packed.extend(&data[at..at + count]);
                count
            }
        };
        place.fill(0);
        at += count;
    }
    packed.push(0x80);
    packed
}

fn vqa_chunk(packet: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    packet.extend(name);
    packet.extend((data.len() as u32).to_be_bytes());
    packet.extend(data);
    packet.resize(packet.len().next_multiple_of(2), 0);
}

/// The numbers of blocks of a picture with 15 bits per pixel.
fn block_runs(random: &mut Random, size: (usize, usize), blocks: usize, can_skip: bool) -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..size.1 {
        let mut left = size.0;
        while left > 0 {
            let number = random.below(blocks as u32) as usize;
            let most = left.min(255) as u32;
            let (kind, number, count) = match random.below(7) {
                0 if can_skip => {
                    let count = 1 + random.below(most) as usize;
                    (0, count, count)
                }
                1 if left > 1 => {
                    let count = 1 + random.below((most / 2).min(32)) as usize;
                    (1, (count - 1) << 8 | number & 0xff, 2 * count)
                }
                2 if left > 2 => {
                    let count = 1 + random.below(((most - 1) / 2).min(32)) as usize;
                    (2, (count - 1) << 8 | number & 0xff, 2 * count + 1)
                }
                kind @ 5.. if left > 1 => (kind, number, 2 + random.below(most - 1) as usize),
                kind => (3 + kind % 2, number, 1),
            };
            data.extend(word((kind as usize) << 13 | number));
            match kind {
                2 => data.extend((1..count).map(|_| random.below(blocks.min(256) as u32) as u8)),
                5.. => data.push(count as u8),
                _ => {}
            }
            left -= count;
        }
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vqavideo_matches_ffmpeg() {
    compare(Codec::WestwoodVqa, "vqavideo", |random| {
        let rows = if random.one_in(2) { 4 } else { 2 };
        let has_palette = random.one_in(2);
        let version = match has_palette {
            true => 1 + random.below(2) as u8,
            false => 2 + random.below(2) as u8,
        };
        let parts = 1 + random.below(3) as u8;
        let (across, down) = (1 + random.below(40) as usize, 1 + random.below(30) as usize);
        let size = (4 * across, rows * down);
        let mut config = vec![0; 42];
        config[0] = version;
        config[6..10].copy_from_slice(&[word(size.0), word(size.1)].concat());
        config[10..14].copy_from_slice(&[4, rows as u8, 15, parts]);
        config[14] = u8::from(has_palette);
        let block = 4 * rows * if has_palette { 1 } else { 2 };
        let mut blocks = 0;
        // The parts of the next book that are left, and whether they are packed.
        let mut next: (Vec<Vec<u8>>, bool, usize) = (Vec::new(), false, 0);
        let packets = (0..1 + random.below(8))
            .map(|number| {
                let packet = &mut Vec::new();
                if has_palette && (number == 0 || random.one_in(3)) {
                    let colors = vga(random);
                    let count = match number {
                        0 => 256,
                        _ => random.below(257) as usize,
                    };
                    vqa_chunk(packet, b"CPL0", &colors[..3 * count]);
                }
                let new_blocks = 1 + random.below(300) as usize;
                let colors = 2 + random.below(200);
                if number == 0 || random.one_in(4) {
                    let mut book = simple(random, new_blocks * block, colors);
                    match random.one_in(2) {
                        true => vqa_chunk(packet, b"CBF0", &book),
                        false => {
                            book[0] = 1;
                            let packed = pack_vqa(random, &book);
                            vqa_chunk(packet, b"CBFZ", &packed);
                        }
                    }
                    blocks = blocks.max(new_blocks);
                }
                let count = across * down;
                if has_palette {
                    let mut numbers = vec![0; 2 * count];
                    for at in 0..count {
                        let color = random.below(256) as usize;
                        let block = random.below(blocks as u32) as usize;
                        let number = match (version, random.one_in(4)) {
                            (1, true) => 0xff00 | color,
                            (1, false) => block << 3 | color & 7,
                            (_, true) if rows == 4 => 0xff00 | color,
                            (_, true) => 0xf00 | color,
                            _ => block,
                        };
                        let places = match version {
                            1 => [2 * at, 2 * at + 1],
                            _ => [at, count + at],
                        };
                        let bytes = word(number);
                        places
                            .into_iter()
                            .zip(bytes)
                            .for_each(|(at, byte)| numbers[at] = byte);
                    }
                    let packed = pack_vqa(random, &numbers);
                    vqa_chunk(packet, b"VPTZ", &packed);
                } else {
                    let runs = block_runs(random, (across, down), blocks, number > 0);
                    match random.one_in(2) {
                        true => vqa_chunk(packet, b"VPTR", &runs),
                        false => {
                            let packed = pack_vqa(random, &runs);
                            vqa_chunk(packet, b"VPRZ", &packed);
                        }
                    }
                }
                if has_palette && random.one_in(2) {
                    if next.0.is_empty() {
                        let book = simple(random, new_blocks * block, colors);
                        let is_packed = random.one_in(2);
                        let data = match is_packed {
                            true => pack_vqa(random, &book),
                            false => book,
                        };
                        let size = data.len().div_ceil(parts.into());
                        next.0 = data.chunks(size).rev().map(<[u8]>::to_vec).collect();
                        next.0
                            .splice(..0, vec![Vec::new(); usize::from(parts) - next.0.len()]);
                        next.1 = is_packed;
                        next.2 = new_blocks;
                    }
                    let name = if next.1 { b"CBPZ" } else { b"CBP0" };
                    vqa_chunk(packet, name, &next.0.pop().unwrap());
                    if next.0.is_empty() {
                        blocks = blocks.max(next.2);
                    }
                }
                std::mem::take(packet)
            })
            .collect();
        Video {
            size,
            config,
            packets,
            kind: if has_palette { "pal8" } else { "rgb555" },
        }
    });
}

/// Packs data as both versions of Xan do.
fn pack_xan(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < data.len() {
        let (distance, count) = find(random, data, at, 1 << 17);
        let limits = [(1 << 10, 3, 10), (1 << 14, 4, 67), (1 << 17, 5, 1028)];
        let kind = random.below(3) as usize;
        let (most, least, longest) = limits[kind];
        if distance > most || count < least || random.one_in(3) {
            at += 1;
            continue;
        }
        let mut new = at - start;
        while new > 3 {
            let count = (4 * (1 + random.below(28)) as usize).min(new / 4 * 4);
            packed.push(0xe0 | (count / 4 - 1) as u8);
            packed.extend(&data[start..start + count]);
            start += count;
            new -= count;
        }
        let count = count.min(longest);
        let (back, rest) = (distance - 1, count - least);
        match kind {
            0 => packed.extend([(back >> 8 << 5 | rest << 2 | new) as u8, back as u8]),
            1 => {
                packed.push(0x80 | rest as u8);
                packed.extend([(new << 6 | back >> 8) as u8, back as u8]);
            }
            _ => {
                packed.push((0xc0 | back >> 16 << 4 | rest >> 8 << 2 | new) as u8);
                packed.extend([(back >> 8) as u8, back as u8, rest as u8]);
            }
        }
        packed.extend(&data[start..at]);
        at += count;
        start = at;
    }
    while data.len() - start > 3 {
        let count = ((data.len() - start) / 4).min(28);
        packed.push(0xe0 | (count - 1) as u8);
        packed.extend(&data[start..start + 4 * count]);
        start += 4 * count;
    }
    packed.push(0xfc | (data.len() - start) as u8);
    packed.extend(&data[start..]);
    packed
}

/// A random tree with these leaves. Returns two nodes for each number above the last leaf, and
/// the codes of all leaves with the first bit at the bottom.
fn tree(random: &mut Random, leaves: &[u8], first: usize) -> (Vec<[u8; 2]>, Vec<(u64, u32)>) {
    let mut left: Vec<(u8, Vec<usize>)> = leaves.iter().map(|&l| (l, vec![l.into()])).collect();
    let mut codes = vec![(0, 0); 256];
    let mut nodes = Vec::new();
    while left.len() > 1 {
        // A queue keeps the codes short.
        let first_node = left.remove(0);
        let place = random.below(left.len().min(3) as u32) as usize;
        let second_node = left.remove(place);
        for (bit, node) in [&first_node, &second_node].into_iter().enumerate() {
            for &leaf in &node.1 {
                let (code, length): &mut (u64, u32) = &mut codes[leaf];
                *code = *code << 1 | bit as u64;
                *length += 1;
            }
        }
        let number = (first + nodes.len()) as u8;
        nodes.push([first_node.0, second_node.0]);
        left.push((number, [first_node.1, second_node.1].concat()));
    }
    (nodes, codes)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_xan_wc3_matches_ffmpeg() {
    compare(Codec::XanWc3, "xan_wc3", |random| {
        let size = (
            16 + random.below(90) as usize,
            16 + random.below(60) as usize,
        );
        let pixels = size.0 * size.1;
        let palettes = 1 + random.below(4);
        let packets = (0..1 + random.below(5))
            .map(|number| {
                let mut packet = Vec::new();
                let mut chunk = |name: &[u8], data: &[u8]| {
                    packet.extend(name);
                    packet.extend((data.len() as u32).to_be_bytes());
                    packet.extend(data);
                };
                if number == 0 {
                    for _ in 0..palettes {
                        chunk(b"PALT", &bytes(random, 768));
                    }
                }
                if random.one_in(3) {
                    chunk(b"SHOT", &random.below(palettes).to_le_bytes());
                }
                let (mut codes, mut new) = (Vec::new(), 0);
                let (mut sizes, mut vectors) = (Vec::new(), Vec::new());
                let (mut at, mut flag) = (0, false);
                while at < pixels {
                    let has_vector = number > 0 && random.one_in(3);
                    // Runs with and without new pixels take turns.
                    if !has_vector && (number == 0 && !flag || random.one_in(5)) {
                        codes.push(0);
                        flag = !flag;
                        if number == 0 && !flag {
                            continue;
                        }
                    }
                    let most = match random.one_in(4) {
                        true => pixels - at,
                        false => (pixels - at).min(20),
                    };
                    let count = random.below(most as u32 + 1) as usize;
                    let base = if has_vector { 10 } else { 0 };
                    match random.below(4) {
                        0 if count < 256 => {
                            codes.push(base + 9);
                            sizes.push(count as u8);
                        }
                        1 => {
                            codes.push(base + 11);
                            sizes.extend(&(count as u32).to_be_bytes()[1..]);
                        }
                        _ if (1..9).contains(&count) && (!has_vector || count > 1) => {
                            codes.push(base + count as u8);
                        }
                        _ => {
                            codes.push(base + 10);
                            sizes.extend((count as u16).to_be_bytes());
                        }
                    }
                    if has_vector {
                        // What is behind the end of the last picture is not defined.
                        let [x, y] = loop {
                            let [x, y] = [(); 2].map(|()| random.below(16) as i32 - 8);
                            let (left, top) = ((at % size.0) as i32 + x, (at / size.0) as i32 + y);
                            let from = top * size.0 as i32 + left;
                            if (0..size.0 as i32).contains(&left)
                                && (0..size.1 as i32).contains(&top)
                                && from as usize + count <= pixels
                            {
                                break [x, y];
                            }
                        };
                        vectors.push((x << 4 | y & 15) as u8);
                        flag = false;
                    } else {
                        flag = !flag;
                        new += if flag { 0 } else { count };
                    }
                    at += count;
                }
                codes.push(22);
                let mut leaves: Vec<u8> = (0..=22).collect();
                leaves.swap(0, random.below(23) as usize);
                let (nodes, table) = tree(random, &leaves, 23);
                let mut huffman = vec![nodes.len() as u8];
                huffman.extend(nodes.iter().map(|node| node[0]));
                huffman.extend(nodes.iter().map(|node| node[1]));
                let mut bits = SmallBits::default();
                for code in codes {
                    let (code, length) = table[usize::from(code)];
                    bits.put(code as u32, length);
                }
                huffman.extend(bits.bytes);
                let new = simple(random, new, 256);
                let image = match random.one_in(2) {
                    true => [vec![2], pack_xan(random, &new)].concat(),
                    false => [vec![1], new].concat(),
                };
                // FFmpeg wants all parts to have something.
                sizes.push(0);
                vectors.push(0);
                let parts = [huffman, sizes, vectors, image];
                let mut start = 8;
                let mut header = Vec::new();
                for part in &parts {
                    header.extend(word(start));
                    start += part.len();
                }
                chunk(b"VGA ", &[header, parts.concat()].concat());
                packet
            })
            .collect();
        Video {
            size,
            config: Vec::new(),
            packets,
            kind: "pal8",
        }
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_xan_wc4_matches_ffmpeg() {
    compare(Codec::XanWc4, "xan_wc4", |random| {
        let size = (
            2 * (1 + random.below(50) as usize),
            8 + random.below(60) as usize,
        );
        let pixels = size.0 * size.1;
        let packets = (0..1 + random.below(5))
            .map(|number| {
                let kind = if number == 0 { 0 } else { random.below(2) };
                let values = [32, 2 + random.below(126)][random.below(2) as usize];
                let leaves: Vec<u8> = (0..=values as u8).collect();
                let (nodes, table) = tree(random, &leaves, leaves.len());
                let mut codes = vec![nodes.len() as u8, values as u8];
                codes.extend(nodes.as_flattened());
                let mut bits = crate::random::BitWriter::default();
                let mut deltas = simple(random, pixels / 2, values);
                deltas.push(values as u8);
                for delta in deltas {
                    let (mut code, length) = table[usize::from(delta)];
                    for _ in 0..length {
                        bits.put((code & 1) as u32, 1);
                        code >>= 1;
                    }
                }
                codes.extend(bits.bytes);
                let start = if kind == 0 { 12 } else { 16 };
                let mut packet = vec![0; start];
                packet[0] = kind as u8;
                packet.extend(codes);
                if number == 0 || random.one_in(2) {
                    let place = packet.len() as u32 - 4;
                    packet[4..8].copy_from_slice(&place.to_le_bytes());
                    let count = 1 + random.below(255);
                    packet.extend(word(random.below(2) as usize));
                    packet.extend(word(count as usize));
                    packet.extend(bytes(random, 2 * count as usize));
                    let samples = match random.one_in(8) {
                        true => random.below(pixels as u32 / 2) as usize,
                        false => pixels / 2,
                    };
                    let numbers = simple(random, samples, count + 1);
                    packet.extend(pack_xan(random, &numbers));
                }
                if kind == 0 && random.one_in(2) {
                    let place = packet.len() as u32 - 8;
                    packet[8..12].copy_from_slice(&place.to_le_bytes());
                    let count = random.below(pixels as u32 / 2 + 1) as usize;
                    let corrections = simple(random, count, 4);
                    packet.extend(pack_xan(random, &corrections));
                }
                packet.extend([0; 20]);
                packet
            })
            .collect();
        Video {
            size,
            config: Vec::new(),
            packets,
            kind: "yuv420p",
        }
    });
}

/// The second step to pack data for VMD.
fn pack_vmd(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let has_long = random.one_in(2);
    let mut packed = (data.len() as u32).to_le_bytes().to_vec();
    if has_long {
        packed.extend(0x5678_1234u32.to_le_bytes());
    }
    let start = if has_long { 0x111 } else { 0xfee };
    let spaced = [&[0x20; 4096], data].concat();
    let mut at = 0;
    while at < data.len() {
        let (mut tag, mut codes) = (0, Vec::new());
        for bit in 0..8 {
            if at == data.len() {
                break;
            }
            let (distance, same) = find(random, &spaced, 4096 + at, 4096);
            if same < 3 || random.one_in(4) {
                tag |= 1 << bit;
                codes.push(data[at]);
                at += 1;
                continue;
            }
            let count = same.min(if has_long { 273 } else { 18 });
            let place = (start + at + 4096 - distance) % 4096;
            let size = (count - 3).min(15);
            codes.extend([place as u8, (place >> 8 << 4 | size) as u8]);
            if has_long && size == 15 {
                codes.push((count - 18) as u8);
            }
            at += count;
        }
        packed.push(tag);
        packed.extend(codes);
    }
    packed
}

/// A row of pixels for VMD.
fn vmd_row(random: &mut Random, row: &mut Vec<u8>, width: usize, kind: u8, can_skip: bool) {
    let mut left = width;
    while left > 0 {
        let count = 1 + random.below(left.min(128) as u32) as usize;
        left -= count;
        if can_skip && random.one_in(2) {
            row.push(count as u8 - 1);
            continue;
        }
        row.push(0x80 | (count - 1) as u8);
        if kind == 3 && count > 1 && random.one_in(2) {
            row.push(0xff);
            row.extend(bytes(random, count % 2));
            let mut pairs = count / 2;
            while pairs > 0 {
                let part = 1 + random.below(pairs as u32) as usize;
                pairs -= part;
                if random.one_in(2) {
                    row.push(part as u8);
                    row.extend(bytes(random, 2));
                } else {
                    row.push(0x80 | part as u8);
                    row.extend(bytes(random, 2 * part));
                }
            }
        } else {
            // 255 would say that pairs follow.
            row.push(random.below(255) as u8);
            row.extend(simple(random, count - 1, 256));
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vmdvideo_matches_ffmpeg() {
    compare(Codec::SierraVmd, "vmdvideo", |random| {
        let size = (
            4 + random.below(150) as usize,
            4 + random.below(80) as usize,
        );
        let mut config = vec![0; 816];
        config[12..16].copy_from_slice(&[word(size.0), word(size.1)].concat());
        config[28..796].copy_from_slice(&vga(random));
        config[802] = 4;
        let origin = [(); 2].map(|()| match random.one_in(2) {
            true => 0,
            false => random.below(100) as usize,
        });
        let packets = (0..1 + random.below(5))
            .map(|number| {
                let is_all = number == 0 || random.one_in(3);
                let [(x, width), (y, height)] = [size.0, size.1].map(|size| {
                    let start = random.below(size as u32) as usize;
                    let count = 1 + random.below((size - start) as u32) as usize;
                    if is_all { (0, size) } else { (start, count) }
                });
                let mut packet = vec![0; 16];
                let (x, y) = (x + origin[0], y + origin[1]);
                let places = [x, y, x + width - 1, y + height - 1];
                packet[6..14].copy_from_slice(places.map(word).as_flattened());
                if random.one_in(3) {
                    packet[15] = 2;
                    packet.extend([0; 2]);
                    packet.extend(vga(random));
                }
                let kind = 1 + random.below(3) as u8;
                let mut data = Vec::new();
                for _ in 0..height {
                    match kind {
                        2 => data.extend(simple(random, width, 256)),
                        _ => vmd_row(random, &mut data, width, kind, number > 0),
                    }
                }
                if random.one_in(2) {
                    packet.push(0x80 | kind);
                    packet.extend(pack_vmd(random, &data));
                } else {
                    packet.push(kind);
                    packet.extend(data);
                }
                // FFmpeg wants more data than there need to be.
                packet.extend([0; 8]);
                packet
            })
            .collect();
        Video {
            size,
            config,
            packets,
            kind: "pal8",
        }
    });
}

/// Puts bits in between bytes, as HNM does.
#[derive(Default)]
struct Mixed {
    bytes: Vec<u8>,
    place: usize,
    left: u32,
}

impl Mixed {
    fn bits(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.left == 0 {
                self.place = self.bytes.len();
                self.bytes.extend([0; 4]);
                self.left = 32;
            }
            self.left -= 1;
            let byte = &mut self.bytes[self.place + self.left as usize / 8];
            *byte |= ((value >> bit & 1) << (self.left % 8)) as u8;
        }
    }
}

fn hnm_chunk(name: &[u8; 2], flags: u8, data: &[u8]) -> Vec<u8> {
    let size = (data.len() as u32 + 8).to_le_bytes();
    [&size, &name[..], &[0, flags], data].concat()
}

fn hnm_whole(random: &mut Random, pixels: usize) -> Vec<u8> {
    let data = simple(random, pixels, 256);
    let mut mixed = Mixed::default();
    let mut at = 0;
    while at < pixels {
        let is_near = random.one_in(2);
        let (distance, same) = find(random, &data, at, if is_near { 0x100 } else { 0x2000 });
        // FFmpeg does not let these write the last pixel.
        let count = same.min(pixels - 1 - at).min(if is_near { 5 } else { 257 });
        if count < 2 || count == 2 && !is_near || random.one_in(4) {
            mixed.bits(1, 1);
            mixed.bytes.push(data[at]);
            at += 1;
        } else if is_near {
            mixed.bits(0, 2);
            mixed.bits(count as u32 - 2, 2);
            mixed.bytes.push((0x100 - distance) as u8);
            at += count;
        } else {
            mixed.bits(1, 2);
            let is_long = count > 9 || random.one_in(4);
            let size = if is_long { 0 } else { count - 2 };
            mixed.bytes.extend(word((0x2000 - distance) << 3 | size));
            if is_long {
                mixed.bytes.push((count - 2) as u8);
            }
            at += count;
        }
    }
    if random.one_in(2) {
        mixed.bits(1, 2);
        mixed.bytes.extend([0; 3]);
    }
    [vec![0; 4], mixed.bytes].concat()
}

/// A picture that changes the last one, with mixed rows.
fn hnm_mixed(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let pixels = width * height;
    let mut data = Vec::new();
    let mut at = 0;
    while at < pixels {
        let left = (pixels - at) / 2;
        match random.below(8) {
            0 => {
                data.push(0);
                data.extend(bytes(random, 2));
                at += 2;
            }
            1 => {
                let count = random.below(left.min(255) as u32 + 1) as usize;
                data.extend([0x20, count as u8]);
                at += 2 * count;
            }
            2 if random.one_in(4) => {
                let count = random.below(left as u32 + 1) as usize;
                data.push(0x40);
                data.extend(word(count));
                at += 2 * count;
            }
            3 => {
                let count = random.below(left.min(255) as u32 + 1) as usize;
                data.extend([0x60, count as u8, random.below(256) as u8]);
                at += 2 * count;
            }
            4 if random.one_in(50) => {
                data.push(0x80 | (random.below(4) << 5) as u8);
                break;
            }
            _ => {
                let count = 1 + random.below(left.min(31) as u32) as usize;
                let flags = random.below(8) as usize;
                let (is_above, is_backward) = (flags & 2 != 0, flags & 4 != 0);
                let first = if is_above { 2 * width } else { 0 };
                let (first, last) = match is_backward {
                    true => (first + 2 * (count - 1), pixels - 2),
                    false => (first, pixels.saturating_sub(2 * count)),
                };
                let first = first.max(at.saturating_sub(0x8000));
                let last = last.min(at + 0x7ffe);
                if first > last {
                    continue;
                }
                let from = first + 2 * random.below(((last - first) / 2) as u32 + 1) as usize;
                data.push((flags << 5 | count) as u8);
                let swap = random.below(2) as usize;
                data.extend(word((from + 0x8000 - at) | swap));
                at += 2 * count;
            }
        }
    }
    data
}

/// The same for the other version.
fn hnm_plain(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let pixels = width * height;
    let mut data = Vec::new();
    let mut at = 0;
    while at < pixels {
        let left = pixels - at;
        match random.below(6) {
            0 => {
                let count = random.below(left.min(255) as u32 + 1) as usize;
                data.extend([0, count as u8]);
                at += count;
            }
            1 if at + width < pixels => {
                data.push(0x40);
                data.extend(bytes(random, 2));
                at += 1;
            }
            2 if left >= width => {
                data.push(0x80);
                at += width;
            }
            3 if random.one_in(50) => {
                data.push(0xc0);
                break;
            }
            _ if left > width + 1 => {
                let count = 1 + random.below((left - width - 1).min(63) as u32) as usize;
                let end = pixels - width - count;
                let is_back = at > 0 && random.one_in(2);
                let (first, last) = match is_back {
                    true => (at.saturating_sub(0x1_0000), end.min(at) - 1),
                    false => (at, (end - 1).min(at + 0xffff)),
                };
                let from = first + random.below((last + 1 - first) as u32) as usize;
                let flags = u8::from(is_back) << 7 | (random.below(2) << 6) as u8;
                data.push(flags | count as u8);
                data.extend(word(from.wrapping_sub(at)));
                at += count;
            }
            _ => {}
        }
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_hnm4video_matches_ffmpeg() {
    compare(Codec::Hnm4, "hnm4video", |random| {
        let version = if random.one_in(2) { 4 } else { 0x4a };
        let size = (
            2 * (4 + random.below(70) as usize),
            2 * (4 + random.below(40) as usize),
        );
        let mut packets = Vec::new();
        for number in 0..1 + random.below(5) {
            if number == 0 || random.one_in(3) {
                let has_bytes = version == 0x4a && random.one_in(2);
                let mut colors = Vec::new();
                for part in 0..1 + random.below(3) {
                    let (first, count) = match (number, part) {
                        (0, 0) => (0, 0),
                        _ => (random.below(255) as u8, 1 + random.below(60) as u8),
                    };
                    colors.extend([first, count]);
                    let count = if count == 0 { 256 } else { count.into() };
                    let most = if has_bytes { 256 } else { 64 };
                    colors.extend((0..3 * count).map(|_| random.below(most) as u8));
                }
                colors.extend([255; 2]);
                let flags = if has_bytes { 0x80 } else { 0 };
                packets.push(hnm_chunk(b"PL", flags, &colors));
            }
            packets.push(if number == 0 || random.one_in(4) {
                hnm_chunk(b"IZ", 0, &hnm_whole(random, size.0 * size.1))
            } else if version == 4 {
                hnm_chunk(b"IU", 0, &hnm_mixed(random, size))
            } else {
                hnm_chunk(b"IU", 0, &hnm_plain(random, size))
            });
        }
        Video {
            size,
            config: vec![version],
            packets,
            kind: "pal8",
        }
    });
}

/// Packs data as SGA does. `bits` tells how many bits the distance of a copy has, and `more` is
/// added to the number of pairs of bytes.
fn pack_sga(random: &mut Random, data: &[u8], bits: u32, more: usize) -> Vec<u8> {
    let most = (1 << bits) - 1;
    let mut items = Vec::new();
    let end = data.len() - data.len() % 2;
    // Some of the data can follow without packing.
    let end = match random.one_in(4) {
        true => 2 * random.below(end as u32 / 2 + 1) as usize,
        false => end,
    };
    let mut at = 0;
    while at < end {
        let (distance, length) = find(random, &data[..end], at, most);
        let pairs = (length / 2).min((0xffff >> bits) + more);
        if pairs > more {
            let distance = match distance {
                1 => random.below(2) as usize,
                _ => distance,
            };
            let word = (pairs - more) << bits | distance;
            if word != 0 {
                items.push((true, (word as u16).to_be_bytes()));
                at += 2 * pairs;
                continue;
            }
        }
        items.push((false, [data[at], data[at + 1]]));
        at += 2;
    }
    items.push((true, [0; 2]));
    let mut packed = Vec::new();
    for items in items.chunks(16) {
        let flags = (items.iter().enumerate()).fold(0u16, |flags, (at, item)| {
            flags | u16::from(item.0) << (15 - at)
        });
        packed.extend(flags.to_be_bytes());
        packed.extend(items.iter().flat_map(|item| item.1));
    }
    packed.extend(&data[end..]);
    packed
}

fn write_sga(random: &mut Random, size: (usize, usize)) -> Vec<u8> {
    let palettes = random.below(5) as usize;
    let has_map = random.one_in(2);
    // With the palettes first, FFmpeg takes the start of the tiles for the map.
    let has_palette_last = has_map || palettes > 1 || random.one_in(2);
    let cells = size.0 * size.1;
    let count = match has_map {
        true => 1 + random.below(cells.min(511) as u32) as usize,
        false => cells,
    };
    let tiles = simple(random, 32 * count, 256);
    let colors = bytes(random, 18 * palettes);
    let map = match has_map {
        true => bytes(random, 2 * cells),
        false if palettes < 2 => Vec::new(),
        false => bytes(random, (cells * palettes.div_ceil(2)).div_ceil(8)),
    };
    let data = match has_palette_last {
        true => [tiles, colors, map],
        false => [colors, tiles, map],
    }
    .concat();
    let kinds = [
        (0xc1, 0, 0),
        (0xe7, 12, 1),
        (0xcb, 12, 1),
        (0xcd, 12, 1),
        (0xc9, 13, 1),
        (0xc8, 13, 0),
        (0xc7, 13, 1),
        (0xc6, 13, 0),
    ];
    let (kind, bits, more) = kinds[random.below(8) as usize];
    let mut packet = vec![0; 8];
    packet[0] = kind;
    let flags = u8::from(has_palette_last) << 2 | u8::from(has_map) << 7;
    packet.extend([flags, palettes as u8, size.0 as u8, size.1 as u8]);
    if has_map {
        packet.extend((count as u16).to_be_bytes());
    }
    match kind {
        0xc1 => packet.extend(data),
        0xe7 => {
            let mut rest = &data[..];
            let parts = [(); 3].map(|()| {
                let part = rest.split_at(random.below(rest.len().min(20_000) as u32 + 1) as usize);
                rest = part.1;
                match random.one_in(2) {
                    true => (0x8000 | part.0.len(), part.0.to_vec()),
                    false => {
                        let packed = pack_sga(random, part.0, bits, more);
                        (packed.len(), packed)
                    }
                }
            });
            packet.extend(parts.iter().flat_map(|part| (part.0 as u16).to_be_bytes()));
            packet.extend(parts.into_iter().flat_map(|part| part.1));
            packet.extend(rest);
        }
        _ => packet.extend(pack_sga(random, &data, bits, more)),
    }
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_sga_matches_ffmpeg() {
    compare(Codec::Sga, "sga", |random| {
        let size = (1 + random.below(40), 1 + random.below(28));
        let size = (size.0 as usize, size.1 as usize);
        Video {
            size: (8 * size.0, 8 * size.1),
            config: Vec::new(),
            packets: (0..1 + random.below(5))
                .map(|_| write_sga(random, size))
                .collect(),
            kind: "pal8",
        }
    });
}
