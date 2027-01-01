//! Writes videos with random contents.

use std::collections::VecDeque;
use std::fs;

use super::tables::{CODES, LENGTHS, run_bits};
use super::{
    COLORS, COUNTS, Group, INTER_DC, INTER_STEPS, INTRA_DC, INTRA_STEPS, KINDS, LARGE_KINDS, LEFT,
    List, MASKS, OLD_LISTS, Places, RUNS, Tree, UP,
};
use crate::Codec;
use crate::inflate::Bits;
use crate::old::SmallBits;
use crate::random::{Random, avi, decode_avi, ffmpeg, for_each_seed};

/// What a row of blocks needs: numbers in each list, and bits that come after them.
#[derive(Default)]
struct Row {
    lists: [Vec<i16>; 12],
    bits: Vec<(u32, u32)>,
}

/// Copies what `read` takes out of random bits, which are mostly 0 if the rarity is high.
fn random_bits(random: &mut Random, rarity: u32, read: impl Fn(&mut Bits)) -> Vec<(u32, u32)> {
    let count = if rarity == 0 { 64 } else { 4096 };
    let data: Vec<u8> = (0..count)
        .map(|_| match rarity {
            0 => random.below(256) as u8,
            _ => (0..8)
                .map(|bit| u8::from(random.one_in(rarity)) << bit)
                .sum(),
        })
        .collect();
    let mut bits = Bits::new(&data);
    let before = bits.left();
    read(&mut bits);
    (0..before - bits.left())
        .map(|bit| (u32::from(data[bit / 8] >> (bit % 8) & 1), 1))
        .collect()
}

fn write_tree(random: &mut Random, bits: &mut SmallBits) -> Tree {
    loop {
        let written = random_bits(random, 0, |bits| {
            Tree::new(bits).unwrap();
        });
        let data = written.iter().fold(SmallBits::default(), |mut data, bit| {
            data.put(bit.0, bit.1);
            data
        });
        let tree = Tree::new(&mut Bits::new(&data.bytes)).unwrap();
        // All numbers must have a code.
        if (0..16).all(|number| tree.numbers.contains(&number)) {
            written.iter().for_each(|bit| bits.put(bit.0, bit.1));
            return tree;
        }
    }
}

fn write_code(tree: &Tree, bits: &mut SmallBits, number: u8) {
    let leaf = tree.numbers.iter().position(|&other| other == number);
    let leaf = leaf.unwrap();
    bits.put(
        CODES[tree.kind][leaf].into(),
        LENGTHS[tree.kind][leaf].into(),
    );
}

fn write_signed(bits: &mut SmallBits, number: i32, size: u32) {
    bits.put(number.unsigned_abs(), size);
    if number != 0 {
        bits.put(u32::from(number < 0), 1);
    }
}

/// How the next blocks are chosen.
struct Blocks<'a> {
    random: &'a mut Random,
    version: u8,
    /// Size of the plane in blocks.
    size: (usize, usize),
    /// Whether nothing can come from the last picture.
    is_first: bool,
    /// How rare the ones are in coefficients.
    rarity: u32,
    row: Row,
}

impl Blocks<'_> {
    fn add(&mut self, list: usize, number: i32) {
        self.row.lists[list].push(number as i16);
    }

    fn color(&mut self) {
        // Older versions have no way to store 0.
        let least = u32::from(self.version < b'i');
        let color = match self.random.one_in(2) {
            true => 120 + self.random.below(20),
            false => least + self.random.below(256 - least),
        };
        self.add(COLORS, color as i32);
    }

    fn vector(&mut self, (x, y): (usize, usize)) {
        let is_old = self.version == b'b';
        let bias = if is_old && self.is_first { -15 } else { 0 };
        let places = [(LEFT, x, self.size.0, 0), (UP, y, self.size.1, bias)];
        for (list, place, size, bias) in places {
            let place = 8 * place as i32 + bias;
            let least = (-place).max(if is_old { -16 } else { -15 });
            let most = (8 * (size as i32 - 1) - place).min(15);
            let number = least + self.random.below((most - least + 1) as u32) as i32;
            self.add(list, number);
        }
    }

    fn runs(&mut self) {
        self.row.bits.push((self.random.below(16), 4));
        let most = 1 + self.random.below(16);
        let mut done = 0;
        while done < 63 {
            let left = 64 - done as u32;
            let has_one_color = self.random.one_in(2);
            let run = if self.version == b'b' {
                let size = run_bits(done);
                let run = self.random.below(left.min(1 << size));
                self.row
                    .bits
                    .extend([(has_one_color.into(), 1), (run, size)]);
                run
            } else {
                let run = self.random.below(left.min(most));
                self.add(RUNS, run as i32);
                self.row.bits.push((has_one_color.into(), 1));
                run
            };
            done += run as usize + 1;
            for _ in 0..if has_one_color { 1 } else { run + 1 } {
                self.color();
            }
        }
        if done == 63 {
            self.color();
        }
    }

    fn coefficients(&mut self, is_intra: bool) {
        let (dc, steps) = match is_intra {
            true => (self.random.below(2048) as i32, INTRA_STEPS),
            false => (self.random.signed(1023), INTER_STEPS),
        };
        self.add(if is_intra { INTRA_DC } else { INTER_DC }, dc);
        let most = if self.random.one_in(4) { 15 } else { 6 };
        let size = self.random.below(most);
        self.row.bits.push((size, 4));
        let bits = random_bits(self.random, self.rarity, |bits| {
            let mut places = Places::new(&[
                (4, Group::All),
                (24, Group::All),
                (44, Group::All),
                (1, Group::One),
                (2, Group::One),
                (3, Group::One),
            ]);
            for size in (0..size).rev() {
                let found = places.find(bits, |bits, _| {
                    bits.number(size)?;
                    bits.bit()?;
                    Ok(true)
                });
                found.unwrap();
            }
        });
        self.row.bits.extend(bits);
        let step = self.random.below(16);
        match self.version {
            b'b' => self.add(steps, step as i32),
            _ => self.row.bits.push((step, 4)),
        }
    }

    fn differences(&mut self) {
        let count = self.random.below(128);
        match self.version {
            b'b' => self.add(COUNTS, count as i32),
            _ => self.row.bits.push((count, 7)),
        }
        let bits = random_bits(self.random, self.rarity, |bits| {
            super::read_differences(bits, count as i32).unwrap();
        });
        self.row.bits.extend(bits);
    }

    /// Writes what a block with one of the later numbers needs.
    fn block(&mut self, place: (usize, usize), kind: i32) {
        match kind {
            0 => {}
            2 => self.vector(place),
            3 => self.runs(),
            4 => {
                self.vector(place);
                self.differences();
            }
            5 => self.coefficients(true),
            6 => self.color(),
            7 => {
                self.vector(place);
                self.coefficients(false);
            }
            8 => {
                self.color();
                self.color();
                for _ in 0..8 {
                    let mask = self.random.below(256);
                    self.add(MASKS, mask as i32);
                }
            }
            _ => (0..64).for_each(|_| self.color()),
        }
    }

    fn rows(mut self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut large = vec![false; self.size.0];
        let rarity = 1 + self.random.below(8);
        let mut kind = 5;
        for y in 0..self.size.1 {
            let mut x = 0;
            while x < self.size.0 {
                if y % 2 == 1 && large[x] {
                    self.add(KINDS, 1);
                    x += 2;
                    continue;
                }
                if y % 2 == 0 {
                    large[x] = self.version != b'b' && x % 2 == 0 && self.random.one_in(4);
                    if large[x] {
                        let kind = [3, 5, 6, 8, 9][self.random.below(5) as usize];
                        self.add(KINDS, 1);
                        self.add(LARGE_KINDS, kind);
                        self.block((x, y), kind);
                        x += 2;
                        continue;
                    }
                }
                if self.random.one_in(rarity) {
                    kind = [0, 2, 3, 4, 5, 6, 7, 8, 9][self.random.below(9) as usize];
                }
                let is_old = self.version == b'b';
                let needs_last = matches!(kind, 0 | 2 | 4 | 7);
                // In the first picture of version b, blocks come from above.
                let can_move = !self.is_first || is_old && y > 1 && kind != 0;
                if needs_last && !can_move {
                    kind = 6;
                }
                let number = match is_old {
                    // The numbers of version b.
                    true => [0, 0, 7, 1, 3, 2, 5, 4, 6, 8][kind as usize],
                    false => kind,
                };
                self.add(KINDS, number);
                self.block((x, y), kind);
                x += 1;
            }
            rows.push(std::mem::take(&mut self.row));
        }
        rows
    }
}

/// Writes the kinds of blocks, some of them as runs.
fn write_kinds(random: &mut Random, bits: &mut SmallBits, tree: &Tree, kinds: &[i16]) {
    let mut last = 0;
    let mut at = 0;
    while at < kinds.len() {
        let same = kinds[at..].iter().take_while(|&&kind| kind == last);
        let same = same.count();
        let runs = [4, 8, 12, 32].iter().filter(|&&run| run <= same).count();
        if runs > 0 && !random.one_in(4) {
            let run = random.below(runs as u32) as usize;
            write_code(tree, bits, 12 + run as u8);
            at += [4, 8, 12, 32][run];
            continue;
        }
        last = kinds[at];
        write_code(tree, bits, last as u8);
        at += 1;
    }
}

/// Adds numbers to a list, as one of the later versions does.
fn write_list(
    random: &mut Random,
    bits: &mut SmallBits,
    (list, tree): (usize, &Tree),
    (upper, last_upper): (&[Tree], &mut u8),
    version: u8,
    numbers: &[i16],
) {
    let is_same = numbers.iter().all(|&number| number == numbers[0]) && random.one_in(2);
    let has_mark = !matches!(list, MASKS | INTRA_DC | INTER_DC);
    if has_mark {
        bits.put(is_same.into(), 1);
    }
    let shown = match has_mark && is_same {
        true => &numbers[..1],
        false => numbers,
    };
    match list {
        KINDS | LARGE_KINDS | RUNS if is_same => bits.put(numbers[0] as u32, 4),
        KINDS | LARGE_KINDS => write_kinds(random, bits, tree, numbers),
        RUNS => (numbers.iter()).for_each(|&run| write_code(tree, bits, run as u8)),
        COLORS => {
            for &color in shown {
                let value = match color {
                    _ if version >= b'i' => color,
                    128.. => color - 128,
                    _ => 256 - color,
                } as u8;
                write_code(&upper[usize::from(*last_upper)], bits, value >> 4);
                *last_upper = value >> 4;
                write_code(tree, bits, value & 15);
            }
        }
        MASKS => {
            for &mask in numbers {
                write_code(tree, bits, mask as u8 & 15);
                write_code(tree, bits, mask as u8 >> 4);
            }
        }
        LEFT | UP => {
            for &number in shown {
                if is_same {
                    write_signed(bits, number.into(), 4);
                    continue;
                }
                write_code(tree, bits, number.unsigned_abs() as u8);
                if number != 0 {
                    bits.put(u32::from(number < 0), 1);
                }
            }
        }
        _ => {
            match list {
                INTRA_DC => bits.put(numbers[0] as u32, 11),
                _ => write_signed(bits, numbers[0].into(), 10),
            }
            let differences: Vec<i32> = (numbers.windows(2))
                .map(|pair| i32::from(pair[1]) - i32::from(pair[0]))
                .collect();
            for group in differences.chunks(8) {
                let most = group.iter().map(|number| number.unsigned_abs()).max();
                let size = 32 - most.unwrap().leading_zeros() + random.below(3);
                bits.put(size, 4);
                if size > 0 {
                    (group.iter()).for_each(|&number| write_signed(bits, number, size));
                }
            }
        }
    }
}

fn write_plane(
    random: &mut Random,
    bits: &mut SmallBits,
    version: u8,
    (width, size): (usize, (usize, usize)),
    is_first: bool,
) {
    if version == b'k' {
        let is_filled = random.one_in(8);
        bits.put(is_filled.into(), 1);
        if is_filled {
            bits.put(random.below(256), 8);
            return;
        }
    }
    let rarity = 1 + random.below(8);
    let blocks = Blocks {
        random,
        version,
        size,
        is_first,
        rarity,
        row: Row::default(),
    };
    let rows = blocks.rows();

    let mut trees = [Tree::default(); 12];
    let mut upper = Vec::new();
    if version != b'b' {
        for list in [KINDS, LARGE_KINDS, COLORS, MASKS, LEFT, UP, RUNS] {
            if list == COLORS {
                upper = (0..16).map(|_| write_tree(random, bits)).collect();
            }
            trees[list] = write_tree(random, bits);
        }
    }
    let rounded = width.max(8).next_multiple_of(8);
    let list_order: Vec<_> = match version {
        b'b' => OLD_LISTS.iter().map(|list| (list.0, 13)).collect(),
        _ => (0..=RUNS)
            .map(|list| {
                let most = match list {
                    LARGE_KINDS => rounded / 16,
                    COLORS => 64 * size.0,
                    MASKS => 8 * size.0,
                    RUNS => 48 * size.0,
                    _ => rounded / 8,
                };
                (list, (most + 511).ilog2() + 1)
            })
            .collect(),
    };
    let mut left: [VecDeque<i16>; 12] = Default::default();
    for row in &rows {
        for (all, list) in left.iter_mut().zip(&row.lists) {
            all.extend(list);
        }
    }
    // How many numbers were stored and not used yet.
    let mut stored = [0; 12];
    let mut is_over = [false; 12];
    let mut last_upper = 0;
    for (y, row) in rows.iter().enumerate() {
        for &(list, size) in &list_order {
            let needed = row.lists[list].len();
            if stored[list] == 0 && !is_over[list] {
                let change = if version == b'k' && list < COLORS {
                    0xbb
                } else {
                    0
                };
                // Numbers are only added when none are left, so they must be enough for some
                // whole rows. This count would end the list.
                let counts = rows[y..].iter().scan(0, |sum, row| {
                    *sum += row.lists[list].len();
                    Some(*sum)
                });
                let counts: Vec<_> = counts
                    .filter(|&count| count > 0 && count < 1 << size && count != change)
                    .collect();
                let count = match counts.len() as u32 {
                    0 => 0,
                    _ if random.one_in(2) => counts[0],
                    len => counts[random.below(len) as usize],
                };
                let has_end = count == 0;
                bits.put((if has_end { 0 } else { count ^ change }) as u32, size);
                is_over[list] = has_end;
                let numbers: Vec<_> = left[list].drain(..count).collect();
                stored[list] = count;
                if count > 0 && version == b'b' {
                    let (_, size, has_sign) =
                        OLD_LISTS.into_iter().find(|old| old.0 == list).unwrap();
                    let least = if has_sign { 1 << (size - 1) } else { 0 };
                    for number in numbers {
                        bits.put((number + least) as u32, size);
                    }
                } else if count > 0 {
                    let upper = (&upper[..], &mut last_upper);
                    write_list(random, bits, (list, &trees[list]), upper, version, &numbers);
                }
            }
            assert!(stored[list] >= needed, "list {list}");
            stored[list] -= needed;
        }
        row.bits.iter().for_each(|bit| bits.put(bit.0, bit.1));
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_bink_matches_ffmpeg() {
    for_each_seed("bink.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let version = b"bfghik"[random.below(6) as usize];
        let has_alpha = version != b'b' && random.one_in(3);
        let size = [(); 2].map(|_| 1 + random.below(120) as usize);
        // FFmpeg forgets columns and rows of version b that are not shown. In version k it does not
        // fill them.
        let size = match version {
            b'b' | b'k' => size.map(|size| size.next_multiple_of(16)),
            _ => size,
        };
        let packets: Vec<_> = (0..1 + random.below(5))
            .map(|number| {
                let mut bits = SmallBits::default();
                for plane in usize::from(!has_alpha)..4 {
                    if version >= b'i' && plane < 2 {
                        bits.put(random.below(1 << 31), 32);
                    }
                    let shift = usize::from(plane > 1);
                    let blocks = size.map(|size| size.div_ceil(8 << shift));
                    let size = (size[0] >> shift, (blocks[0], blocks[1]));
                    write_plane(random, &mut bits, version, size, number == 0);
                    bits.align(32);
                }
                bits.bytes
            })
            .collect();
        let flags = (u32::from(has_alpha) << 20).to_le_bytes();
        let fourcc = [b'B', b'I', b'K', version];
        let file = avi(fourcc, (size[0], size[1]), &flags, &packets);
        fs::write(path, &file).unwrap();
        let options = ["-cpuflags", "0", "-c:v", "binkvideo"];
        (decode_avi(Codec::Bink, &file), ffmpeg(path, &options))
    });
}

/// A list must not grow while numbers are left.
#[test]
fn lists_wait_until_they_are_empty() {
    let mut list = List {
        numbers: vec![1, 2],
        next: 1,
        bits: 4,
        ..List::default()
    };
    let mut bits = Bits::new(&[3]);
    assert_eq!(list.start(&mut bits).unwrap(), 0);
    assert_eq!(list.next().unwrap(), 2);
    assert_eq!(list.start(&mut bits).unwrap(), 3);
}
