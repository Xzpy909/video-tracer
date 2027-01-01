//! Writes videos of LucasArts SMUSH with random contents.

use super::super::bytes;
use super::random::{Video, compare, simple, word};
use super::smush::{SMALL_VECTORS, VECTORS};
use crate::Codec;
use crate::random::Random;

/// Packs bytes into runs. Those of `0xff` are not repeated, because FFmpeg forgets their meaning
/// in one of the kinds of pictures.
fn pack(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let mut left = data;
    while let Some(&first) = left.first() {
        let same = left.iter().take_while(|next| **next == first).count();
        let is_run = same > 1 && first != 0xff;
        let most = if is_run { same } else { left.len() };
        let count = 1 + random.below(most.min(128) as u32) as usize;
        packed.push(((count - 1) << 1 | usize::from(is_run)) as u8);
        packed.extend(&left[..if is_run { 1 } else { count }]);
        left = &left[count..];
    }
    packed
}

fn chunk(packet: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    packet.extend(name);
    packet.extend((data.len() as u32).to_be_bytes());
    packet.extend(data);
    packet.resize(packet.len().next_multiple_of(2), 0);
}

/// Pictures that change others.
struct Blocks {
    size: (usize, usize),
    /// How many pixels there are with whole blocks.
    pixels: usize,
    number: u16,
    /// Bytes for each color in a picture.
    depth: usize,
}

impl Blocks {
    fn new(size: (usize, usize), depth: usize) -> Blocks {
        Blocks {
            size,
            pixels: size.0.next_multiple_of(8) * size.1.next_multiple_of(8),
            number: 0,
            depth,
        }
    }

    fn places(&self, size: usize) -> Vec<usize> {
        let rows = (0..self.size.1).step_by(size);
        let places = rows.flat_map(|y| (0..self.size.0).step_by(size).map(move |x| (x, y)));
        places.map(|(x, y)| y * self.size.0 + x).collect()
    }

    fn offset(&self, (x, y): (i8, i8)) -> isize {
        isize::from(x) + isize::from(y) * self.size.0 as isize
    }

    /// Whether a block is inside. `end` is where the old picture ends.
    fn is_inside(&self, at: usize, offset: isize, size: usize, end: usize) -> bool {
        let start = at as isize + offset;
        let last = start + ((size - 1) * self.size.0 + size) as isize;
        start >= 0 && last <= end as isize
    }

    /// A vector of a table that fits.
    fn vector(&self, random: &mut Random, at: usize, size: usize) -> u8 {
        loop {
            let code = random.below(0xf5) as u8;
            let offset = self.offset(VECTORS[usize::from(code)]);
            if self.is_inside(at, offset, size, self.pixels) {
                return code;
            }
        }
    }

    /// A block of version 47, or of one with 16 bits.
    fn block(&self, random: &mut Random, data: &mut Vec<u8>, at: usize, size: usize) {
        let has_bytes = self.depth == 1;
        let least = if has_bytes { 0xf8 } else { 0xf5 };
        if random.one_in(2) {
            data.push(self.vector(random, at, size));
            return;
        }
        let code = (least + random.below(0x100 - least)) as u8;
        data.push(code);
        let count = match (code, has_bytes) {
            (0xff, _) if size > 2 => {
                let half = size / 2;
                for at in [
                    at,
                    at + half,
                    at + half * self.size.0,
                    at + half * self.size.0 + half,
                ] {
                    self.block(random, data, at, half);
                }
                0
            }
            (0xff, true) => 4,
            (0xfe, true) => 1,
            (0xfd, true) => 3,
            (0xf7, false) if size == 2 => 4,
            (0xf7, false) => 3,
            (0xf8 | 0xff, false) if size == 2 => 8,
            (0xf8, false) => 5,
            (0xfe, false) => 2,
            (0xfd, false) => 1,
            (0xf5, false) => {
                let offset = (0..20).find_map(|_| {
                    let offset = random.signed(0x7fff.min(self.pixels as i32));
                    let is_inside = self.is_inside(at, offset as isize, size, self.pixels);
                    is_inside.then_some(offset)
                });
                data.extend(word(offset.unwrap_or(0) as usize));
                0
            }
            _ => 0,
        };
        data.extend(bytes(random, count));
    }

    fn write_37(&mut self, random: &mut Random) -> Vec<u8> {
        let pixels = self.size.0 * self.size.1;
        let kind = match self.number {
            0 => 2 * random.below(2),
            _ => random.below(5),
        } as u8;
        self.number += 1;
        let flags = random.below(8) as u8;
        let mut data = vec![kind, random.below(3) as u8];
        data.extend(bytes(random, 2));
        data.extend((pixels as u32).to_le_bytes());
        data.extend([0, 0, 0, 0, flags, 0, 0, 0]);
        match kind {
            0 => data.extend(simple(random, pixels, 256)),
            2 => {
                let new = simple(random, pixels, 256);
                data.extend(pack(random, &new));
            }
            1 => {
                let mut new = Vec::new();
                for _ in self.places(4) {
                    match random.below(4) {
                        0 => {
                            new.push(0xff);
                            new.extend(simple(random, 16, 255));
                        }
                        1 => new.push(random.below(255) as u8),
                        _ => new.push(random.below(3) as u8),
                    }
                }
                data.extend(pack(random, &new));
            }
            _ => {
                let mut skipped = 0;
                for _ in self.places(4) {
                    if skipped > 0 {
                        skipped -= 1;
                        continue;
                    }
                    let code = match random.below(4) {
                        0 => 0xfd + random.below(3),
                        1 => 0,
                        _ => random.below(0xfd),
                    } as u8;
                    data.push(code);
                    let count = match code {
                        0xff => 16,
                        0xfe if flags & 4 != 0 => 4,
                        0xfd if flags & 4 != 0 => 1,
                        0 if kind == 4 => {
                            skipped = random.below(20) as u8;
                            data.push(skipped);
                            0
                        }
                        _ => 0,
                    };
                    data.extend(bytes(random, count));
                }
            }
        }
        data
    }

    /// A picture with half of the width and height.
    fn half(&self, random: &mut Random) -> Vec<u8> {
        bytes(random, self.size.0.div_ceil(2) * self.size.1.div_ceil(2))
    }

    fn write_47(&mut self, random: &mut Random) -> Vec<u8> {
        if random.one_in(8) {
            self.number = 0;
        }
        let pixels = self.size.0 * self.size.1;
        let kind = match random.one_in(2) {
            true => 2,
            false => random.below(6),
        } as u8;
        let has_table = random.one_in(4);
        let mut data = word(self.number.into()).to_vec();
        self.number += 1;
        data.extend([kind, random.below(3) as u8, u8::from(has_table), 0, 0, 0]);
        data.extend(bytes(random, 6));
        data.extend((pixels as u32).to_le_bytes());
        data.extend([0; 8]);
        if has_table {
            data.extend(bytes(random, 0x8080));
        }
        match kind {
            0 => data.extend(simple(random, pixels, 256)),
            1 => data.extend(self.half(random)),
            2 => {
                for at in self.places(8) {
                    self.block(random, &mut data, at, 8);
                }
            }
            5 => {
                let new = simple(random, pixels, 256);
                data.extend(pack(random, &new));
            }
            _ => {}
        }
        data
    }

    fn block_48(&self, random: &mut Random, data: &mut Vec<u8>, at: usize) {
        let pixels = self.size.0 * self.size.1;
        let code = match random.one_in(3) {
            true => random.below(0xf7),
            false => 0xf7 + random.below(9),
        } as u8;
        // The size of the parts, and whether each has a byte or a word.
        let (size, has_bytes) = match code {
            0xfe => (8, false),
            0xfc => (4, true),
            0xfb => (4, false),
            0xf9 => (2, true),
            0xf8 => (2, false),
            0xf7 => {
                data.push(code);
                data.extend(bytes(random, 64));
                return;
            }
            0xfa | 0xfd | 0xff => {
                data.push(code);
                let count = [16, 0, 0, 4, 0, 1][usize::from(code - 0xfa)];
                data.extend(bytes(random, count));
                return;
            }
            _ => {
                let offset = self.offset(SMALL_VECTORS[0][usize::from(code)]);
                let is_inside = self.is_inside(at, offset, 8, pixels);
                data.push(if is_inside { code } else { 0 });
                return;
            }
        };
        data.push(code);
        for y in (0..8).step_by(size) {
            for x in (0..8).step_by(size) {
                let at = at + y * self.size.0 + x;
                loop {
                    let code = random.below(0x100);
                    let vector = SMALL_VECTORS[0].get(code as usize);
                    let offset = match has_bytes {
                        true => self.offset(vector.copied().unwrap_or((0, 0))),
                        false => random.signed(0x7fff.min(pixels as i32)) as isize,
                    };
                    if !self.is_inside(at, offset, size, pixels) {
                        continue;
                    }
                    match has_bytes {
                        true => data.push(code as u8),
                        false => data.extend(word(offset as usize)),
                    }
                    break;
                }
            }
        }
    }

    fn write_48(&mut self, random: &mut Random) -> Vec<u8> {
        if random.one_in(8) {
            self.number = 0;
        }
        let pixels = self.size.0 * self.size.1;
        let kind = match random.one_in(2) {
            true => 3,
            false => [0, 2, 5, 6][random.below(4) as usize],
        };
        let has_table = random.one_in(4);
        let mut data = vec![kind, 1];
        data.extend(word(self.number.into()));
        self.number += 1;
        data.extend((pixels as u32).to_le_bytes());
        data.extend([0, 0, 0, 0, u8::from(has_table) << 3, 0, 0, 0]);
        if has_table {
            data.extend(bytes(random, 0x8080));
        }
        match kind {
            0 => data.extend(simple(random, pixels, 256)),
            2 => {
                let new = simple(random, pixels, 256);
                data.extend(pack(random, &new));
            }
            3 => {
                for at in self.places(8) {
                    self.block_48(random, &mut data, at);
                }
            }
            5 => data.extend(self.half(random)),
            _ => {}
        }
        data
    }

    /// A picture with 16 bits per pixel.
    fn write_wide(&mut self, random: &mut Random) -> Vec<u8> {
        if random.one_in(8) {
            self.number = 0;
        }
        let pixels = self.size.0 * self.size.1;
        let kind = match random.one_in(2) {
            true => 2,
            false => [0, 2, 3, 4, 5, 6, 8][random.below(7) as usize],
        };
        let mut data = vec![0; 8];
        data.extend((self.size.0 as u32).to_le_bytes());
        data.extend((self.size.1 as u32).to_le_bytes());
        data.extend(word(self.number.into()));
        self.number += 1;
        data.extend([kind, random.below(3) as u8, 0, 0, 0, 0]);
        data.extend(bytes(random, 560 - 24));
        match kind {
            0 => data.extend(bytes(random, 2 * pixels)),
            2 => {
                for at in self.places(8) {
                    self.block(random, &mut data, at, 8);
                }
            }
            5 | 8 => {
                let count = if kind == 5 { 2 * self.pixels } else { pixels };
                let new = simple(random, count, 256);
                data.extend(pack(random, &new));
            }
            6 => data.extend(bytes(random, pixels)),
            _ => {}
        }
        data
    }
}

/// The header of an object.
fn header(kind: u8, first: u8, place: (i32, i32), size: (usize, usize), number: usize) -> Vec<u8> {
    let mut data = vec![kind, first];
    data.extend(word(place.0 as usize));
    data.extend(word(place.1 as usize));
    data.extend(word(size.0));
    data.extend(word(size.1));
    data.extend([0, 0]);
    data.extend(word(number));
    data
}

/// An object without blocks. `tiles` is the kind that the video has of those with tiles.
fn object(
    random: &mut Random,
    screen: (usize, usize),
    is_old: bool,
    (tiles, has_colors): (u8, &mut bool),
) -> Vec<u8> {
    let kinds = [1, 2, 3, 20, 21, 23, 31, 32, tiles, tiles + 1, 45];
    let kind = match kinds[random.below(kinds.len() as u32) as usize] {
        // FFmpeg cannot store these for later.
        20 if is_old => 21,
        kind => kind,
    };
    let mut side = |all: usize| {
        let size = 1 + random.below(all as u32) as usize;
        let place = random.below((all - size) as u32 + 1) as i32;
        // FFmpeg does not want those that go out on the right or at the bottom.
        let place = match random.one_in(4) {
            true => -(random.below(size as u32) as i32),
            false => place,
        };
        (size, place)
    };
    let (width, left) = side(screen.0);
    let (height, top) = side(screen.1);
    let first = random.below(256) as u8;
    let mut number = random.below(256) as usize;
    let mut data = Vec::new();
    match kind {
        1 | 3 | 31 | 32 => {
            for _ in 0..height {
                let count = 1 + random.below(width as u32) as usize;
                let row = simple(random, count, 256);
                let row: Vec<_> = row.iter().map(|v| if *v < 60 { 0 } else { *v }).collect();
                let row = pack(random, &row);
                data.extend(word(row.len()));
                data.extend(row);
            }
        }
        2 => {
            for _ in 0..1 + random.below(40) {
                data.extend(word(random.signed(40) as usize));
                data.extend([random.below(6) as u8, random.below(256) as u8]);
            }
        }
        20 => data = simple(random, width * height, 256),
        21 => {
            for _ in 0..height {
                let mut row = Vec::new();
                let mut left = width;
                while left > 0 && !random.one_in(10) {
                    let skipped = random.below(left as u32) as usize;
                    let count = 1 + random.below((left - skipped) as u32) as usize;
                    row.extend(word(skipped));
                    row.extend(word(count - 1));
                    row.extend(bytes(random, count));
                    left -= skipped + count;
                }
                data.extend(word(row.len()));
                data.extend(row);
            }
        }
        23 => {
            if !is_old && random.one_in(3) {
                // Only the colors and empty rows, because FFmpeg does not use them for the same object.
                let mut data = bytes(random, 256);
                data.resize(256 + 2 * height, 0);
                *has_colors = true;
                return [header(kind, first, (left, top), (width, height), 256), data].concat();
            }
            if *has_colors && random.one_in(2) {
                number = 257;
            }
            for _ in 0..height {
                let mut row = Vec::new();
                // FFmpeg only looks at the width to find the end.
                let mut at = 0;
                while at <= width {
                    let count = random.below(256) as u8;
                    row.push(count);
                    at += usize::from(count);
                }
                data.extend(word(row.len()));
                data.extend(row);
            }
        }
        45 => {}
        _ => {
            number = match random.one_in(2) {
                true => 0,
                false => 1 + random.below(256) as usize,
            };
            data = bytes(random, 8 * number);
            for _ in 0..width.div_ceil(4) {
                for y in 0..height.div_ceil(4) {
                    if number > 0 && y % 8 == 0 {
                        data.push(random.below(256) as u8);
                    }
                    let is_empty = random.one_in(4);
                    data.push(if is_empty {
                        0x80
                    } else {
                        random.below(256) as u8
                    });
                }
            }
        }
    }
    // FFmpeg wants to have some bytes.
    data.resize(data.len().max(2), 0);
    [
        header(kind, first, (left, top), (width, height), number),
        data,
    ]
    .concat()
}

/// A packet with the chunks of a picture.
fn packet(
    random: &mut Random,
    blocks: &mut Blocks,
    kind: u8,
    is_old: &mut bool,
    (tiles, has_colors): (u8, &mut bool),
) -> Vec<u8> {
    let mut packet = Vec::new();
    if random.one_in(3) {
        chunk(&mut packet, b"NPAL", &bytes(random, 768));
    }
    if random.one_in(3) {
        let (number, count) = match random.below(3) {
            0 => (1, 0),
            1 => (2, 1536),
            _ => (2, 1536 + 768),
        };
        let mut data = vec![0, 0, 0, number];
        data.extend(bytes(random, count));
        chunk(&mut packet, b"XPAL", &data);
    }
    let size = blocks.size;
    let mut simple = |random: &mut Random, is_old: bool| {
        for _ in 0..random.below(4) {
            match random.below(6) {
                0 => chunk(&mut packet, b"STOR", &[0; 4]),
                1 if is_old => {
                    let mut data = vec![0; 2];
                    data.extend(word(random.signed(5).min(0) as usize));
                    data.extend(word(random.signed(5).min(0) as usize));
                    chunk(&mut packet, b"FTCH", &data);
                }
                1 => chunk(&mut packet, b"FTCH", &[0; 6]),
                2 => chunk(&mut packet, b"IACT", &bytes(random, 11)),
                _ => {
                    let object = object(random, size, is_old, (tiles, has_colors));
                    // FFmpeg takes the next chunks for more points.
                    let must_end = object[0] == 2;
                    if must_end && kind != 0 {
                        continue;
                    }
                    chunk(&mut packet, b"FOBJ", &object);
                    if must_end {
                        break;
                    }
                }
            }
        }
    };
    // FFmpeg gets the order of the pictures wrong if there are other objects with these.
    if kind == 0 || kind == 37 {
        simple(random, *is_old);
    }
    if kind != 0 {
        let data = match kind {
            37 => blocks.write_37(random),
            47 => blocks.write_47(random),
            _ => blocks.write_48(random),
        };
        let header = header(kind, 0, (0, 0), size, 0);
        chunk(&mut packet, b"FOBJ", &[header, data].concat());
        *is_old = false;
    }
    packet
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_sanm_matches_ffmpeg() {
    compare(Codec::LucasArtsSmush, "sanm", |random| {
        let mut side = |all: u32| 16 + random.below(all) as usize;
        let size = (side(100), side(80));
        let count = 1 + random.below(8);
        if random.one_in(3) {
            let mut blocks = Blocks::new(size, 2);
            return Video {
                size,
                config: Vec::new(),
                packets: (0..count).map(|_| blocks.write_wide(random)).collect(),
                kind: "rgb565",
            };
        }
        let mut is_old = random.one_in(4);
        let kind = match is_old {
            true => 0,
            false => [0, 37, 47, 48][random.below(4) as usize],
        };
        let size = match kind {
            _ if is_old => (384, 242),
            0 => size,
            47 => (size.0.next_multiple_of(2), size.1),
            _ => (size.0.next_multiple_of(8), size.1.next_multiple_of(8)),
        };
        let mut config = word(if is_old { 1 } else { 2 }).to_vec();
        config.extend(bytes(random, 1024));
        let mut blocks = Blocks::new(size, 1);
        let tiles = [4, 33][random.below(2) as usize];
        let mut has_colors = false;
        let packets = (0..count)
            .map(|_| {
                packet(
                    random,
                    &mut blocks,
                    kind,
                    &mut is_old,
                    (tiles, &mut has_colors),
                )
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
