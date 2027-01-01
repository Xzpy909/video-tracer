//! Random videos, whose frames are compared with those of FFmpeg.

use std::fs;

use super::dxv_planes::{Plane, read_operations};
use super::{Numbers, unpack};
use crate::codec::Codec;
use crate::random::{Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Writes bits into bytes from the lowest one on.
#[derive(Default)]
pub(super) struct SmallBits {
    pub bytes: Vec<u8>,
    count: usize,
}

impl SmallBits {
    pub fn put(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) << (self.count % 8)) as u8;
            self.count += 1;
        }
    }
}

/// Random bytes, parts of which repeat.
fn random_bytes(random: &mut Random, size: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        let most = if random.one_in(10) { 400 } else { 20 };
        let length = 1 + random.below(most) as usize;
        if random.one_in(2) || bytes.is_empty() {
            bytes.extend((0..length).map(|_| random.below(256) as u8));
        } else {
            let distance = 1 + random.below(bytes.len().min(300) as u32) as usize;
            let start = bytes.len() - distance;
            (start..start + length).for_each(|at| bytes.push(bytes[at]));
        }
    }
    bytes.truncate(size);
    bytes
}

/// Some new bytes, and then how far back to repeat how many others.
type Step<'a> = (&'a [u8], usize, usize);

/// Divides data into steps, which repeat at least four bytes. Only the last one repeats nothing.
fn split<'a>(random: &mut Random, data: &'a [u8]) -> Vec<Step<'a>> {
    let mut steps = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < data.len() {
        let distance = 1 + random.below(300) as usize;
        let near = (1..=at.min(300)).map(|near| 1 + (near + distance) % 300);
        let repeats = |distance: usize| {
            let pairs = data[at..].iter().zip(&data[at - distance..]);
            pairs.take_while(|(a, b)| a == b).count()
        };
        let found = near
            .filter(|&near| near <= at)
            .map(|near| (near, repeats(near)))
            .find(|(_, length)| *length >= 4);
        let Some((distance, length)) = found.filter(|_| !random.one_in(8)) else {
            at += 1;
            continue;
        };
        let length = match random.one_in(3) {
            true => 4 + random.below(length as u32 - 3) as usize,
            false => length,
        };
        steps.push((&data[start..at], distance, length));
        at += length;
        start = at;
    }
    steps.push((&data[start..], 0, 0));
    steps
}

fn pack_snappy(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let mut size = data.len();
    while size > 127 {
        packed.push(size as u8 | 0x80);
        size >>= 7;
    }
    packed.push(size as u8);
    for (new, distance, mut length) in split(random, data) {
        if !new.is_empty() {
            let size = new.len() - 1;
            let bytes = if size < 60 {
                0
            } else {
                1 + random.below(4) as usize
            };
            let bytes = if size > 255 { bytes.max(2) } else { bytes };
            packed.push(if bytes > 0 { 59 + bytes } else { size } as u8 * 4);
            packed.extend(&size.to_le_bytes()[..bytes]);
            packed.extend(new);
        }
        while length > 0 {
            let part = length.min(1 + random.below(64) as usize);
            if (4..12).contains(&part) && random.one_in(2) {
                packed.push((1 | (part - 4) << 2 | distance >> 8 << 5) as u8);
                packed.push(distance as u8);
            } else if random.one_in(4) {
                packed.push((3 | (part - 1) << 2) as u8);
                packed.extend((distance as u32).to_le_bytes());
            } else {
                packed.push((2 | (part - 1) << 2) as u8);
                packed.extend((distance as u16).to_le_bytes());
            }
            length -= part;
        }
    }
    packed
}

fn pack_lzf(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    for (new, distance, mut length) in split(random, data) {
        for new in new.chunks(32) {
            packed.push(new.len() as u8 - 1);
            packed.extend(new);
        }
        while length > 0 {
            // At least three bytes have to be left each time.
            let part = match length {
                0..=264 => length,
                _ => 200,
            };
            let far = distance - 1;
            packed.push(((part - 2).min(7) << 5 | far >> 8) as u8);
            if part >= 9 {
                packed.push((part - 9) as u8);
            }
            packed.push(far as u8);
            length -= part;
        }
    }
    // FFmpeg stops when there are two bytes left.
    packed.extend([0, 0]);
    packed
}

fn pack_lz4(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let put_length = |packed: &mut Vec<u8>, length: usize| {
        if let Some(more) = length.checked_sub(15) {
            packed.resize(packed.len() + more / 255, 255);
            packed.push((more % 255) as u8);
        }
    };
    for (new, distance, length) in split(random, data) {
        let more = length.saturating_sub(4);
        packed.push((new.len().min(15) << 4 | more.min(15)) as u8);
        put_length(&mut packed, new.len());
        packed.extend(new);
        if length > 0 {
            packed.extend((distance as u16).to_le_bytes());
            put_length(&mut packed, more);
        }
    }
    packed
}

#[test]
fn packed_data_stays_the_same() {
    for seed in 0..200 {
        let random = &mut Random::new(seed);
        let size = 1 + random.below(3000) as usize;
        let data = random_bytes(random, size);
        let mut output = vec![7];
        unpack::snappy(&pack_snappy(random, &data), size, &mut output).unwrap();
        assert!(output[1..] == data, "Snappy, seed {seed}");
        assert!(unpack::lzf(&pack_lzf(random, &data), size) == (data.clone(), Ok(())));
        assert!(unpack::lz4(&pack_lz4(random, &data), size) == (data, Ok(())));
    }
}

/// Turns pixels with red, green, blue and another byte into planes with green, blue and red, and
/// if it has a meaning, the other one.
fn separate(pixels: &[u8], frame: usize, has_alpha: bool) -> Vec<u8> {
    let planes: &[usize] = if has_alpha { &[1, 2, 0, 3] } else { &[1, 2, 0] };
    let frames = pixels.chunks(4 * frame);
    let planes = frames.flat_map(|pixels| {
        let plane = |&plane: &usize| pixels.iter().skip(plane).step_by(4).copied();
        planes.iter().flat_map(plane)
    });
    planes.collect()
}

fn write_section(random: &mut Random, kind: u8, data: &[u8], can_be_long: bool) -> Vec<u8> {
    let size = data.len() as u32;
    let mut section = Vec::new();
    if can_be_long && random.one_in(3) {
        section.extend([0, 0, 0, kind]);
        section.extend(size.to_le_bytes());
    } else {
        section.extend(&size.to_le_bytes()[..3]);
        section.push(kind);
    }
    section.extend(data);
    section
}

/// Writes a texture in a section. FFmpeg does not take long ones if there are several.
fn write_hap(random: &mut Random, kind: u8, size: usize, can_be_long: bool) -> Vec<u8> {
    let texture = random_bytes(random, size);
    match random.below(4) {
        0 => return write_section(random, 0xa0 | kind, &texture, can_be_long),
        1 => {
            let packed = pack_snappy(random, &texture);
            return write_section(random, 0xb0 | kind, &packed, can_be_long);
        }
        _ => {}
    }
    let (mut ways, mut sizes, mut parts) = (Vec::new(), Vec::new(), Vec::new());
    let mut rest = &texture[..];
    while !rest.is_empty() {
        let size = match random.one_in(4) {
            true => rest.len(),
            false => 1 + random.below(rest.len() as u32) as usize,
        };
        let (part, others) = rest.split_at(size);
        rest = others;
        let is_packed = random.one_in(2);
        ways.push(if is_packed { 0xb } else { 0xa });
        parts.push(match is_packed {
            true => pack_snappy(random, part),
            false => part.to_vec(),
        });
        sizes.extend((parts.last().unwrap().len() as u32).to_le_bytes());
    }
    let mut tables = vec![(2, ways), (3, sizes)];
    let mut order: Vec<_> = (0..parts.len()).collect();
    if random.one_in(2) {
        // With places the parts can come in any order.
        let count = order.len() as u32;
        order.rotate_left(random.below(count) as usize);
        let mut places = vec![0; 4 * parts.len()];
        let mut next = 0;
        for &index in &order {
            places[4 * index..][..4].copy_from_slice(&(next as u32).to_le_bytes());
            next += parts[index].len();
        }
        tables.push((4, places));
    }
    let count = tables.len() as u32;
    tables.rotate_left(random.below(count) as usize);
    let tables: Vec<_> = tables
        .iter()
        .flat_map(|(kind, table)| write_section(random, *kind, table, true))
        .collect();
    let mut all = write_section(random, 1, &tables, true);
    all.extend(order.iter().flat_map(|&index| &parts[index]));
    write_section(random, 0xc0 | kind, &all, can_be_long)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_hap_matches_ffmpeg() {
    for_each_seed("hap.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(60) as usize);
        let blocks = size[0].div_ceil(4) * size[1].div_ceil(4);
        let kind = random.below(5) as usize;
        let tag = [b"Hap1", b"Hap5", b"HapY", b"HapA", b"HapM"][kind];
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| match kind {
                0 => write_hap(random, 0xb, 8 * blocks, true),
                1 => write_hap(random, 0xe, 16 * blocks, true),
                2 => write_hap(random, 0xf, 16 * blocks, true),
                3 => write_hap(random, 0x1, 8 * blocks, true),
                _ => {
                    let mut both = write_hap(random, 0xf, 16 * blocks, false);
                    both.extend(write_hap(random, 0x1, 8 * blocks, false));
                    write_section(random, 0xd, &both, false)
                }
            })
            .collect();
        let file = avi(*tag, (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &["-c:v", "hap"]);
        if kind != 3 {
            expected = separate(&expected, size[0] * size[1], matches!(kind, 1 | 4));
        }
        (decode_avi(Codec::Hap, &file), expected)
    });
}

/// Writes choices with two bits into numbers that are between the other data.
#[derive(Default)]
struct Choices {
    place: usize,
    count: u32,
}

impl Choices {
    fn put(&mut self, output: &mut Vec<u8>, choice: u32) {
        if self.count.is_multiple_of(16) {
            self.place = output.len();
            output.extend([0; 4]);
        }
        let shift = 2 * (self.count % 16);
        output[self.place + shift as usize / 8] |= (choice << (shift % 8)) as u8;
        self.count += 1;
    }

    /// Writes how far back to go. `at` is how many blocks there are already.
    fn put_distance(&mut self, random: &mut Random, output: &mut Vec<u8>, at: usize) -> bool {
        let choice = match random.below(5) {
            0 | 1 => 0,
            2 => 1,
            _ if at < 2 => 1,
            3 => 2,
            _ if at < 0x102 => 2,
            _ => 3,
        };
        self.put(output, choice);
        match choice {
            2 => output.push(random.below(at as u32 - 1).min(255) as u8),
            3 => output.extend((random.below(at as u32 - 0x101) as u16).to_le_bytes()),
            _ => {}
        }
        choice == 0
    }

    fn put_pair(&mut self, random: &mut Random, output: &mut Vec<u8>, at: usize) {
        if self.put_distance(random, output, at) {
            for _ in 0..2 {
                if self.put_distance(random, output, at) {
                    put_random(random, output, 4);
                }
            }
        }
    }
}

fn put_random(random: &mut Random, output: &mut Vec<u8>, count: usize) {
    output.extend((0..count).map(|_| random.below(256) as u8));
}

/// Writes a length, and adds to it if it is too large for a byte.
fn put_length(output: &mut Vec<u8>, length: usize) {
    output.push(length.min(255) as u8);
    let mut more = length.checked_sub(255);
    while let Some(left) = more {
        output.extend((left.min(0xffff) as u16).to_le_bytes());
        more = left.checked_sub(0xffff);
    }
}

fn write_dxv_colors(random: &mut Random, blocks: usize) -> Vec<u8> {
    let mut output = Vec::new();
    put_random(random, &mut output, 8);
    let mut choices = Choices::default();
    for at in 1..blocks {
        choices.put_pair(random, &mut output, at);
    }
    output
}

fn write_dxv_transparent(random: &mut Random, blocks: usize) -> Vec<u8> {
    let mut output = Vec::new();
    put_random(random, &mut output, 16);
    let mut choices = Choices::default();
    let mut same = 0;
    let mut at = 1;
    while at < blocks {
        if same > 0 {
            same -= 1;
        } else {
            // The longest lengths are only possible in large pictures.
            let most = if random.one_in(8) { 600 } else { 5 };
            let length = random.below(most) as usize;
            let choice = match random.below(4) {
                2 if at < 2 => 3,
                choice => choice,
            };
            choices.put(&mut output, choice);
            match choice {
                0 => {
                    let length = length.min(blocks - at - 1);
                    put_length(&mut output, length);
                    at += length + 1;
                    continue;
                }
                1 => {
                    put_length(&mut output, length);
                    same = length;
                }
                2 => {
                    let distance = random.below(at as u32 - 1) as u16;
                    output.extend(distance.to_le_bytes());
                }
                _ => put_random(random, &mut output, 8),
            }
        }
        choices.put_pair(random, &mut output, at);
        at += 1;
    }
    output
}

/// How many operations there are.
const OPERATIONS: usize = 18;

/// Writes operations. Which ones come out of the packed form is left to chance.
fn write_operations(random: &mut Random, count: usize) -> Vec<u8> {
    let operation = |random: &mut Random| random.below(OPERATIONS as u32) as u8;
    let high = 4 * random.below(64) as u8;
    match random.below(4) {
        0 => {
            let mut output = vec![high];
            output.extend((0..count).map(|_| operation(random)));
            return output;
        }
        1 => return vec![high | 1, operation(random)],
        _ => {}
    }
    let mut bits = SmallBits::default();
    bits.put(2 + random.below(2), 2);
    let (mut left, mut size) = (1024, 10);
    for index in 0..OPERATIONS {
        let count = match index {
            _ if left == 0 => break,
            _ if index + 1 == OPERATIONS => left,
            _ => {
                let most = 1 + random.below(300);
                random.below(left.min(most))
            }
        };
        // The last one cannot have all states.
        let count = count.max(u32::from(index == 0));
        bits.put(count, size);
        left -= count;
        if left < 1 << (size - 1) {
            size -= 1;
        }
    }
    let mut output = bits.bytes;
    output.resize(output.len().next_multiple_of(2), 0);
    let packed = 10 * (count as u32 + 1) + random.below(20);
    output.extend((32 + packed).to_le_bytes());
    put_random(random, &mut output, packed.div_ceil(8) as usize);
    output
}

/// Writes a texture with one or two planes.
fn write_dxv_planes<const COUNT: usize>(random: &mut Random, blocks: usize) -> Vec<u8> {
    let step = 8 * COUNT;
    let mut output = Vec::new();
    let mut texture = Vec::new();
    let mut all = Vec::new();
    let mut counts = Vec::new();
    let mut planes = [(); COUNT].map(|()| {
        // Not all of them are always needed.
        let count = blocks - random.below(blocks.min(2) as u32) as usize;
        let packed = write_operations(random, count);
        let operations = read_operations(&mut Numbers(&packed), count).unwrap();
        all.extend(packed);
        counts.extend((count as u32).to_le_bytes());
        (
            Plane::new(operations.clone(), step),
            operations.into_iter(),
            0,
        )
    });
    // Few different values make it likely that parts of blocks are known.
    let some = [1, 3, 256][random.below(3) as usize];
    let byte = |random: &mut Random| random.below(some) as u8;
    for (plane, ..) in &mut planes {
        let block = [(); 8].map(|()| byte(random));
        plane.add(&mut texture, block);
        output.extend(block);
    }
    for at in 1..blocks {
        for (plane, operations, same) in &mut planes {
            let start = output.len();
            if *same > 0 {
                *same -= 1;
            } else {
                let operation = operations.next().unwrap();
                let pick = |random: &mut Random, table: &[Option<usize>; 256]| {
                    let first = random.below(256) as usize;
                    let all = (0..256).map(|index| (first + index) % 256);
                    all.into_iter().find(|&at| table[at].is_some()).unwrap() as u8
                };
                let mut new = 0;
                match operation {
                    0 => {
                        let most = if random.one_in(10) { 600 } else { 4 };
                        let length = random.below(most) as usize;
                        put_length(&mut output, length);
                        *same = length + 3;
                    }
                    1 => {}
                    2 => output.extend((random.below(at as u32) as u16).to_le_bytes()),
                    _ => {
                        let (first, which) = ((operation - 3) / 5, (operation - 3) % 5);
                        match first {
                            0 => new += 2,
                            1 => output.push(pick(random, &plane.shades)),
                            _ => {}
                        }
                        for bit in [1, 2] {
                            if which < 4 {
                                match which & bit {
                                    0 => new += 3,
                                    _ => output.push(pick(random, &plane.halves)),
                                }
                            }
                        }
                        if which == 4 {
                            output.extend((random.below(at as u32) as u16).to_le_bytes());
                        }
                    }
                }
                output.extend((0..new).map(|_| byte(random)));
            }
            plane
                .read_block(&mut Numbers(&output[start..]), &mut texture)
                .unwrap();
        }
    }
    let size = 4 * (COUNT + 1);
    let start = ((size + output.len()) as u32).to_le_bytes();
    [start.to_vec(), counts, output, all].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dxv_matches_ffmpeg() {
    for_each_seed("dxv.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let kind = random.below(6) as usize;
        let has_planes = matches!(kind, 2 | 3);
        let most = if random.one_in(10) { 200 } else { 60 };
        // FFmpeg only knows sizes for planes that are a multiple of 8.
        let size = [(); 2].map(|()| match has_planes {
            true => 8 * (1 + random.below(most / 8) as usize) - 2 * random.below(2) as usize,
            false => 8 + random.below(most) as usize,
        });
        let blocks = size[0].div_ceil(4) * size[1].div_ceil(4);
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let is_packed = !random.one_in(4) || has_planes;
                let size = if kind == 1 || kind == 5 { 16 } else { 8 } * blocks;
                if kind > 3 {
                    let texture = random_bytes(random, size);
                    let texture = match is_packed {
                        true => pack_lzf(random, &texture),
                        false => texture,
                    };
                    let how = if is_packed { 0 } else { 0x80 };
                    let what = [[0x20, 0x02], [0x40, 0x42]][kind - 4][random.below(2) as usize];
                    let mut packet = texture.len().to_le_bytes()[..3].to_vec();
                    packet.push(how | what);
                    packet.extend(texture);
                    return packet;
                }
                let texture = match kind {
                    _ if !is_packed => random_bytes(random, size),
                    0 => write_dxv_colors(random, blocks),
                    1 => write_dxv_transparent(random, blocks),
                    2 => write_dxv_planes::<1>(random, blocks),
                    _ => write_dxv_planes::<2>(random, blocks),
                };
                let colors = match has_planes {
                    true => write_dxv_planes::<2>(random, blocks / 4),
                    false => Vec::new(),
                };
                let mut packet = [b"1TXD", b"5TXD", b"6GCY", b"01GY"][kind].to_vec();
                packet.extend([4, 0, u8::from(!is_packed), 0]);
                packet.extend(((texture.len() + colors.len()) as u32).to_le_bytes());
                [packet, texture, colors].concat()
            })
            .collect();
        let file = avi(*b"DXD3", (size[0], size[1]), &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &["-c:v", "dxv"]);
        if !has_planes {
            expected = separate(&expected, size[0] * size[1], kind == 1 || kind == 5);
        }
        (decode_avi(Codec::Dxv, &file), expected)
    });
}

fn write_notchlc(random: &mut Random, (width, height): (usize, usize), has_alpha: bool) -> Vec<u8> {
    let parts = width.div_ceil(16) * height.div_ceil(16);
    let (across, down) = (width.div_ceil(4), height.div_ceil(4));
    let mut luma_rows = Vec::new();
    let mut luma_blocks = Vec::new();
    let mut luma = Vec::new();
    for _ in 0..down {
        luma_rows.extend((luma.len() as u32).to_le_bytes());
        let mut bits = SmallBits::default();
        for _ in 0..across {
            let ends = [random.below(4096), random.below(4096)];
            let sizes = match random.one_in(2) {
                true => 0x55 * random.below(4),
                false => random.below(256),
            };
            luma_blocks.extend((ends[0] | ends[1] << 12 | sizes << 24).to_le_bytes());
            for row in 0..4 {
                let count = 4 * (1 + (sizes >> (2 * row) & 3));
                bits.put(random.below(1 << count), count);
            }
        }
        luma.extend(bits.bytes);
    }
    let (mut color_parts, mut colors, mut alpha_parts) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..parts {
        color_parts.extend((colors.len() as u32 / 4).to_le_bytes());
        let are_whole = match random.one_in(2) {
            true => 0,
            false => random.below(16),
        };
        let has_small = random.one_in(2);
        colors.extend((are_whole as u16).to_le_bytes());
        colors.extend(
            (if has_small {
                1 + random.below(15) as u16
            } else {
                0
            })
            .to_le_bytes(),
        );
        let squares = match (are_whole, has_small) {
            (0, false) => 1,
            (_, false) => are_whole.count_ones(),
            _ => 16 - 3 * are_whole.count_ones(),
        };
        put_random(random, &mut colors, 8 * squares as usize);
        if has_alpha {
            // FFmpeg does not know how the values in between are stored.
            let kinds = random.below(1 << 16) | random.below(1 << 16) << 16;
            alpha_parts.extend((kinds & 0x5555_5555).to_le_bytes());
            alpha_parts.extend([0; 4]);
        }
    }
    let luma_rows_at = 40;
    let color_parts_at = luma_rows_at + luma_rows.len();
    let luma_blocks_at = color_parts_at + color_parts.len();
    let alpha_parts_at = luma_blocks_at + luma_blocks.len();
    let colors_at = alpha_parts_at + alpha_parts.len();
    let end = colors_at + colors.len() + luma.len();
    let header = [
        width,
        height,
        color_parts_at / 4,
        luma_blocks_at / 4,
        alpha_parts_at / 4,
        colors_at / 4,
        luma.len(),
        colors.len() / 4,
        0,
        end,
    ];
    let header = header
        .iter()
        .flat_map(|&value| (value as u32).to_le_bytes());
    let data: Vec<u8> = header
        .chain(luma_rows)
        .chain(color_parts)
        .chain(luma_blocks)
        .chain(alpha_parts)
        .chain(colors)
        .chain(luma)
        .collect();
    let way = random.below(2);
    let packed = match way {
        0 => pack_lzf(random, &data),
        _ => pack_lz4(random, &data),
    };
    let header = [data.len() as u32, packed.len() as u32, way];
    let header = header.iter().flat_map(|value| value.to_le_bytes());
    b"1CLN"
        .iter()
        .copied()
        .chain(header)
        .chain(packed)
        .collect()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_notchlc_matches_ffmpeg() {
    for_each_seed("nlc1.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(70) as usize);
        let size = (size[0], size[1]);
        let has_alpha = random.one_in(2);
        let packets: Vec<_> = (0..1 + random.below(2))
            .map(|_| write_notchlc(random, size, has_alpha))
            .collect();
        let file = avi(*b"nlc1", size, &[], &packets);
        fs::write(path, &file).unwrap();
        let mut expected = ffmpeg(path, &[]);
        if !has_alpha {
            let frame = 2 * size.0 * size.1;
            let frames = expected.chunks(4 * frame);
            expected = frames
                .flat_map(|planes| &planes[..3 * frame])
                .copied()
                .collect();
        }
        (decode_avi(Codec::NotchLc, &file), expected)
    });
}
