//! Writes videos in the formats of games that split pictures into blocks with random contents.

use super::super::bytes;
use super::four_x::{Tree, VECTORS};
use super::random::{Video, compare, word};
use crate::Codec;
use crate::random::{BitWriter, Random};

/// A video of Interplay MVE while it is written.
struct Mve {
    size: (usize, usize),
    has_15_bits: bool,
    /// How many pictures there were, and how many of them were of the third way.
    number: u32,
    changed: u32,
    /// Whether all pictures are shown.
    is_plain: bool,
}

impl Mve {
    /// The place of a block, as pixels.
    fn place(&self, at: usize) -> (i32, i32) {
        let across = self.size.0 / 8;
        ((at % across * 8) as i32, (at / across * 8) as i32)
    }

    fn is_inside(&self, (x, y): (i32, i32)) -> bool {
        let (width, height) = (self.size.0 as i32, self.size.1 as i32);
        (0..=width - 8).contains(&x) && (0..=height - 8).contains(&y)
    }

    /// The colors and bits of a block.
    fn colors(&self, random: &mut Random, kind: u8) -> Vec<u8> {
        let size = if self.has_15_bits { 2 } else { 1 };
        let mut data = Vec::new();
        // Returns whether the first two of these colors say that the plain way comes.
        let add = |random: &mut Random, data: &mut Vec<u8>, count: usize| {
            let new = bytes(random, size * count);
            data.extend(&new);
            match self.has_15_bits {
                true => new[1] & 0x80 == 0,
                false => count == 1 || new[0] <= new[1],
            }
        };
        match kind {
            7 => {
                let bits = if add(random, &mut data, 2) { 8 } else { 2 };
                data.extend(bytes(random, bits));
            }
            8 | 10 => {
                let (colors, bits) = if kind == 8 { (2, 2) } else { (4, 4) };
                if add(random, &mut data, colors) {
                    data.extend(bytes(random, bits));
                    for _ in 0..3 {
                        add(random, &mut data, colors);
                        data.extend(bytes(random, bits));
                    }
                } else {
                    data.extend(bytes(random, 2 * bits));
                    add(random, &mut data, colors);
                    data.extend(bytes(random, 2 * bits));
                }
            }
            9 => {
                let first = add(random, &mut data, 2);
                let second = add(random, &mut data, 2);
                let bits = match (first, second) {
                    (true, true) => 16,
                    (true, false) => 4,
                    _ => 8,
                };
                data.extend(bytes(random, bits));
            }
            _ => {
                let count = [64, 16, 4, 1, 2][usize::from(kind) - 11];
                add(random, &mut data, count);
            }
        }
        data
    }

    /// A picture where each block has a kind.
    fn kinds(&self, random: &mut Random) -> Vec<Vec<u8>> {
        let (mut data, mut vectors, mut kinds) = (Vec::new(), Vec::new(), Vec::new());
        for at in 0..self.size.0 * self.size.1 / 64 {
            let (x, y) = self.place(at);
            let (kind, vector) = loop {
                let kind = random.below(16) as u8;
                let vector = bytes(random, 2);
                let needs = match kind {
                    0 | 4 | 5 => 1,
                    1 | 2 => 2,
                    6 | 15 if self.has_15_bits => 2,
                    6 => continue,
                    _ => 0,
                };
                if self.number < needs {
                    continue;
                }
                let byte = i32::from(vector[0]);
                let far = match byte {
                    0..56 => (8 + byte % 7, byte / 7),
                    _ => ((byte - 56) % 29 - 14, 8 + (byte - 56) / 29),
                };
                let (right, down) = match kind {
                    2 => far,
                    3 => (-far.0, -far.1),
                    4 => (byte % 16 - 8, byte / 16 - 8),
                    5 | 6 => (i32::from(vector[0] as i8), i32::from(vector[1] as i8)),
                    _ => (0, 0),
                };
                if self.is_inside((x + right, y + down)) {
                    break (kind, vector);
                }
            };
            match at % 2 {
                0 => kinds.push(kind),
                _ => *kinds.last_mut().unwrap() |= kind << 4,
            }
            match kind {
                2..5 if self.has_15_bits => vectors.push(vector[0]),
                2..5 => data.push(vector[0]),
                5 | 6 => data.extend(vector),
                0 | 1 => {}
                15 if self.has_15_bits => {}
                _ => data.extend(self.colors(random, kind)),
            }
        }
        if self.has_15_bits {
            data.splice(..0, word(data.len() + 2));
        }
        data.splice(..0, [0; 14]);
        data.extend(vectors);
        vec![data, kinds, Vec::new()]
    }

    /// The numbers of some blocks, and the new pixels.
    fn numbers(&self, random: &mut Random, blocks: &[usize], can_use_all: bool) -> [Vec<u8>; 2] {
        let has_last = match self.changed {
            0 => self.number > 0,
            _ => true,
        };
        let (mut numbers, mut data) = (Vec::new(), Vec::new());
        for &at in blocks {
            let (x, y) = self.place(at);
            let is_last = has_last && random.one_in(2);
            let found = (0..10).find_map(|_| {
                let (right, down) = match random.one_in(2) {
                    true => (random.signed(20), random.signed(20)),
                    false => (random.signed(self.size.0 as i32), random.signed(40)),
                };
                // What this picture has already.
                let is_done = down <= -8 || down <= 0 && right <= -8;
                let distance = down * self.size.0 as i32 + right;
                let is_apart = right.abs() >= 8 || down.abs() >= 8;
                (self.is_inside((x + right, y + down))
                    && (is_last || is_done || can_use_all && is_apart)
                    && distance.abs() < 0x4000)
                    .then_some(distance)
            });
            let Some(distance) = found.filter(|_| !random.one_in(3)) else {
                numbers.extend([0; 2]);
                data.extend(bytes(random, 64));
                continue;
            };
            let base = if is_last { 0xc000 } else { 0x4000 };
            numbers.extend(word((base + distance) as usize));
        }
        [numbers, data]
    }

    fn write(&mut self, random: &mut Random) -> Vec<u8> {
        let count = self.size.0 * self.size.1 / 64;
        let kind = match self.has_15_bits {
            true => 0x11,
            false => [6, 0x10, 0x11][random.below(3) as usize],
        };
        let parts = match kind {
            6 => {
                let blocks: Vec<_> = (0..count).collect();
                let can_use_all = self.is_plain && self.number > 3;
                let changed = std::mem::replace(&mut self.changed, 0);
                let [numbers, data] = self.numbers(random, &blocks, can_use_all);
                self.changed = changed;
                vec![
                    [vec![0; 14], numbers, data].concat(),
                    Vec::new(),
                    Vec::new(),
                ]
            }
            0x10 => {
                // At first, nothing can be left out, because it would not be defined.
                let can_skip = self.number > 0 && self.changed > 1;
                let changes: Vec<_> = (0..count).map(|_| !can_skip || random.one_in(2)).collect();
                let mut map = Vec::new();
                let mut left = &changes[..];
                while !left.is_empty() {
                    let size = 1 + random.below(left.len().min(15) as u32) as usize;
                    let (part, rest) = left.split_at(size);
                    left = rest;
                    let bits = part
                        .iter()
                        .fold(0, |bits, is_new| bits << 1 | usize::from(*is_new));
                    map.extend(word((bits << 1 | 1) << (15 - size)));
                }
                let blocks: Vec<_> = (0..count).filter(|at| changes[*at]).collect();
                let number = self.number;
                if self.changed == 0 {
                    self.number = 0;
                }
                let [mut numbers, data] = self.numbers(random, &blocks, can_skip);
                self.number = number;
                self.changed += 1;
                // FFmpeg wants to have some.
                numbers.extend([0; 2]);
                vec![[vec![0; 14], data].concat(), numbers, map]
            }
            _ => self.kinds(random),
        };
        let is_shown = self.is_plain || self.number == 0 || !random.one_in(3);
        self.number += 1;
        let mut packet = vec![kind, u8::from(is_shown)];
        packet.extend(parts.iter().flat_map(|part| word(part.len())));
        packet.extend(parts.concat());
        packet
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_interplayvideo_matches_ffmpeg() {
    compare(Codec::InterplayMve, "interplayvideo", |random| {
        let mut video = Mve {
            size: (
                8 * (2 + random.below(12) as usize),
                8 * (2 + random.below(8) as usize),
            ),
            has_15_bits: random.one_in(3),
            number: 0,
            changed: 0,
            is_plain: random.one_in(2),
        };
        let packets = (0..1 + random.below(9))
            .map(|_| video.write(random))
            .collect();
        Video {
            size: video.size,
            config: match video.has_15_bits {
                true => Vec::new(),
                false => bytes(random, 1024),
            },
            packets,
            kind: if video.has_15_bits { "rgb555" } else { "pal8" },
        }
    });
}

/// The parts of a picture of 4X Movie that changes the last one.
struct Changes {
    is_new: bool,
    size: (usize, usize),
    bits: BitWriter,
    colors: Vec<u8>,
    vectors: Vec<u8>,
}

impl Changes {
    fn write(&mut self, random: &mut Random, at: usize, (down, across): (u32, u32)) {
        // The number of each kind, without those that are not possible here.
        let mut kinds = vec![0, 1, 2, 3, 4, 5];
        if down == 0 {
            kinds.retain(|kind| *kind != 1);
        }
        if across == 0 {
            kinds.retain(|kind| *kind != 2);
        }
        if down + across < 2 {
            kinds = vec![0, 3, 4, 5, 6];
        }
        let mut kind = kinds[random.below(kinds.len() as u32) as usize];
        let (width, height) = self.size;
        let end = (height - (1 << down) + 1) * width - (1 << across);
        let mut vector = 0;
        if kind == 0 || kind == 4 {
            let found = (0..20).find_map(|_| {
                let byte = match random.one_in(2) {
                    true => random.below(256) as u8,
                    false => random.below(30) as u8,
                };
                let (x, y) = match self.is_new {
                    true => VECTORS[usize::from(byte)],
                    false => ((byte & 15) as i8 - 8, (byte >> 4) as i8 - 8),
                };
                let from = at as isize + isize::from(y) * width as isize + isize::from(x);
                (0..=end as isize).contains(&from).then_some(byte)
            });
            match found {
                Some(byte) => vector = byte,
                None => kind = 3,
            }
        }
        if !self.is_new {
            // The order is another one in old versions.
            let place = kinds.iter().position(|k| *k == 3).unwrap();
            kinds.remove(place);
            kinds.insert(0, 3);
        }
        let place = kinds.iter().position(|k| *k == kind).unwrap() as u32;
        let last = kinds.len() as u32 - 1;
        let bits = &mut self.bits;
        match (self.is_new, place) {
            (true, _) => {
                (0..place).for_each(|_| bits.put(1, 1));
                if place < last {
                    bits.put(0, 1);
                }
            }
            (_, 0 | 1) => bits.put(place, 2),
            _ if last == 5 => bits.put(4 + place - 2, 3),
            (_, 2) => bits.put(2, 2),
            _ => bits.put(6 + place - 3, 3),
        }
        match kind {
            1 => {
                self.write(random, at, (down - 1, across));
                self.write(random, at + (width << (down - 1)), (down - 1, across));
            }
            2 => {
                self.write(random, at, (down, across - 1));
                self.write(random, at + (1 << (across - 1)), (down, across - 1));
            }
            6 => self.colors.extend(bytes(random, 4)),
            _ => {}
        }
        if kind == 0 || kind == 4 {
            self.vectors.push(vector);
        }
        if kind == 4 || kind == 5 {
            self.colors.extend(bytes(random, 2));
        }
    }
}

/// Fills the last word, and turns the bytes around in each.
fn words(mut data: Vec<u8>) -> Vec<u8> {
    data.resize(data.len().next_multiple_of(4), 0);
    for word in data.as_chunks_mut::<4>().0 {
        word.reverse();
    }
    data
}

fn number(value: usize) -> [u8; 4] {
    (value as u32).to_le_bytes()
}

/// A whole picture with a transform.
fn four_x_whole(random: &mut Random, blocks: usize) -> Vec<u8> {
    let mut codes = vec![0u8];
    let rarity = 1 + random.below(6);
    for code in 1..=255u8 {
        if code == 0xf0 || code & 15 != 0 && code & 15 <= 10 {
            codes.extend(random.one_in(rarity).then_some(code));
        }
    }
    let mut table = Vec::new();
    let mut left = &codes[..];
    while let Some(&first) = left.first() {
        // One or more in a row.
        let most = (first..).zip(left).take_while(|(a, b)| a == *b).count();
        let count = 1 + random.below(most as u32) as usize;
        table.extend([first, left[count - 1]]);
        table.extend((0..count).map(|_| 1 + random.below(255) as u8));
        left = &left[count..];
    }
    table.push(0);
    let (tree, _) = Tree::read(&[&table[..], &[0; 4]].concat()).unwrap();
    table.resize(table.len().next_multiple_of(4), 0);
    let mut lengths = vec![(0u32, 0u32); tree.0.len() + usize::from(Tree::VALUES)];
    for (node, pair) in tree.0.iter().enumerate().rev() {
        let (code, length) = lengths[node + usize::from(Tree::VALUES)];
        for (bit, value) in pair.iter().enumerate() {
            lengths[usize::from(*value)] = (code << 1 | bit as u32, length + 1);
        }
    }
    let (mut prefixes, mut numbers) = (BitWriter::default(), BitWriter::default());
    let mut put = |random: &mut Random, code: usize| {
        let (value, length) = lengths[code];
        prefixes.put(value, length);
        let count = code as u32 & 15;
        if count > 0 && code < 256 {
            numbers.put(random.below(1 << count), count);
        }
    };
    let firsts: Vec<_> = codes.iter().filter(|code| **code < 16).collect();
    for _ in 0..blocks {
        let first = **firsts
            .get(random.below(firsts.len() as u32) as usize)
            .unwrap();
        put(random, first.into());
        let mut at = 1;
        while at < 64 {
            let code = match random.one_in(8) {
                true => 0,
                false => codes[random.below(codes.len() as u32) as usize],
            };
            let next = at + usize::from(code >> 4);
            if code == 0 || next >= 63 {
                put(random, 0);
                break;
            }
            put(random, code.into());
            at = next + 1;
        }
    }
    put(random, 256);
    let (numbers, prefixes) = (numbers.bytes, [table, words(prefixes.bytes)].concat());
    let mut data = number(numbers.len()).to_vec();
    data.extend(numbers);
    data.extend([number(prefixes.len() / 4), [0; 4]].concat());
    data.extend(prefixes);
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_4xm_matches_ffmpeg() {
    compare(Codec::FourXMovie, "4xm", |random| {
        let version = random.below(5) as usize;
        let size = (
            16 * (2 + random.below(5) as usize),
            16 * (1 + random.below(5) as usize),
        );
        let mut packets = Vec::new();
        for picture in 0..1 + random.below(6) as usize {
            let (name, data) = if picture == 0 || random.one_in(4) {
                let blocks = size.0 * size.1 / 256;
                match random.one_in(2) {
                    true => {
                        let mut data = bytes(random, 8 * blocks);
                        // The highest bit of both colors is 0.
                        for block in data.as_chunks_mut::<8>().0 {
                            block[1] &= 0x7f;
                            block[3] &= 0x7f;
                        }
                        (b"ifr2", data)
                    }
                    false => {
                        let data = four_x_whole(random, 6 * blocks);
                        (b"ifrm", [&[0; 4], &data[..]].concat())
                    }
                }
            } else {
                let mut changes = Changes {
                    is_new: version > 1,
                    size,
                    bits: BitWriter::default(),
                    colors: Vec::new(),
                    vectors: Vec::new(),
                };
                for y in (0..size.1).step_by(8) {
                    for x in (0..size.0).step_by(8) {
                        changes.write(random, y * size.0 + x, (3, 3));
                    }
                }
                let bits = words(changes.bits.bytes);
                let parts = [&bits, &changes.colors, &changes.vectors];
                let data = [&bits[..], &changes.colors, &changes.vectors].concat();
                match version {
                    0 | 1 => {
                        let sizes = [word(bits.len()), word(changes.colors.len())];
                        (b"pfrm", [&sizes.concat(), &data[..]].concat())
                    }
                    _ => {
                        let sizes = parts.map(|part| number(part.len()));
                        let data = [&[0; 8], &sizes.concat()[..], &data].concat();
                        if random.one_in(2) {
                            // FFmpeg counts the pictures for these.
                            let count = 1 + random.below(3) as usize;
                            for part in data.chunks(data.len().div_ceil(count)) {
                                let mut packet = b"cfrm".to_vec();
                                packet.extend(number(part.len() + 12));
                                packet.extend([0; 4]);
                                packet.extend([number(picture), number(data.len())].concat());
                                packet.extend(part);
                                packets.push(packet);
                            }
                            continue;
                        }
                        let name = if random.one_in(2) { b"pfrm" } else { b"pfr2" };
                        (name, [&[0; 4], &data[..]].concat())
                    }
                }
            };
            packets.push([&name[..], &number(data.len()), &data].concat());
        }
        Video {
            size,
            config: number(version << 16).to_vec(),
            packets,
            kind: if version > 2 { "rgb565" } else { "bgr555" },
        }
    });
}
