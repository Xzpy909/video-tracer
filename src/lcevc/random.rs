//! Writes LCEVC with random contents, together with the frames that it belongs to.

use std::path::Path;
use std::process::Command;

use super::Enhancer;
use super::entropy::length_bits;
use super::header::{NAME, Settings, State, TileSizes};
use crate::random::{BitWriter, Random, for_each_seed};
use crate::{ChromaFormat, Frame};

/// A number with 7 bits in each byte.
fn number(value: usize) -> Vec<u8> {
    let digits = (1..4).take_while(|place| value >> (7 * place) != 0).count();
    let digit = |place| (value >> (7 * place) & 0x7f) as u8;
    (0..=digits)
        .rev()
        .map(|place| digit(place) | u8::from(place > 0) << 7)
        .collect()
}

/// Bytes, each with the table that it is coded with.
type Symbols = Vec<(usize, u8)>;

/// Random codes for the bytes that are used: the code, and its length.
fn write_table(
    random: &mut Random,
    bits: &mut BitWriter,
    bytes: impl Iterator<Item = u8>,
    version: u8,
) -> Vec<(u32, u32)> {
    let mut table = vec![(0, 0); 256];
    let mut used = [false; 256];
    bytes.for_each(|byte| used[usize::from(byte)] = true);
    let mut bytes: Vec<u8> = (0..=255).filter(|byte| used[usize::from(*byte)]).collect();
    match bytes[..] {
        [] => {
            bits.put(31, 5);
            bits.put(31, 5);
            return table;
        }
        [byte] if random.one_in(2) => {
            bits.put(0, 10);
            bits.put(byte.into(), 8);
            return table;
        }
        // A code needs a second byte then.
        [byte] => bytes.push(byte ^ 1),
        _ => {}
    }
    bytes.sort();
    let mut lengths = vec![0];
    let is_long = random.one_in(4);
    while lengths.len() < bytes.len() {
        let mut place = random.below(lengths.len() as u32) as usize;
        if is_long && random.one_in(2) {
            place = lengths.len() - 1;
        }
        if lengths[place] < 24 {
            lengths[place] += 1;
            lengths.push(lengths[place]);
        }
    }
    for place in (1..lengths.len()).rev() {
        lengths.swap(place, random.below(place as u32 + 1) as usize);
    }
    let least = *lengths.iter().min().unwrap();
    let most = *lengths.iter().max().unwrap();
    bits.put(least, 5);
    bits.put(most, 5);
    let size = length_bits(most - least, version);
    let codes = || lengths.iter().copied().zip(bytes.iter().copied());
    if bytes.len() > 31 || random.one_in(4) {
        bits.flag(true);
        let mut codes = codes().peekable();
        for byte in 0..=255 {
            let code = codes.next_if(|code| code.1 == byte);
            bits.flag(code.is_some());
            if let Some((length, _)) = code {
                bits.put(length - least, size);
            }
        }
    } else {
        bits.flag(false);
        bits.put(bytes.len() as u32, 5);
        for (length, byte) in codes() {
            bits.put(byte.into(), 8);
            bits.put(length - least, size);
        }
    }
    let mut next = 0;
    for length in (1..=most).rev() {
        for (_, byte) in codes().filter(|code| code.0 == length) {
            table[usize::from(byte)] = (next, length);
            next += 1;
        }
        next >>= 1;
    }
    table
}

/// Writes all symbols, as bytes or with codes. `first` comes before the codes.
fn write_symbols(
    random: &mut Random,
    symbols: &Symbols,
    tables: usize,
    first: Option<u8>,
    is_plain: bool,
    version: u8,
) -> Vec<u8> {
    if is_plain {
        return first
            .into_iter()
            .chain(symbols.iter().map(|symbol| symbol.1))
            .collect();
    }
    let mut bits = BitWriter::default();
    let mut codes = Vec::new();
    for table in 0..tables {
        let bytes = symbols.iter().filter(|symbol| symbol.0 == table);
        codes.push(write_table(
            random,
            &mut bits,
            bytes.map(|symbol| symbol.1),
            version,
        ));
    }
    if let Some(first) = first {
        bits.put(first.into(), 8);
    }
    for &(table, byte) in symbols {
        let (code, length) = codes[table][usize::from(byte)];
        bits.put(code, length);
    }
    bits.align();
    bits.bytes
}

struct Writer {
    random: Random,
    version: u8,
    /// Reads what was written, to know what belongs into the next parts.
    state: State,
    has_noise: bool,
    /// How many bits the samples without details have.
    depth: u32,
    /// The parts that later frames may have again.
    start: [Vec<u8>; 2],
}

impl Writer {
    fn part(&mut self, data: &mut Vec<u8>, kind: u8, part: &[u8]) {
        if part.len() <= 5 && !self.random.one_in(4) {
            data.push((part.len() as u8) << 5 | kind);
        } else {
            data.push(7 << 5 | kind);
            data.extend(number(part.len()));
        }
        data.extend(part);
    }

    fn settings(&mut self) -> Vec<u8> {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        let chroma = random.below(4);
        let has_planes = random.one_in(2);
        let planes = if chroma > 0 { random.below(2) } else { 0 };
        let is_large = random.one_in(2);
        let scales = [[2, 2, 2, 1, 0][random.below(5) as usize], random.below(3)];
        // The size must be a multiple of this.
        let unit = 2 << u32::from(is_large);
        let mut units = [unit, unit];
        for scale in scales {
            units[0] <<= u32::from(scale > 0);
            units[1] <<= u32::from(scale > 1);
        }
        if chroma == 1 || chroma == 2 {
            units[0] *= 2;
        }
        if chroma == 1 {
            units[1] *= 2;
        }
        let most = if random.one_in(4) { 400 } else { 130 };
        let size = units.map(|unit| unit * (1 + random.below(most / unit)));
        let is_usual = random.one_in(20) && 360 % units[0] == 0 && 200 % units[1] == 0;
        let number = if is_usual { 1 } else { 63 };
        bits.flag(has_planes);
        bits.put(number, 6);
        bits.flag(is_large);
        bits.put(chroma, 2);
        let base = random.below(4);
        self.depth = 8 + 2 * base;
        bits.put(base, 2);
        bits.put(base + random.below(4 - base), 2);
        let has_factor = random.one_in(2);
        bits.flag(has_factor);
        bits.flag(random.one_in(2));
        bits.flag(random.one_in(2));
        bits.flag(!random.one_in(4));
        let filter = random.below(5);
        bits.put(filter, 3);
        let has_edges = random.one_in(2);
        bits.flag(has_edges);
        bits.put(scales[1], 2);
        bits.put(scales[0], 2);
        let tile = match random.below(8) {
            0 => 1,
            1 => 2,
            2..5 => 3,
            _ => 0,
        };
        bits.put(tile, 2);
        bits.put(random.below(6).saturating_sub(3), 2);
        bits.flag(false);
        let has_chroma_factor = random.one_in(2);
        bits.flag(has_chroma_factor);
        if has_planes {
            bits.put(planes, 4);
            bits.put(0, 4);
        }
        if has_factor {
            bits.put(random.below(256), 8);
        }
        if filter == 4 {
            for most in [3000, 20000, 9000, 3000] {
                bits.put(random.below(most), 16);
            }
        }
        if has_edges {
            bits.put(random.below(256), 8);
        }
        if tile == 3 {
            for _ in 0..2 {
                bits.put(64 * (1 + random.below(4)), 16);
            }
        }
        if tile > 0 {
            bits.put(0, 5);
            bits.flag(random.one_in(2));
            bits.put(random.below(3), 2);
        }
        if number == 63 {
            size.iter().for_each(|size| bits.put(*size, 16));
        }
        if has_chroma_factor {
            bits.put(random.below(256), 8);
        }
        bits.align();
        bits.bytes
    }

    fn sequence(&mut self) -> Vec<u8> {
        let mut bits = BitWriter::default();
        let has_crop = self.random.one_in(3);
        bits.put(0x22, 8);
        bits.put(1, 2);
        bits.flag(has_crop);
        bits.put(0, 5);
        let mut bytes = bits.bytes;
        if has_crop {
            // Something must be left of small pictures.
            for _ in 0..2 {
                let crop = self.random.below(3) as usize;
                bytes.extend(number(crop & 1));
                bytes.extend(number(crop >> 1));
            }
        }
        bytes
    }

    /// Returns also whether there are coefficients, and whether there are signals.
    fn details(
        &mut self,
        settings: &Settings,
        is_key: bool,
        is_fresh: bool,
    ) -> (Vec<u8>, bool, bool) {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        let has_coefficients = !random.one_in(8);
        let is_field = random.one_in(8);
        let mut has_signals = settings.has_memory && !is_fresh;
        let (mut matrix, mut has_offset, mut has_step) = (0, false, false);
        bits.flag(!has_coefficients);
        if has_coefficients {
            matrix = random.below(6);
            (has_offset, has_step) = (random.one_in(3), !random.one_in(4));
            bits.put(matrix, 3);
            bits.flag(has_offset);
            bits.flag(is_field);
            bits.flag(is_fresh);
            bits.flag(has_step);
            bits.put(self.step(), 15);
            self.has_noise = self.random.one_in(4);
            bits.flag(self.has_noise);
        } else {
            has_signals &= random.one_in(2);
            bits.put(0, 4);
            bits.flag(is_field);
            bits.flag(is_fresh);
            bits.flag(has_signals);
            self.has_noise &= !is_key;
            if self.version < 2 {
                bits.align();
                return (bits.bytes, false, has_signals);
            }
        }
        if is_field {
            bits.flag(self.random.one_in(2));
            bits.put(0, 7);
        }
        if has_step {
            bits.put(self.step(), 15);
            bits.flag(self.random.one_in(2));
        }
        let count = [0, 0, 1, 1, 1, 2][matrix as usize] * settings.coefficients();
        for _ in 0..count {
            bits.put(self.random.below(256), 8);
        }
        if has_offset {
            bits.put(self.random.below(256), 8);
        }
        if self.has_noise {
            bits.put(self.random.below(2), 3);
            bits.put(self.random.below(32), 5);
        }
        bits.align();
        (bits.bytes, has_coefficients, has_signals)
    }

    fn step(&mut self) -> u32 {
        let most = [20, 300, 3000, 32767][self.random.below(4) as usize];
        1 + self.random.below(most)
    }

    /// The data for one coefficient of some blocks.
    fn coefficients(&mut self, blocks: usize, is_plain: bool) -> Vec<u8> {
        let random = &mut self.random;
        let mut symbols = Vec::new();
        let most = [1, 10, 300][random.below(3) as usize];
        let large = [2, 40, 8192][random.below(3) as usize];
        let mut left = blocks;
        while left > 0 {
            let run = random.below(most).min(random.below(most)) as usize;
            left -= 1;
            let mut run = run.min(left);
            left -= run;
            if left == 0 && random.one_in(2) {
                run += random.below(100) as usize;
            }
            let value = random.signed(large).clamp(-8192, 8191);
            let more = u8::from(run > 0) << 7;
            if (-32..32).contains(&value) && !random.one_in(20) {
                symbols.push((0, (2 * value + 0x40) as u8 | more));
            } else {
                let value = 2 * value + 0x4000;
                symbols.push((0, value as u8 | 1));
                symbols.push((1, (value >> 8) as u8 | more));
            }
            if run > 0 {
                symbols.extend(number(run).into_iter().map(|byte| (2, byte)));
            }
        }
        write_symbols(random, &symbols, 3, None, is_plain, self.version)
    }

    fn signals(&mut self, blocks: usize, is_plain: bool) -> Vec<u8> {
        let random = &mut self.random;
        let first = random.below(2);
        let most = [2, 30, 1000][random.below(3) as usize];
        let count = random.below(40);
        let mut symbols = Symbols::new();
        for place in 0..count {
            let run = 1 + random.below(most) as usize;
            let signal = (first + place) as usize & 1;
            symbols.extend(number(run).into_iter().map(|byte| (signal, byte)));
        }
        for place in count..count + 2 {
            let signal = (first + place) as usize & 1;
            symbols.extend(number(blocks).into_iter().map(|byte| (signal, byte)));
        }
        write_symbols(
            random,
            &symbols,
            2,
            Some(first as u8),
            is_plain,
            self.version,
        )
    }

    /// The sizes of some chunks.
    fn sizes(&mut self, sizes: &[usize], has_differences: bool) -> Vec<u8> {
        let mut symbols = Symbols::new();
        let mut last = 0;
        for &size in sizes {
            let value = match has_differences {
                true => size as i32 - last,
                false => size as i32,
            };
            last = size as i32;
            let is_short = match has_differences {
                true => (-64..64).contains(&value),
                false => value < 128,
            };
            symbols.push((0, (value << 1) as u8 | u8::from(!is_short)));
            if !is_short {
                symbols.push((1, (value >> 7) as u8));
            }
        }
        write_symbols(&mut self.random, &symbols, 2, None, false, self.version)
    }

    fn chunks(
        &mut self,
        settings: &Settings,
        has_coefficients: bool,
        has_signals: bool,
    ) -> Vec<u8> {
        // For each group whether it has plain bytes, and the chunks for all tiles.
        let mut groups: Vec<(bool, Vec<Vec<u8>>)> = Vec::new();
        let block = settings.block();
        for plane in 0..settings.planes {
            for layer in [1, 0, 0].into_iter().enumerate() {
                let (is_signals, layer) = (layer.0 == 2, layer.1);
                let is_there = if is_signals {
                    has_signals
                } else {
                    has_coefficients
                };
                let count = if is_signals {
                    1
                } else {
                    settings.coefficients()
                };
                let tiles = settings.tiles(layer, plane);
                for _ in 0..if is_there { count } else { 0 } {
                    let (is_plain, is_rare) = (self.random.one_in(3), self.random.one_in(3));
                    let mut chunks = Vec::new();
                    for tile in 0..tiles {
                        let (_, (width, height)) = settings.tile(layer, plane, tile);
                        let blocks = width.div_ceil(block) * height.div_ceil(block);
                        // Coded sizes have 15 bits, one of them for the sign.
                        let most = match settings.tile_sizes {
                            TileSizes::Plain => usize::MAX,
                            _ => 1 << 14,
                        };
                        let is_empty = self.random.one_in(if is_rare { 1 } else { 4 });
                        let chunk = loop {
                            let chunk = match is_empty {
                                true => Vec::new(),
                                false if is_signals => self.signals(blocks, is_plain),
                                false => self.coefficients(blocks, is_plain),
                            };
                            if chunk.len() < most {
                                break chunk;
                            }
                        };
                        chunks.push(chunk);
                    }
                    groups.push((is_plain, chunks));
                }
            }
        }
        let mut bits = BitWriter::default();
        if !settings.has_tiles() {
            for (is_plain, chunks) in &groups {
                bits.flag(!chunks[0].is_empty());
                bits.flag(*is_plain);
            }
            bits.align();
            let chunks = groups.iter().map(|group| &group.1[0]);
            for chunk in chunks.filter(|chunk| !chunk.is_empty()) {
                bits.bytes.extend(number(chunk.len()));
                bits.bytes.extend(chunk);
            }
            return bits.bytes;
        }
        groups.iter().for_each(|group| bits.flag(group.0));
        bits.align();
        let uses = groups.iter().flat_map(|group| &group.1);
        let uses: Vec<bool> = uses.map(|chunk| !chunk.is_empty()).collect();
        if uses.is_empty() {
            return Vec::new();
        }
        if settings.has_runs {
            bits.bytes.push(u8::from(uses[0]));
            for run in uses.chunk_by(|a, b| a == b) {
                bits.bytes.extend(number(run.len()));
            }
        } else {
            uses.iter().for_each(|is_used| bits.flag(*is_used));
            bits.align();
        }
        let mut data = bits.bytes;
        for (_, chunks) in groups {
            let chunks: Vec<_> = chunks.iter().filter(|chunk| !chunk.is_empty()).collect();
            if settings.tile_sizes != TileSizes::Plain && !chunks.is_empty() {
                let sizes: Vec<_> = chunks.iter().map(|chunk| chunk.len()).collect();
                let has_differences = settings.tile_sizes == TileSizes::Differences;
                data.extend(self.sizes(&sizes, has_differences));
            }
            for chunk in chunks {
                if settings.tile_sizes == TileSizes::Plain {
                    data.extend(number(chunk.len()));
                }
                data.extend(chunk);
            }
        }
        data
    }

    fn unit(&mut self, is_first: bool) -> Vec<u8> {
        let is_key = is_first || self.random.one_in(6);
        let mut data = Vec::new();
        if is_first {
            if self.version < 2 || self.random.one_in(2) {
                let mut part = vec![0, 4];
                part.extend(NAME);
                part.push(self.version);
                self.part(&mut data, 5, &part);
            }
            let settings = self.settings();
            let sequence = self.sequence();
            self.part(&mut data, 0, &sequence);
            self.part(&mut data, 1, &settings);
            self.start = [sequence, settings];
            let mut state = State::default();
            state.parse(&data, true).expect("the settings");
            self.state = state;
        } else if is_key && self.random.one_in(2) {
            let [sequence, settings] = self.start.clone();
            self.part(&mut data, 0, &sequence);
            self.part(&mut data, 1, &settings);
        }
        let settings = self.state.settings().unwrap().clone();
        let is_fresh = is_key || self.random.one_in(8);
        let (part, has_coefficients, has_signals) = self.details(&settings, is_key, is_fresh);
        self.part(&mut data, 2, &part);
        if has_coefficients || has_signals {
            let chunks = self.chunks(&settings, has_coefficients, has_signals);
            let kind = if settings.has_tiles() { 4 } else { 3 };
            self.part(&mut data, kind, &chunks);
        }
        if self.random.one_in(4) {
            let sharpness = self.random.below(64) as u8;
            self.part(&mut data, 5, &[23, sharpness]);
        }
        if self.random.one_in(8) {
            self.part(&mut data, 6, &[0xaa; 3]);
        }
        let mut unit = vec![0, 0, 1, if is_key { 0x7b } else { 0x79 }, 0xff];
        let mut zeros = 0;
        for byte in data {
            if zeros == 2 && byte < 4 {
                unit.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            unit.push(byte);
        }
        unit.push(0x80);
        unit
    }

    /// The planes of a frame without the details.
    fn base(&mut self, settings: &Settings) -> Vec<Vec<u16>> {
        let random = &mut self.random;
        let most = (1 << self.depth) - 1;
        let count = if settings.chroma == ChromaFormat::Gray {
            1
        } else {
            3
        };
        let mut planes = Vec::new();
        for plane in 0..count {
            let (width, height) = settings.plane_size(2, plane);
            let start = random.signed(most);
            let steps = [0; 2].map(|_| random.signed(1 + most / 16));
            let noise = [1, 1 + most / 20, most][random.below(3) as usize];
            let mut samples = Vec::new();
            for y in 0..height as i32 {
                for x in 0..width as i32 {
                    let sample = start + steps[0] * x + steps[1] * y + random.signed(noise);
                    // Goes up and down.
                    let sample = sample.rem_euclid(2 * most + 1);
                    samples.push(sample.min(2 * most - sample).clamp(0, most) as u16);
                }
            }
            planes.push(samples);
        }
        planes
    }
}

/// A file with the size, and for each frame the data of LCEVC and the samples. Also the frames
/// with the details.
fn write(seed: u64) -> (Vec<u8>, Vec<Frame>) {
    let mut random = Random::new(seed);
    let version = [2, 2, 1, 0][random.below(4) as usize];
    let mut writer = Writer {
        random,
        version,
        state: State::default(),
        has_noise: false,
        depth: 0,
        start: Default::default(),
    };
    let mut enhancer = Enhancer::new();
    let (mut file, mut frames) = (Vec::new(), Vec::new());
    for time in 0..6 {
        let unit = writer.unit(time == 0);
        let settings = writer.state.settings().unwrap().clone();
        let (size, chroma) = (settings.layer_size(2), settings.chroma);
        let planes = writer.base(&settings);
        let put = |file: &mut Vec<u8>, value: usize| file.extend((value as u32).to_le_bytes());
        if time == 0 {
            file.extend(b"LCEV");
            let chroma = match chroma {
                ChromaFormat::Gray => 0,
                ChromaFormat::Yuv420 => 1,
                ChromaFormat::Yuv422 => 2,
                _ => 3,
            };
            let depth = writer.depth as usize;
            [size.0, size.1, chroma, depth]
                .into_iter()
                .for_each(|value| put(&mut file, value));
        }
        put(&mut file, unit.len());
        file.extend(&unit);
        let base = if writer.depth == 8 {
            let bytes = |plane: &Vec<u16>| plane.iter().map(|sample| *sample as u8).collect();
            let planes: Vec<Vec<u8>> = planes.iter().map(bytes).collect();
            planes.iter().for_each(|plane| file.extend(plane));
            let planes: Vec<&[u8]> = planes.iter().map(|plane| &plane[..]).collect();
            Frame::from_planes(size, chroma, &planes, Some(time))
        } else {
            let samples = planes.iter().flatten();
            file.extend(samples.flat_map(|sample| sample.to_le_bytes()));
            let planes: Vec<&[u16]> = planes.iter().map(|plane| &plane[..]).collect();
            let depth = writer.depth as u8;
            Frame::from_planes_16(size, chroma, depth, &planes, Some(time))
        };
        let frame = enhancer.enhance(&base.unwrap(), &unit);
        let frame = frame.unwrap_or_else(|error| panic!("seed {seed}, frame {time}: {error}"));
        assert!(!frame.is_damaged(), "seed {seed}, frame {time}");
        frames.push(frame);
    }
    (file, frames)
}

/// Decodes a file with the program that an environment variable names.
fn reference(program: &str, path: &Path) -> Vec<u8> {
    let target = path.with_extension("yuv");
    let output = Command::new(program).arg(path).arg(&target).output();
    let output = output.expect("the program should work");
    assert!(output.status.success() && output.stdout.is_empty());
    let samples = std::fs::read(&target).unwrap();
    std::fs::remove_file(target).unwrap();
    samples
}

#[test]
#[ignore = "needs a program that uses lcevcdec"]
fn random_lcevc_matches_lcevcdec() {
    // It is no part of common systems.
    let Ok(program) = std::env::var("TRACER_LCEVC") else {
        return println!("TRACER_LCEVC does not name a program to compare with");
    };
    for_each_seed("lcevc", |seed, path| {
        let (file, frames) = write(seed);
        std::fs::write(path, &file).unwrap();
        (frames, reference(&program, path))
    });
}
