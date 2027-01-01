//! Writes videos in Indeo 3 with random contents.

use super::{HEADER, TABLES};
use crate::Codec;
use crate::random::{Random, avi, compare, decode_avi};

/// Writes pairs of bits with bytes in between.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    /// The byte for pairs of bits, and how many of them are in it.
    place: usize,
    count: usize,
}

impl Writer {
    fn code(&mut self, code: u8) {
        if self.count.is_multiple_of(4) {
            self.place = self.bytes.len();
            self.bytes.push(0);
        }
        self.bytes[self.place] |= code << (6 - 2 * (self.count % 4));
        self.count += 1;
    }
}

struct Plane<'a> {
    random: &'a mut Random,
    writer: Writer,
    /// The size in samples.
    size: (usize, usize),
    strip: usize,
    vectors: Vec<[i8; 2]>,
    pairs: [u8; 16],
    first_table: usize,
}

impl Plane<'_> {
    /// Writes a cell with the given place and size. `is_inter` tells how it is predicted once
    /// that is known.
    fn cell(&mut self, place: [usize; 2], size: [usize; 2], is_inter: Option<bool>, depth: usize) {
        let [mut x, mut y] = place;
        let [mut width, mut height] = size;
        let mut is_inter = is_inter;
        loop {
            let halve = |size: usize| if size > 2 { (size + 2) / 4 * 2 } else { 1 };
            let is_large = width * height > 64;
            let splits = depth < 15 && (is_large || self.random.one_in(4));
            if splits && (width > 1 || height > 1) {
                let is_wide = height == 1 || width > 1 && self.random.one_in(2);
                self.writer.code(is_wide.into());
                if is_wide {
                    let first = match width > self.strip {
                        true if width <= 2 * self.strip => self.strip,
                        true => 2 * self.strip,
                        false => halve(width),
                    };
                    self.cell([x, y], [first, height], is_inter, depth + 1);
                    x += first;
                    width -= first;
                } else {
                    let first = halve(height);
                    self.cell([x, y], [width, first], is_inter, depth + 1);
                    y += first;
                    height -= first;
                }
                continue;
            }
            let Some(is_inter) = is_inter else {
                let fits = |&[down, right]: &[i8; 2]| {
                    let (x, y) = (
                        4 * x as i32 + i32::from(right),
                        4 * y as i32 + i32::from(down),
                    );
                    x >= 0
                        && y >= -1
                        && x + 4 * width as i32 <= self.size.0 as i32
                        && y + 4 * height as i32 <= self.size.1 as i32
                };
                let number = self.random.below(self.vectors.len() as u32) as usize;
                let uses = fits(&self.vectors[number]);
                if uses {
                    self.writer.code(3);
                    self.writer.bytes.push(number as u8);
                } else {
                    self.writer.code(2);
                }
                is_inter = Some(uses);
                continue;
            };
            if is_inter && self.random.one_in(3) {
                self.writer.code(2);
                return self.writer.code(0);
            }
            self.writer.code(3);
            return self.contents([width, height], is_inter);
        }
    }

    fn contents(&mut self, [width, height]: [usize; 2], is_inter: bool) {
        let (mode, step_x, step_y) = loop {
            let (mode, is_allowed, step_x, step_y) = [
                (0, true, 1, 1),
                (1, true, 1, 1),
                (3, !is_inter, 1, 2),
                (4, !is_inter, 1, 2),
                (10, true, 2, 2),
                (11, is_inter, 1, 2),
            ][self.random.below(6) as usize];
            if is_allowed && width % step_x == 0 && height % step_y == 0 {
                break (mode, step_x, step_y);
            }
        };
        let number = self.random.below(16) as usize;
        let bytes = &mut self.writer.bytes;
        bytes.push(mode << 4 | number as u8);
        let pair = usize::from(self.pairs[number]);
        let tables = match mode {
            1 | 4 => [pair & 15, pair >> 4],
            _ => [number; 2],
        };
        let mut repeats = 0;
        for _ in 0..width / step_x * (height / step_y) {
            if repeats > 0 {
                repeats -= 1;
                continue;
            }
            let mut line = 0;
            while line < 4 {
                if !self.random.one_in(4) {
                    let table = tables[line % 2] + self.first_table;
                    let count = TABLES[table.min(20)].pairs.len() as u32;
                    let most = if self.random.one_in(3) { count } else { 20 };
                    if self.random.one_in(2) {
                        bytes.extend([0; 2].map(|_| self.random.below(most) as u8));
                    } else {
                        bytes.push((count + self.random.below(248 - count)) as u8);
                    }
                    line += 1;
                    continue;
                }
                let most = match line {
                    0 => 7,
                    1 => 5,
                    2 => 4,
                    _ => 3,
                };
                let code = [251, 252, 253, 254, 255, 250, 249][self.random.below(most) as usize];
                bytes.push(code);
                if code == 251 {
                    let count = 1 + self.random.below(31);
                    repeats = count - 1;
                    bytes.push((count | self.random.below(2) << 5) as u8);
                }
                if matches!(code, 249 | 252) {
                    repeats = 1;
                }
                line = match code {
                    254 => 3,
                    255 => 2,
                    _ => 4,
                };
            }
        }
    }
}

fn write_picture(random: &mut Random, number: u32, size: (usize, usize), flags: u16) -> Vec<u8> {
    let (width, height) = size;
    let first_table = random.below(9) as u8;
    let pairs: [u8; 16] = std::array::from_fn(|_| random.below(256) as u8);
    let chroma = [width, height].map(|size| (size / 4).next_multiple_of(4));
    let mut planes = [[width, height], chroma, chroma].map(|[width, height]| {
        let most = if random.one_in(2) { 127 } else { 9 };
        let vectors = (0..1 + random.below(20)).map(|_| [0; 2].map(|_| random.signed(most) as i8));
        let vectors: Vec<_> = vectors.collect();
        let mut plane = Plane {
            random,
            writer: Writer::default(),
            size: (width, height),
            strip: if width < size.0 { 10 } else { 40 },
            vectors,
            pairs,
            first_table: first_table.into(),
        };
        plane.cell([0, 0], [width / 4, height / 4], None, 0);
        let mut data = (plane.vectors.len() as u32).to_le_bytes().to_vec();
        data.extend(plane.vectors.iter().flatten().map(|&value| value as u8));
        data.extend(plane.writer.bytes);
        // The last one must not be too short.
        data.resize(data.len() + 16, 0);
        (0, data)
    });
    let mut content: Vec<u8> = Vec::new();
    let first = random.below(3) as usize;
    for index in 0..3 {
        let plane = &mut planes[(index + first) % 3];
        plane.0 = (HEADER + content.len()) as u32;
        content.extend(&plane.1);
    }
    let length = (HEADER + content.len()) as u32;
    let mut data = [32, flags].map(u16::to_le_bytes).concat();
    data.extend((8 * length).to_le_bytes());
    data.extend([first_table, 0, 0, 0]);
    data.extend([height as u16, width as u16].map(u16::to_le_bytes).concat());
    data.extend(
        [0, 2, 1]
            .map(|index: usize| planes[index].0.to_le_bytes())
            .concat(),
    );
    data.extend([0; 4]);
    data.extend(pairs);
    data.extend(content);
    let check = number ^ length ^ u32::from_be_bytes(*b"FRMH");
    let header = [number, 0, check, length].map(u32::to_le_bytes).concat();
    [header, data].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_indeo_3_matches_ffmpeg() {
    compare(
        "indeo3.avi",
        &[],
        |seed| {
            let mut random = Random::new(seed);
            // Planes that are wider than 160 samples are split in another way.
            let most = if random.one_in(8) { 90 } else { 20 };
            let width = 4 * (4 + random.below(most)) as usize;
            let height = 4 * (4 + random.below(20)) as usize;
            let packets: Vec<_> = (0..1 + random.below(5))
                .map(|number| {
                    let key = if number == 0 { 4 } else { 0 };
                    let flags = key | (random.below(2) as u16) << 9;
                    write_picture(&mut random, number, (width, height), flags)
                })
                .collect();
            avi(*b"IV32", (width, height), &[], &packets)
        },
        |file| decode_avi(Codec::Indeo3, file),
    );
}
