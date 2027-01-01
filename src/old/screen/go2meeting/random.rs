//! Writes videos with random contents.

use super::super::super::rare::random::{Size, Video, compare, some};
use super::super::super::{bytes, zlib};
use super::bits::{STATES, Source, room};
use super::tile::Tile;
use super::{CHROMA_WEIGHTS, LUMA_WEIGHTS};
use crate::Codec;
use crate::mjpeg::random::{finish, write_blocks};
use crate::random::{BitWriter, Random};

/// Makes bits up, and packs them.
#[derive(Clone)]
struct Maker {
    random: Random,
    /// A number with three bytes at first.
    sum: Vec<u8>,
    limit: i32,
    left: i32,
    has_failed: bool,
}

impl Maker {
    fn new(random: &mut Random) -> Maker {
        Maker {
            random: Random::new(random.below(u32::MAX).into()),
            sum: vec![0; 3],
            limit: 1 << 24,
            left: 36,
            has_failed: false,
        }
    }

    fn fill(&mut self) {
        self.sum.push(0);
        self.limit <<= 8;
        self.left += 36;
    }
}

impl Source for Maker {
    fn has_failed(&self) -> bool {
        self.has_failed
    }

    fn fail(&mut self) {
        self.has_failed = true;
    }

    fn bit(&mut self, state: &mut u8) -> bool {
        let (more, less, after_more, after_less) = STATES[usize::from(*state)];
        let is_odd = *state & 1 == 1;
        let size = room(self.left - i32::from(less));
        self.limit -= size;
        // While there is enough room, nothing changes after the more likely value.
        let has_room = self.limit > room(self.left - 1);
        if !self.random.one_in(3) {
            if has_room {
                return is_odd;
            }
            self.left -= i32::from(more);
            while self.limit > room(self.left) {
                self.left += 1;
            }
            if self.left <= 0 {
                self.fill();
            }
            *state = after_more;
            return is_odd;
        }
        let mut more = self.limit;
        for byte in self.sum.iter_mut().rev() {
            more += i32::from(*byte);
            *byte = more as u8;
            more >>= 8;
        }
        self.limit = size;
        self.left -= i32::from(less);
        if self.left <= 0 {
            self.fill();
            if self.left <= 0 {
                self.fill();
                while room(self.left - 1) >= self.limit {
                    self.left -= 1;
                }
            }
        }
        *state = after_less;
        !is_odd
    }
}

impl Tile<Maker> {
    /// The same with other bits from here on.
    fn again(mut self, random: &mut Random) -> Tile<Maker> {
        self.bits.random = Random::new(random.below(u32::MAX).into());
        self
    }
}

/// Writes the blocks of an image. The flags tell which ones are there.
fn image(random: &mut Random, blocks: &[bool], across: usize) -> Vec<u8> {
    let mut planes = Vec::new();
    for rows in blocks.chunks(2 * across) {
        for x in (0..across).step_by(2) {
            let there = [x, x + 1, across + x, across + x + 1].map(|at| rows[at]);
            let count = there.iter().filter(|&&there| there).count();
            planes.extend(vec![0; count]);
            if count > 0 {
                planes.extend([1, 2]);
            }
        }
    }
    let weights = [LUMA_WEIGHTS, CHROMA_WEIGHTS];
    finish(write_blocks(random, &weights, 1, &planes), true)
}

fn adaptive_tile(random: &mut Random, (width, height): Size) -> Vec<u8> {
    let across = 2 * width.div_ceil(16);
    let mut blocks = vec![true; across * 2 * height.div_ceil(16)];
    if random.one_in(4) {
        return [vec![0], image(random, &blocks, across)].concat();
    }
    let mut tile = Tile::new(Maker::new(random), (width, height));
    let open = loop {
        let start = tile.clone();
        match tile.color() {
            Ok(open) if !tile.bits.has_failed => break open,
            _ => tile = start.again(random),
        }
    };
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let start = tile.clone();
            match tile.read_run(x, y) {
                Ok(length) if !tile.bits.has_failed => x += length,
                // This color cannot be there, so something else has to come.
                _ => tile = start.again(random),
            }
        }
    }
    blocks.fill(false);
    for (at, _) in (tile.pixels.iter().enumerate()).filter(|&(_, &color)| color == open) {
        blocks[at / width / 8 * across + at % width / 8] = true;
    }
    let packed = &tile.bits.sum;
    let size = match packed.len() {
        size @ 0..0x80 if random.one_in(2) => vec![size as u8],
        size @ 0..0x4000 => vec![0x80 | (size >> 8) as u8, size as u8],
        size => vec![0xc0 | (size >> 16) as u8, (size >> 8) as u8, size as u8],
    };
    let mut data = [&size, &packed[..]].concat();
    if blocks.contains(&true) || random.one_in(3) {
        data.extend(image(random, &blocks, across));
    }
    data
}

fn zlib_tile(random: &mut Random, (width, height): Size) -> Vec<u8> {
    let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
    let kind = random.below(4) as u8;
    let mut data = vec![kind << 5];
    if kind == 1 {
        data.extend(image(random, &vec![true; 4 * columns * rows], 2 * columns));
        return data;
    }
    let count = [2, 4, 16, 256][random.below(4) as usize];
    let count = some(random, count);
    let palette = bytes(random, 3 * count);
    if kind != 2 {
        let open = match random.one_in(4) {
            true => bytes(random, 3),
            false => palette[3 * random.below(count as u32) as usize..][..3].to_vec(),
        };
        data.extend(open);
    }
    if kind == 0 {
        return data;
    }
    data.push((count - 1) as u8);
    data.extend(palette);
    let size = match count {
        1..=2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        _ => 8,
    };
    let mut bits = BitWriter::default();
    for _ in 0..height {
        let is_same = random.one_in(8);
        bits.put(is_same.into(), 8);
        for _ in 0..if is_same { 0 } else { width } {
            bits.put(random.below(count as u32), size);
        }
        for _ in 0..if is_same { 0 } else { 16 * columns - width } {
            bits.put(0, size);
        }
    }
    let packed = zlib(random, &bits.bytes);
    data.extend((packed.len() as u16).to_be_bytes());
    data.extend(packed);
    if kind == 2 {
        return data;
    }
    let flags: Vec<bool> = (0..columns * rows).map(|_| random.one_in(2)).collect();
    data.push(((flags.iter().filter(|&&flag| flag).count()).max(1) - 1) as u8);
    for flags in flags.chunks(8) {
        data.push(
            flags
                .iter()
                .rev()
                .fold(0, |byte, &flag| byte << 1 | u8::from(flag)),
        );
    }
    let blocks = (0..4 * columns * rows)
        .map(|at| flags[at / (4 * columns) * columns + at % (2 * columns) / 2]);
    let blocks: Vec<bool> = blocks.collect();
    data.extend(image(random, &blocks, 2 * columns));
    data
}

fn chunk(kind: u8, data: &[u8]) -> Vec<u8> {
    let size = (data.len() as u32 + 1).to_le_bytes();
    [&size[..], &[kind], data].concat()
}

fn cursor(random: &mut Random, last: &mut usize) -> Vec<u8> {
    // FFmpeg does not take a small one after one that is a lot larger.
    let [width, height] = loop {
        let size = [(); 2].map(|()| some(random, 40));
        if size[0] * size[1] >= *last {
            break size;
        }
    };
    *last = width * height;
    let is_plain = random.one_in(2);
    let mask = width.div_ceil(32) * 4 * height;
    let count = mask + if is_plain { mask } else { 4 * width * height };
    let mut data = (count as u32 + 5).to_be_bytes().to_vec();
    let center = [width, height].map(|side| random.below(side as u32 + 3) as u8);
    data.extend([width as u8, height as u8]);
    data.extend(center);
    data.push(if is_plain { 1 } else { 32 });
    data.extend(bytes(random, count));
    // FFmpeg does not read the last pixels.
    let end = data.len() - 4;
    data[end..].fill(0);
    data
}

fn write(random: &mut Random) -> Video {
    let is_adaptive = random.one_in(2);
    // FFmpeg also looks for blocks of images behind the edges of tiles, where others were before.
    let step = if is_adaptive { 8 } else { 1 };
    let side = |random: &mut Random| (16 + random.below(80) as usize).next_multiple_of(step);
    let size = (side(random), side(random));
    let tile = [(); 2].map(|()| 16 * some(random, 4));
    let mut last_cursor = 0;
    let packets = (0..some(random, 4)).map(|number| {
        let mut data = [&b"G2M"[..], &[b'2' + random.below(4) as u8]].concat();
        if number == 0 {
            let kind = if is_adaptive { 2 } else { 3 };
            let numbers = [size.0, size.1, kind, tile[0], tile[1]];
            let mut info: Vec<u8> = (numbers.iter())
                .flat_map(|&number| (number as u32).to_be_bytes())
                .collect();
            info.extend([32, 0, 0xff, 0, 0, 0, 0, 0xff, 0, 0, 0, 0, 0xff]);
            info.extend([0; 4]);
            data.extend(chunk(0xc8, &info));
        }
        for y in 0..size.1.div_ceil(tile[1]) {
            for x in 0..size.0.div_ceil(tile[0]) {
                if number > 0 && random.one_in(2) {
                    continue;
                }
                let size = (
                    tile[0].min(size.0 - x * tile[0]),
                    tile[1].min(size.1 - y * tile[1]),
                );
                let own = match is_adaptive {
                    true => adaptive_tile(random, size),
                    false => zlib_tile(random, size),
                };
                data.extend(chunk(0xc9, &[vec![x as u8, y as u8], own].concat()));
            }
        }
        if random.one_in(2) {
            data.extend(chunk(0xcb, &cursor(random, &mut last_cursor)));
        }
        let place = [0, random.below(100) as u8, 0, random.below(100) as u8, 1];
        data.extend(chunk(0xca, &place));
        data
    });
    Video::new(size, packets.collect(), "rgb24")
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_go2meeting_matches_ffmpeg() {
    compare(Codec::Go2Meeting, "g2m", write);
}
