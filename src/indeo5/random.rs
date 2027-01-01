//! Writes videos in Indeo 4 and 5 with random contents.

use super::headers::Runs;
use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, avi, compare, decode_avi};

type List = Vec<(u32, u8, u16)>;

/// Writes numbers that start with their least significant bit.
#[derive(Default)]
struct Writer(BitWriter);

impl Writer {
    fn put(&mut self, value: u32, count: u32) {
        assert!(
            value >> (count - 1) < 2,
            "{value} has more than {count} bits"
        );
        self.0.put(value.reverse_bits() >> (32 - count), count);
    }

    /// Writes some bits with any contents.
    fn any(&mut self, random: &mut Random, count: u32) {
        (0..count).for_each(|_| self.0.flag(random.one_in(2)));
    }

    /// Writes whether something is there, and then that with any contents.
    fn any_or_none(&mut self, random: &mut Random, count: u32) {
        let is_there = random.one_in(4);
        self.0.flag(is_there);
        if is_there {
            self.any(random, count);
        }
    }

    fn finish(self) -> Vec<u8> {
        let bytes = self.0.bytes.into_iter();
        bytes.map(u8::reverse_bits).collect()
    }
}

/// Writes which codes are used.
fn write_codes(random: &mut Random, bits: &mut Writer, is_block: bool) -> List {
    let number = random.below(8);
    bits.put(number, 3);
    if number < 7 {
        let tables = if is_block {
            &BLOCK_CODES
        } else {
            &MACROBLOCK_CODES
        };
        return make_codes(tables[number as usize]).unwrap();
    }
    loop {
        let rows: Vec<_> = (0..1 + random.below(15))
            .map(|_| random.below(8) as u8)
            .collect();
        // All special codes of the tables have to be there.
        if let Ok(codes) = make_codes(&rows)
            && codes.len() >= 64
        {
            bits.put(rows.len() as u32, 4);
            rows.iter().for_each(|&row| bits.put(row.into(), 4));
            return codes;
        }
    }
}

fn last_codes(is_block: bool) -> List {
    let tables = if is_block {
        &BLOCK_CODES
    } else {
        &MACROBLOCK_CODES
    };
    make_codes(tables[7]).unwrap()
}

/// Writes the changes of a table, and makes them.
fn write_changes(random: &mut Random, bits: &mut Writer, runs: &mut Runs, codes: usize) {
    let count = random.below(62);
    bits.put(count, 8);
    for _ in 0..count {
        let [a, b] = [0; 2].map(|_| random.below(codes as u32) as u8);
        bits.put(a.into(), 8);
        bits.put(b.into(), 8);
        runs.pairs.swap(a.into(), b.into());
        let other = |special: u8| match special {
            _ if special == a => b,
            _ if special == b => a,
            _ => special,
        };
        (runs.end, runs.escape) = (other(runs.end), other(runs.escape));
    }
}

fn known_runs(table: usize) -> Runs {
    Runs {
        end: SPECIAL[table].0,
        escape: SPECIAL[table].1,
        pairs: std::array::from_fn(|code| (RUNS[table][code], VALUES[table][code])),
    }
}

struct BandWriter<'a> {
    random: &'a mut Random,
    bits: Writer,
    band: &'a Band,
    kind: Kind,
    codes: &'a [(u32, u8, u16)],
    blocks: List,
    runs: Runs,
    takes_vectors: bool,
    takes_steps: bool,
    changes_steps: bool,
    /// Macroblocks that are left out can change the steps.
    always_changes_steps: bool,
    has_no_blocks: bool,
    shift: usize,
}

fn fits(band: &Band, x: usize, y: usize, vector: [i32; 2]) -> bool {
    let halves = i32::from(band.has_halves);
    [(x, band.stride), (y, band.rows)]
        .into_iter()
        .zip(vector)
        .all(|((place, end), value)| {
            let start = place as i32 + (value >> halves);
            let end = end as i32 - (value & halves) - band.macroblock as i32;
            value.abs() < 128 && (0..=end).contains(&start)
        })
}

fn places(band: &Band, tile: Tile) -> Vec<(usize, usize)> {
    let (columns, count) = band.count(tile);
    let place = |number| {
        (
            tile.x + number % columns * band.macroblock,
            tile.y + number / columns * band.macroblock,
        )
    };
    (0..count).map(place).collect()
}

impl BandWriter<'_> {
    fn code(&mut self, value: u32) {
        self.bits.0.code(self.codes, value as u16);
    }

    fn write_steps(&mut self) {
        let value = self.random.below(self.codes.len() as u32);
        let value = if self.random.one_in(3) {
            value
        } else {
            value % 8
        };
        self.code(value);
    }

    /// Chooses a vector that the codes can reach.
    fn vector(&mut self, last: [i32; 2], x: usize, y: usize, back: bool) -> Option<[i32; 2]> {
        (0..8).find_map(|attempt| {
            let change = [0; 2].map(|_| match attempt {
                7 => 0,
                _ => self.random.signed(30),
            });
            let vector = [last[0] + change[0], last[1] + change[1]];
            let seen = if back {
                vector.map(|value| -value)
            } else {
                vector
            };
            let has_codes = change
                .iter()
                .all(|&change| unsign(change) < self.codes.len() as u32);
            (has_codes && fits(self.band, x, y, seen)).then_some(vector)
        })
    }

    fn write_vector(&mut self, last: &mut [i32; 2], vector: [i32; 2]) {
        self.code(unsign(vector[1] - last[1]));
        self.code(unsign(vector[0] - last[0]));
        *last = vector;
    }

    /// Writes the macroblocks of a tile and changes `list` to what decoders know of them then.
    fn write_macroblocks(
        &mut self,
        tile: Tile,
        list: &mut [Macroblock],
        first: Option<&[Macroblock]>,
    ) {
        let mut last = [0; 2];
        let is_split = self.band.macroblock != self.band.block;
        for (number, (x, y)) in places(self.band, tile).into_iter().enumerate() {
            let macroblock = &mut list[number];
            *macroblock = Macroblock::default();
            let taken = first
                .filter(|_| self.takes_vectors)
                .map(|first| first[number]);
            let is_left_out = self.kind != Kind::Intra && self.random.one_in(4);
            self.bits.0.flag(is_left_out);
            if is_left_out {
                macroblock.kind = 1;
                if first.is_none() && self.always_changes_steps {
                    self.write_steps();
                }
                if let Some(taken) = taken {
                    macroblock.vectors[0] = scale(taken.vectors[0], self.shift);
                }
                continue;
            }
            let (mut vector, mut back) = (None, None);
            if let Some(taken) = taken {
                macroblock.kind = taken.kind;
            } else if !matches!(self.kind, Kind::Intra | Kind::IntraWithGaps) {
                // FFmpeg takes numbers from memory that was never written for kind 2, and
                // without half samples it does not use the next picture for kind 3.
                let has_back = self.band.has_halves && self.random.one_in(2);
                if !self.random.one_in(4) {
                    vector = self.vector(last, x, y, false);
                }
                if let (Kind::Both, Some(vector), true) = (self.kind, vector, has_back) {
                    back = self.vector(vector, x, y, true);
                }
                macroblock.kind = match (vector, back) {
                    (None, _) => 0,
                    (_, None) => 1,
                    _ => 3,
                };
                let count = if self.kind == Kind::Both { 2 } else { 1 };
                self.bits.put(macroblock.kind.into(), count);
            }
            let most = if is_split { 4 } else { 1 };
            if !self.has_no_blocks && !self.random.one_in(4) {
                macroblock.pattern = self.random.below(1 << most);
            }
            self.bits.put(macroblock.pattern, most);
            let can_change =
                macroblock.pattern != 0 || first.is_none() && self.always_changes_steps;
            if self.changes_steps && !self.takes_steps && can_change {
                self.write_steps();
            }
            if let Some(taken) = taken {
                macroblock.vectors[0] = scale(taken.vectors[0], self.shift);
            }
            if let Some(vector) = vector {
                self.write_vector(&mut last, vector);
                macroblock.vectors[0] = vector.map(|value| value as i8);
            }
            if let Some(back) = back {
                self.write_vector(&mut last, back);
            }
        }
        self.bits.0.align();
    }

    fn write_block(&mut self) {
        let count = self.band.block * self.band.block;
        let known = self.blocks.len() as u32;
        let mut at = 0;
        let most = if self.random.one_in(4) { 64 } else { 6 };
        let coefficients = 1 + self.random.below(most);
        for number in 0..coefficients {
            let code = self.random.below(known);
            let run = self.runs.pairs[code as usize].0;
            let is_special = [self.runs.end, self.runs.escape].contains(&(code as u8));
            let fits = !is_special && run > 0 && at + usize::from(run) <= count;
            if fits && !self.random.one_in(6) {
                self.bits.0.code(&self.blocks, code as u16);
                at += usize::from(run);
                continue;
            }
            let run = self.random.below(8).min(known - 1);
            if at + run as usize + 1 > count {
                assert!(number > 0);
                break;
            }
            at += run as usize + 1;
            let low = self.random.below(64.min(known));
            let most = if self.random.one_in(3) { 20 } else { 2 };
            let high = self.random.below(most);
            for code in [self.runs.escape.into(), run, low, high] {
                self.bits.0.code(&self.blocks, code as u16);
            }
        }
        self.bits.0.code(&self.blocks, self.runs.end.into());
    }
}

/// The code of a number.
fn unsign(value: i32) -> u32 {
    if value > 0 {
        2 * value as u32 - 1
    } else {
        (-2 * value) as u32
    }
}

struct VideoWriter {
    random: Random,
    version: Version,
    size: (usize, usize),
    layout: Layout,
    bands: Vec<Band>,
    macroblocks: Vec<Vec<Macroblock>>,
}

impl VideoWriter {
    fn new(seed: u64, version: Version) -> VideoWriter {
        let mut random = Random::new(seed);
        let has_bands = random.one_in(3);
        let size = [0; 2]
            .map(|_| 1 + random.below(if seed.is_multiple_of(8) { 300 } else { 90 }) as usize);
        let size = if has_bands {
            (size[0].next_multiple_of(2), size[1].next_multiple_of(2))
        } else {
            (size[0], size[1])
        };
        let layout = Layout {
            size,
            tile: size,
            has_bands,
        };
        VideoWriter {
            random,
            version,
            size,
            layout,
            bands: Vec::new(),
            macroblocks: Vec::new(),
        }
    }

    /// Chooses how the picture is split. FFmpeg needs as many macroblocks in all bands.
    fn choose_layout(&mut self) {
        let has_bands = self.layout.has_bands;
        let random = &mut self.random;
        loop {
            let mut tile = self.size;
            if random.one_in(2) {
                tile = match self.version {
                    Version::Four => (
                        32 + 32 * random.below(4) as usize,
                        32 + 32 * random.below(4) as usize,
                    ),
                    Version::Five => [(64, 64), (128, 128), (256, 256)][random.below(3) as usize],
                };
            }
            let layout = Layout {
                size: self.size,
                tile,
                has_bands,
            };
            let count = if has_bands { 4 } else { 1 };
            let places = (0..count).map(|number| (0, number)).chain([(1, 0), (2, 0)]);
            let mut bands: Vec<_> = places
                .map(|(plane, number)| Band::new(&layout, plane, number))
                .collect();
            if self.version == Version::Five {
                let (luma, chroma) = (random.one_in(2), random.one_in(2));
                for band in &mut bands {
                    band.has_halves = random.one_in(2);
                    let is_split = if band.plane == 0 { luma } else { chroma };
                    band.macroblock = band.block << u32::from(is_split);
                }
                let halves = bands[count].has_halves;
                bands[count + 1].has_halves = halves;
            }
            let counts: Vec<Vec<_>> = bands
                .iter()
                .map(|band| {
                    band.tiles()
                        .iter()
                        .map(|&tile| band.count(tile).1)
                        .collect()
                })
                .collect();
            if counts.iter().all(|count| *count == counts[0]) {
                let tiles = counts[0].iter();
                self.macroblocks = tiles
                    .map(|&count| vec![Macroblock::default(); count])
                    .collect();
                (self.layout, self.bands) = (layout, bands);
                return;
            }
        }
    }

    fn write_layout_4(&mut self, bits: &mut Writer) {
        let random = &mut self.random;
        bits.any_or_none(random, 32);
        match SIZES_4.iter().position(|&size| size == self.size) {
            Some(number) => bits.put(number as u32, 3),
            None => {
                bits.put(7, 3);
                bits.put(self.size.1 as u32, 16);
                bits.put(self.size.0 as u32, 16);
            }
        }
        let tile = self.layout.tile;
        bits.0.flag(tile != self.size);
        if tile != self.size {
            for (tile, whole) in [(tile.1, self.size.1), (tile.0, self.size.0)] {
                bits.put(
                    if tile == whole {
                        15
                    } else {
                        tile as u32 / 32 - 1
                    },
                    4,
                );
            }
        }
        bits.put(0, 2);
        if self.layout.has_bands {
            bits.put(2, 2);
            (0..4).for_each(|_| bits.put(3, 2));
        } else {
            bits.put(3, 2);
        }
        bits.put(3, 2);
    }

    fn write_layout_5(&mut self, bits: &mut Writer) {
        let random = &mut self.random;
        let tile = self.layout.tile;
        let has_tiles = tile != self.size;
        let has_length = random.one_in(4);
        let has_color = random.one_in(4);
        let flags = u32::from(has_length) | u32::from(has_color) << 3 | u32::from(has_tiles) << 6;
        bits.put(flags, 8);
        if has_length {
            bits.any(random, 16);
        }
        if has_tiles {
            bits.put(tile.0.ilog2() - 6, 2);
        }
        bits.put(self.layout.has_bands.into(), 2);
        bits.put(0, 1);
        match SIZES_5.iter().position(|&size| size == self.size) {
            Some(number) => bits.put(number as u32, 4),
            None => {
                bits.put(15, 4);
                bits.put(self.size.1 as u32, 13);
                bits.put(self.size.0 as u32, 13);
            }
        }
        for band in &self.bands[..self.bands.len() - 1] {
            bits.0.flag(band.has_halves);
            bits.0.flag(band.macroblock == band.block);
            bits.0.flag(band.block == 4);
            bits.put(0, 3);
        }
        if has_color {
            bits.put(0, 3);
            bits.any_or_none(random, 24);
        }
        bits.0.align();
        bits.any(random, 23);
        let has_more = random.one_in(4);
        bits.0.flag(has_more);
        if has_more {
            (0..random.below(3)).for_each(|_| bits.put(0x8000, 16));
            bits.put(7, 16);
        }
        bits.0.align();
    }

    fn write_picture(&mut self, kind: Kind) -> Vec<u8> {
        let mut bits = Writer::default();
        let is_four = self.version == Version::Four;
        if is_four {
            bits.put(0x3fff8, 18);
            let number = match kind {
                Kind::Intra => 0,
                Kind::IntraWithGaps => 1,
                Kind::Inter => 2,
                Kind::Both => 3,
                Kind::Droppable => 4,
                Kind::Empty => 5,
                Kind::Last => 6,
                Kind::Scalable => unreachable!(),
            };
            bits.put(number, 3);
            bits.0.flag(false);
            bits.0.flag(false);
            bits.any_or_none(&mut self.random, 24);
        } else {
            bits.put(0x1f, 5);
            let kinds = [
                Kind::Intra,
                Kind::Inter,
                Kind::Scalable,
                Kind::Droppable,
                Kind::Empty,
            ];
            let number = kinds.iter().position(|&other| other == kind).unwrap();
            bits.put(number as u32, 3);
            bits.any(&mut self.random, 8);
        }
        if matches!(kind, Kind::Empty | Kind::Last) {
            return bits.finish();
        }
        let always_changes_steps = self.random.one_in(2);
        let codes;
        let mut blocks = last_codes(true);
        let mut has_lengths = false;
        if is_four {
            self.write_layout_4(&mut bits);
            let random = &mut self.random;
            bits.any_or_none(random, 20);
            bits.any_or_none(random, 8);
            let has_codes = random.one_in(2);
            bits.0.flag(has_codes);
            codes = match has_codes {
                true => write_codes(random, &mut bits, false),
                false => last_codes(false),
            };
            let has_codes = random.one_in(2);
            bits.0.flag(has_codes);
            if has_codes {
                blocks = write_codes(random, &mut bits, true);
            }
            bits.any_or_none(random, 3);
            bits.any(random, 1);
            bits.0.flag(always_changes_steps);
            bits.any(random, 5);
            bits.any_or_none(random, 3);
            bits.any_or_none(random, 16);
            while random.one_in(4) {
                bits.0.flag(true);
                bits.any(random, 8);
            }
            bits.put(0, 2);
        } else {
            if kind == Kind::Intra {
                self.write_layout_5(&mut bits);
            }
            let random = &mut self.random;
            let [has_length, has_checksum, has_more, has_codes] = [0; 4].map(|_| random.one_in(4));
            has_lengths = random.one_in(4);
            let flags = [
                has_length,
                false,
                false,
                always_changes_steps,
                has_checksum,
                has_more,
                has_codes,
                has_lengths,
            ];
            flags.iter().for_each(|&flag| bits.0.flag(flag));
            if has_length {
                bits.any(random, 24);
            }
            if has_checksum {
                bits.any(random, 16);
            }
            if has_more {
                write_more(random, &mut bits);
            }
            codes = match has_codes {
                true => write_codes(random, &mut bits, false),
                false => last_codes(false),
            };
            bits.any(random, 3);
        }
        bits.0.align();
        for index in 0..self.bands.len() {
            self.write_band(
                index,
                kind,
                &mut bits,
                &codes,
                &blocks,
                always_changes_steps,
                has_lengths,
            );
        }
        bits.finish()
    }

    #[allow(clippy::too_many_arguments)]
    fn write_band(
        &mut self,
        index: usize,
        kind: Kind,
        bits: &mut Writer,
        codes: &List,
        blocks: &List,
        always_changes_steps: bool,
        has_lengths: bool,
    ) {
        let is_four = self.version == Version::Four;
        let first_size = self.bands[0].macroblock;
        let random = &mut self.random;
        let band = &mut self.bands[index];
        let shift = (first_size >> 3) - (band.macroblock >> 3);
        let quantizer = random.below(32);
        let has_halves = if is_four {
            random.one_in(2)
        } else {
            band.has_halves
        };
        band.has_halves = has_halves;
        let band_view = &*band;
        let can_take = index > 0
            && (kind != Kind::Both || has_halves)
            && band_view
                .tiles()
                .iter()
                .zip(&self.macroblocks)
                .all(|(&tile, list)| {
                    let places = places(band_view, tile).into_iter().zip(list);
                    places.into_iter().all(|((x, y), macroblock)| {
                        let vector = scale(macroblock.vectors[0], shift).map(i32::from);
                        fits(band_view, x, y, vector)
                    })
                });
        let takes_vectors = can_take && random.one_in(2);
        let mut changes_steps = true;
        let mut takes_steps = random.one_in(3);
        let mut blocks = blocks.clone();
        let mut runs;
        if is_four {
            bits.put(band.plane as u32, 2);
            bits.put(band.number as u32, 4);
            bits.0.flag(false);
            bits.any_or_none(random, 16);
            bits.put(has_halves.into(), 2);
            bits.any_or_none(random, 16);
            bits.put(4 - band.macroblock.ilog2(), 2);
            bits.0.flag(takes_vectors);
            bits.0.flag(takes_steps);
            bits.put(quantizer, 5);
            let stays = !band.scan.is_empty() && random.one_in(2);
            bits.0.flag(stays);
            if !stays || kind == Kind::Intra {
                band.scan = vec![0];
                let pick = |random: &mut Random, list: &[u32]| {
                    list[random.below(list.len() as u32) as usize]
                };
                if band.block == 8 {
                    bits.put(random.below(7), 5);
                    bits.put(pick(random, &[0, 1, 2, 3, 4, 10, 11, 12, 13, 14]), 4);
                } else {
                    bits.put(pick(random, &[10, 11, 13, 14, 15, 16]), 5);
                    bits.put(5 + random.below(5), 4);
                }
                loop {
                    let table = random.below(22);
                    if band.block == 8 || STEP_TABLES[table as usize] < 5 {
                        bits.put(table, 5);
                        break;
                    }
                }
            }
            let has_codes = random.one_in(2);
            bits.0.flag(has_codes);
            if has_codes {
                blocks = write_codes(random, bits, true);
            }
            let has_table = random.one_in(2);
            bits.0.flag(has_table);
            let table = if has_table { random.below(8) } else { 8 };
            if has_table {
                bits.put(table, 3);
            }
            runs = known_runs(table as usize);
            let has_changes = random.one_in(2);
            bits.0.flag(has_changes);
            if has_changes {
                write_changes(random, bits, &mut runs, blocks.len());
            }
        } else {
            changes_steps = random.one_in(2);
            if index == 0 && changes_steps {
                takes_steps = false;
            }
            let [has_changes, has_more, has_table, has_codes] = [0; 4].map(|_| random.one_in(2));
            let flags = [
                false,
                takes_vectors,
                changes_steps,
                takes_steps,
                has_changes,
                has_more,
                has_table,
                has_codes,
            ];
            flags.iter().for_each(|&flag| bits.0.flag(flag));
            if has_lengths {
                bits.any(random, 24);
            }
            let table = if has_table { random.below(8) } else { 8 };
            runs = known_runs(table as usize);
            if has_changes {
                // The codes come later, and all of them have at least 64.
                write_changes(random, bits, &mut runs, 64);
            }
            if has_table {
                bits.put(table, 3);
            }
            blocks = last_codes(true);
            if has_codes {
                blocks = write_codes(random, bits, true);
            }
            bits.any_or_none(random, 16);
            bits.put(quantizer, 5);
            if has_more {
                bits.0.align();
                write_more(random, bits);
            }
        }
        bits.0.align();
        let mut start = bits.0.len();
        let band = &self.bands[index];
        // FFmpeg counts a part of this band twice.
        let has_no_blocks = !is_four && (band.plane, band.number) == (0, 1);
        let mut writer = BandWriter {
            random: &mut self.random,
            bits: Writer::default(),
            band,
            kind,
            codes,
            blocks,
            runs,
            takes_vectors,
            takes_steps: takes_steps || !changes_steps,
            changes_steps,
            always_changes_steps,
            has_no_blocks,
            shift,
        };
        for (number, tile) in band.tiles().into_iter().enumerate() {
            let is_empty = writer
                .random
                .one_in(if kind == Kind::Intra { 20 } else { 5 });
            bits.0.flag(is_empty);
            let list = &mut self.macroblocks[number];
            if is_empty {
                if index == 0 {
                    for macroblock in list {
                        macroblock.kind = 1;
                        if is_four || !changes_steps {
                            macroblock.vectors = [[0; 2]; 2];
                        }
                    }
                }
                continue;
            }
            writer.bits = Writer::default();
            if index == 0 {
                writer.write_macroblocks(tile, list, None);
                let patterns = list
                    .iter()
                    .map(|macroblock| macroblock.pattern.count_ones());
                (0..patterns.sum()).for_each(|_| writer.write_block());
            } else {
                let mut own = vec![Macroblock::default(); list.len()];
                writer.write_macroblocks(tile, &mut own, Some(list));
                let patterns = own.iter().map(|macroblock| macroblock.pattern.count_ones());
                (0..patterns.sum()).for_each(|_| writer.write_block());
            }
            let body = std::mem::take(&mut writer.bits).0.bytes;
            // The length counts its own bytes too.
            bits.0.flag(true);
            let used = bits.0.len();
            let length = |more: usize| ((used + more).next_multiple_of(8) - start) / 8 + body.len();
            let (short, long) = (length(8), length(32));
            if short < 255 {
                bits.put(short as u32, 8);
                start += 8 * short;
            } else {
                bits.put(255, 8);
                bits.put(long as u32, 24);
                start += 8 * long;
            }
            bits.0.align();
            bits.0.bytes.extend(body);
        }
        bits.0.align();
    }
}

/// Writes parts that decoders skip.
fn write_more(random: &mut Random, bits: &mut Writer) {
    for _ in 0..random.below(3) {
        let length = 1 + random.below(5);
        bits.put(length, 8);
        bits.any(random, 8 * length);
    }
    bits.put(0, 8);
}

fn write_video(seed: u64, version: Version) -> Vec<u8> {
    let mut video = VideoWriter::new(seed, version);
    video.choose_layout();
    let mut packets = Vec::new();
    let count = 1 + video.random.below(6);
    while packets.len() < count as usize {
        let kind = match video.random.below(if packets.is_empty() { 1 } else { 9 }) {
            0 => Kind::Intra,
            1 | 2 => Kind::Droppable,
            3 if !video.layout.has_bands => Kind::Empty,
            4 if version == Version::Four => Kind::Both,
            5 if version == Version::Four => Kind::IntraWithGaps,
            4..7 if version == Version::Five && video.layout.has_bands => Kind::Scalable,
            _ => Kind::Inter,
        };
        if version == Version::Five && kind == Kind::Intra && !packets.is_empty() {
            let has_same = video.random.one_in(2);
            if !has_same {
                video.choose_layout();
            }
        }
        let mut packet = video.write_picture(kind);
        if kind == Kind::Intra && version == Version::Four && video.random.one_in(2) {
            // The next picture comes in the same packet, and is shown after those in between.
            (0..video.random.below(9)).for_each(|_| packet.push(b'a'));
            packet.push(0);
            packet.resize((packet.len() + 8) & !3, 0);
            packet.extend(video.write_picture(Kind::Inter));
            packets.push(packet);
            for _ in 0..video.random.below(3) {
                packets.push(video.write_picture(Kind::Both));
            }
            packet = video.write_picture(Kind::Last);
        }
        packets.push(packet);
    }
    let name = if version == Version::Four {
        b"IV41"
    } else {
        b"IV50"
    };
    avi(*name, video.size, &[], &packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_indeo_4_matches_ffmpeg() {
    compare(
        "indeo4.avi",
        &[],
        |seed| write_video(seed, Version::Four),
        |file| decode_avi(Codec::Indeo4, file),
    );
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_indeo_5_matches_ffmpeg() {
    compare(
        "indeo5.avi",
        &[],
        |seed| write_video(seed, Version::Five),
        |file| decode_avi(Codec::Indeo5, file),
    );
}
