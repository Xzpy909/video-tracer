//! Writes videos with random contents and compares all frames with FFmpeg.
//!
//! Coefficients stay so small that no sum of them needs more than 16 bits. Beyond that, what
//! FFmpeg shows depends on the processor.

use std::{env, fs};

use crate::Codec;
use crate::decoder::Format;
use crate::output::Output;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

use super::Container;
use super::coefficients::{
    ABOVE, END, HasDc, LARGE_TREE, LEAST, LEFT, RUN_TREE, run_codes, token_codes,
};
use super::models::{CHANGE_TREE, Models, Values};
use super::modes::{Kind, MODE_TREE, MODES, ModeReader, Nearby, Reference, SHORT_TREE, Vector};
use super::range::{RangeReader, Tree};
use super::render::LARGEST;
use super::tables::{
    AC_FACTORS, AC_UPDATES, DC_FACTORS, DC_UPDATES, EXTRA_BITS, GROUPS, LONG_VECTOR_UPDATES,
    MODE_CHANGES, ORDER_UPDATES, RUN_UPDATES, SHORT_VECTOR_UPDATES, VECTOR_KIND_UPDATES,
};
use super::tables5;

/// Bits for the arithmetic coder, each with the probability of a 0.
#[derive(Default)]
pub(crate) struct RangeWriter(Vec<(bool, u8)>);

impl RangeWriter {
    pub fn put(&mut self, bit: bool, probability: u8) {
        self.0.push((bit, probability));
    }

    pub fn flag(&mut self, bit: bool) {
        self.put(bit, 128);
    }

    pub fn number(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            self.flag(value >> bit & 1 > 0);
        }
    }

    fn tree(&mut self, tree: &Tree, probabilities: &[u8], result: usize) {
        fn find(tree: &Tree, node: usize, result: usize, path: &mut Vec<(usize, bool)>) -> bool {
            for (bit, &next) in [false, true].into_iter().zip(&tree[node]) {
                path.push((node, bit));
                let is_found = match usize::try_from(next) {
                    Ok(next) => find(tree, next, result, path),
                    Err(_) => !next as usize == result,
                };
                if is_found {
                    return true;
                }
                path.pop();
            }
            false
        }
        let mut path = Vec::new();
        assert!(find(tree, 0, result, &mut path), "{result} is not there");
        for (node, bit) in path {
            self.put(bit, probabilities[node]);
        }
    }

    /// Codes everything.
    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut low = 0u32;
        let mut range = 255u32;
        // The bits until the next byte is complete.
        let mut left = 24;
        let mut double = |low: &mut u32| {
            if *low >> 31 > 0 {
                let place = bytes.iter().rposition(|&byte| byte < 255).unwrap();
                bytes[place] += 1;
                bytes[place + 1..].fill(0);
            }
            *low <<= 1;
            left -= 1;
            if left == 0 {
                bytes.push((*low >> 24) as u8);
                *low &= 0xff_ffff;
                left = 8;
            }
        };
        for &(bit, probability) in &self.0 {
            let split = 1 + (((range - 1) * u32::from(probability)) >> 8);
            if bit {
                low += split;
                range -= split;
            } else {
                range = split;
            }
            while range < 128 {
                range <<= 1;
                double(&mut low);
            }
        }
        for _ in 0..32 {
            double(&mut low);
        }
        bytes
    }
}

/// A block as it is in the stream: the first coefficient less its prediction, and then the
/// others in their order there.
struct Block {
    values: [i16; 64],
    /// Whether it ends with zeros up to the end rather than with a token for that.
    is_full: bool,
}

/// One of the videos in a file.
struct Layer {
    version: u8,
    has_filters: bool,
    is_interlaced: bool,
    columns: usize,
    rows: usize,
    models: Models,
}

/// Writes changes of a model.
fn write_update(random: &mut Random, range: &mut RangeWriter, stays: u8, rarity: u32) {
    let is_new = random.one_in(rarity);
    range.put(is_new, stays);
    if is_new {
        range.number(random.below(128), 7);
    }
}

fn write_mode_updates(random: &mut Random, range: &mut RangeWriter) {
    for _ in 0..3 {
        let is_new = random.one_in(3);
        range.put(is_new, 174);
        if is_new {
            range.number(random.below(16), 4);
        }
        let has_changes = random.one_in(3);
        range.put(has_changes, 254);
        for _ in 0..if has_changes { 20 } else { 0 } {
            let is_changed = random.one_in(4);
            range.put(is_changed, 205);
            if is_changed {
                range.flag(random.one_in(2));
                let change = random.below(7) as usize;
                range.tree(CHANGE_TREE, &MODE_CHANGES, change);
                if change == 0 {
                    range.number(random.below(128), 7);
                }
            }
        }
    }
}

fn write_vector_updates(random: &mut Random, range: &mut RangeWriter, rarity: u32) {
    write_mode_updates(random, range);
    let updates = [
        VECTOR_KIND_UPDATES.as_flattened(),
        SHORT_VECTOR_UPDATES.as_flattened(),
        LONG_VECTOR_UPDATES.as_flattened(),
    ];
    for &stays in updates.concat().iter() {
        write_update(random, range, stays, rarity);
    }
}

fn write_coefficient_updates(random: &mut Random, range: &mut RangeWriter, rarity: u32) {
    for &stays in DC_UPDATES.as_flattened() {
        write_update(random, range, stays, rarity);
    }
    let has_order = random.one_in(2);
    range.flag(has_order);
    if has_order {
        for &stays in &ORDER_UPDATES[1..] {
            let is_new = random.one_in(rarity);
            range.put(is_new, stays);
            if is_new {
                range.number(random.below(16), 4);
            }
        }
    }
    let updates = [
        RUN_UPDATES.as_flattened(),
        AC_UPDATES.as_flattened().as_flattened().as_flattened(),
    ];
    for &stays in updates.concat().iter() {
        write_update(random, range, stays, rarity);
    }
}

fn write_vector(
    random: &mut Random,
    range: &mut RangeWriter,
    models: &Models,
    nearby: &Nearby,
) -> Vector {
    let mut vector = match nearby.is_next {
        true => nearby.vectors[0],
        false => [0; 2],
    };
    for (part, value) in vector.iter_mut().enumerate() {
        let most = [4, 8, 30, 256][random.below(4) as usize];
        let size = random.below(most) as u16;
        // A long one can also have a size that a short one could have, but not below 8.
        range.put(size >= 8, models.is_long[part]);
        if size >= 8 {
            let bits = &models.long_vectors[part];
            for bit in [0, 1, 2, 7, 6, 5, 4] {
                range.put(size >> bit & 1 > 0, bits[bit]);
            }
            if size >= 16 {
                range.put(size >> 3 & 1 > 0, bits[3]);
            }
        } else {
            range.tree(SHORT_TREE, &models.short_vectors[part], size.into());
        }
        let is_negative = random.one_in(2);
        if size > 0 {
            range.put(is_negative, models.sign[part]);
        }
        *value += size as i16 * if is_negative { -1 } else { 1 };
    }
    vector
}

/// Writes how a macroblock is predicted.
fn write_mode(
    random: &mut Random,
    range: &mut RangeWriter,
    modes: &mut ModeReader,
    models: &Models,
) {
    let mut nearby = modes.nearby(Reference::Last);
    let probabilities = modes.probabilities[(nearby.count + 1) % 3][modes.last_mode];
    let mode = random.below(10) as usize;
    range.put(mode == modes.last_mode, probabilities[0]);
    if mode != modes.last_mode {
        range.tree(MODE_TREE, &probabilities[1..], mode);
        modes.last_mode = mode;
    }
    let (kind, reference) = MODES[mode];
    if reference == Reference::Golden {
        nearby = modes.nearby(reference);
    }
    let vector = match kind {
        Kind::Intra | Kind::Still => [0; 2],
        Kind::New => write_vector(random, range, models, &nearby),
        Kind::Nearest => nearby.vectors[0],
        Kind::Near => nearby.vectors[1],
        Kind::Four => {
            let kinds = [0; 4].map(|_| random.below(4));
            for kind in kinds {
                range.number(kind, 2);
            }
            let vectors = kinds.map(|kind| match kind {
                0 => [0; 2],
                1 => write_vector(random, range, models, &nearby),
                kind => nearby.vectors[kind as usize - 2],
            });
            vectors[3]
        }
    };
    modes.before.push((reference, vector));
}

/// The number of zeros from `index` on.
fn zeros(block: &Block, index: usize) -> usize {
    let rest = block.values[index..].iter();
    rest.take_while(|&&value| value == 0).count()
}

/// The token for a value, and what is added to the least value with it.
fn token(value: i16) -> (usize, u32) {
    let size = value.abs();
    let token = LEAST.partition_point(|&least| least <= size) - 1;
    (token, (size - LEAST[token]) as u32)
}

fn write_value(range: &mut RangeWriter, nodes: &[u8], values: &Values, value: i16) {
    let (token, more) = token(value);
    range.put(token > 1, nodes[2]);
    if token > 1 {
        range.put(token > 4, nodes[3]);
    }
    match token {
        1 => {}
        2..=4 => {
            range.put(token > 2, nodes[4]);
            if token > 2 {
                range.put(token > 3, values[5]);
            }
        }
        _ => {
            range.tree(LARGE_TREE, &values[6..], token - 5);
            let count = [1, 2, 3, 4, 5, 11][token - 5];
            for bit in (0..count).rev() {
                range.put(more >> bit & 1 > 0, EXTRA_BITS[token - 5][bit]);
            }
        }
    }
    range.flag(value < 0);
}

fn write_block(
    range: &mut RangeWriter,
    models: &Models,
    is_chroma: usize,
    first: &[u8; 5],
    block: &Block,
) {
    let mut values = &models.dc[is_chroma];
    let mut nodes: &[u8] = first;
    let mut index = 0;
    let mut before = 1;
    while index < 64 {
        let value = block.values[index];
        if before > 0 || index <= 1 {
            range.put(value != 0, nodes[0]);
        }
        if value != 0 {
            write_value(range, nodes, values, value);
            before = if value.abs() == 1 { 1 } else { 2 };
            index += 1;
        } else {
            before = 0;
            if index == 0 {
                index = 1;
            } else {
                let zeros = zeros(block, index);
                let is_end = index + zeros == 64 && !block.is_full;
                range.put(!is_end, nodes[1]);
                if is_end {
                    break;
                }
                let runs = &models.runs[usize::from(index >= 6)];
                range.tree(RUN_TREE, runs, if zeros > 8 { 0 } else { zeros });
                for bit in 0..if zeros > 8 { 6 } else { 0 } {
                    range.put((zeros - 9) >> bit & 1 > 0, runs[8 + bit]);
                }
                index += zeros;
            }
        }
        if index < 64 {
            values = &models.ac[is_chroma][before][usize::from(GROUPS[index])];
            nodes = values;
        }
    }
}

fn write_empty(bits: &mut BitWriter, count: u32) {
    match count {
        0 | 1 => bits.put(count, 2),
        2..6 => bits.put(2 << 2 | (count - 2), 4),
        6..10 => bits.put(3 << 3 | (count - 6), 5),
        _ => bits.put(7 << 6 | (count - 10), 9),
    }
}

/// Writes all blocks with Huffman codes.
fn write_huffman(random: &mut Random, models: &Models, blocks: &[Block]) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let is_chroma = |number: usize| usize::from(number % 6 >= 4);
    // How many of the next blocks were already said to be empty.
    let mut empty = [[0; 2]; 2];
    for (number, block) in blocks.iter().enumerate() {
        let plane = is_chroma(number);
        // How many blocks after this one have nothing either.
        let mut write_more = |bits: &mut BitWriter, is_empty: &dyn Fn(&Block) -> bool| {
            let others = (number + 1..blocks.len()).filter(|&other| is_chroma(other) == plane);
            let count = others.take_while(|&other| is_empty(&blocks[other])).count();
            let count = random.below(count.min(73) as u32 + 1);
            write_empty(bits, count);
            count
        };
        let has_none = |block: &Block| !block.is_full && zeros(block, 1) == 63;
        let mut codes = token_codes(&models.dc[plane]);
        let mut index = 0;
        while index < 64 {
            let mut before = 0;
            let value = block.values[index];
            if index < 2 && empty[index][plane] > 0 {
                empty[index][plane] -= 1;
                if index == 1 {
                    break;
                }
                index = 1;
            } else if value != 0 {
                let (token, more) = token(value);
                bits.code(&codes, token as u16);
                bits.put(more, [0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 11][token]);
                bits.flag(value < 0);
                before = if token == 1 { 1 } else { 2 };
                index += 1;
            } else if index == 0 {
                bits.code(&codes, 0);
                empty[0][plane] = write_more(&mut bits, &|block| block.values[0] == 0);
                index = 1;
            } else {
                let zeros = zeros(block, index);
                if index + zeros == 64 && !block.is_full {
                    bits.code(&codes, END as u16);
                    if index == 1 {
                        empty[1][plane] = write_more(&mut bits, &has_none);
                    }
                    break;
                }
                bits.code(&codes, 0);
                let runs = run_codes(&models.runs[usize::from(index >= 6)]);
                bits.code(&runs, zeros.min(9) as u16 - 1);
                if zeros > 8 {
                    bits.put(zeros as u32 - 9, 6);
                }
                index += zeros;
            }
            if index < 64 {
                let group = usize::from(GROUPS[index].min(3));
                codes = token_codes(&models.ac[plane][before][group]);
            }
        }
    }
    // Else FFmpeg takes the last block for one that is not complete.
    bits.put(0, 8);
    bits.bytes
}

impl Layer {
    fn new(random: &mut Random, columns: usize, rows: usize) -> Layer {
        Layer {
            version: 6 + random.below(3) as u8,
            has_filters: !random.one_in(4),
            is_interlaced: false,
            columns,
            rows,
            models: Models::new(false),
        }
    }

    fn blocks(&self, random: &mut Random, quality: usize) -> Vec<Block> {
        let [dc_factor, factor] =
            [&DC_FACTORS, &AC_FACTORS].map(|factors| 4 * i32::from(factors[quality]));
        let rarity = 1 + random.below(30);
        let emptiness = 1 + random.below(4);
        let largest = [1, 3, 20, 2000][random.below(4) as usize];
        let count = 6 * self.columns * self.rows;
        let make = |number| {
            let mut values = [0; 64];
            values[0] = match random.one_in(2) {
                true => random.signed(6) as i16,
                false => 0,
            };
            // How much there can still be. Chroma mostly starts with 128.
            let dc = if number % 6 >= 4 { 160 } else { 40 };
            let mut room = (12_000 - dc * dc_factor).max(0) / factor;
            let end = match random.below(emptiness) {
                0 => 1 + random.below(64) as usize,
                _ => 1,
            };
            for value in &mut values[1..end] {
                if random.one_in(rarity) {
                    let new = random.signed(largest.min(room));
                    room -= new.abs();
                    *value = new as i16;
                }
            }
            Block {
                values,
                is_full: values[63] == 0 && random.one_in(20),
            }
        };
        (0..count).map(make).collect()
    }

    /// Writes a new filter for the prediction.
    fn write_filter(&self, random: &mut Random, range: &mut RangeWriter) {
        let is_open = random.one_in(2);
        range.flag(is_open);
        if is_open {
            range.number([0, random.below(32)][random.below(2) as usize], 5);
            range.number(random.below(8), 3);
        } else {
            range.flag(random.one_in(2));
        }
        if self.version == 8 {
            range.number(random.below(16), 4);
        }
    }

    fn write(&mut self, random: &mut Random, is_key: bool) -> Vec<u8> {
        let quality = random.below(64) as usize;
        let is_separate = random.one_in(2);
        let has_huffman_codes = is_separate && random.one_in(2);
        let mut bytes = vec![u8::from(!is_key) << 7 | (quality as u8) << 1 | is_separate as u8];
        if is_key {
            let filters = if self.has_filters {
                1 + random.below(3)
            } else {
                0
            };
            bytes.push(self.version << 3 | (filters as u8) << 1 | self.is_interlaced as u8);
        }
        let place = bytes.len();
        if is_separate || !self.has_filters {
            bytes.extend([0, 2]);
        }
        let mut range = RangeWriter::default();
        if is_key {
            let size = [self.rows as u8, self.columns as u8];
            bytes.extend([size, size].concat());
            range.number(random.below(4), 2);
        } else {
            range.flag(random.one_in(4));
        }
        let mut has_new_filter = is_key;
        if self.has_filters && !is_key {
            let smooths_edges = random.one_in(2);
            range.flag(smooths_edges);
            if smooths_edges {
                range.flag(random.one_in(2));
            }
            has_new_filter = self.version == 8 && random.one_in(2);
            if self.version == 8 {
                range.flag(has_new_filter);
            }
        }
        if self.has_filters && has_new_filter {
            self.write_filter(random, &mut range);
        }
        range.flag(has_huffman_codes);

        // The decoder tells what comes out of the changes. They don't depend on anything.
        let mut updates = RangeWriter::default();
        let rarity = [1, 3, 20, 1000][random.below(4) as usize];
        if is_key {
            self.models = Models::new(self.is_interlaced);
        } else {
            write_vector_updates(random, &mut updates, rarity);
        }
        write_coefficient_updates(random, &mut updates, rarity);
        let changes = updates.bytes();
        let mut reader = RangeReader::new(&changes);
        if !is_key {
            self.models.read_vectors(&mut reader);
        }
        self.models.read_coefficients(&mut reader, is_key);
        range.0.append(&mut updates.0);

        let blocks = self.blocks(random, quality);
        let coefficients = self.write_macroblocks(random, &mut range, is_key, is_separate, &blocks);
        bytes.extend(range.bytes());
        if is_separate {
            let start = (bytes.len() as u16).to_be_bytes();
            bytes[place..place + 2].copy_from_slice(&start);
            match has_huffman_codes {
                true => bytes.extend(write_huffman(random, &self.models, &blocks)),
                false => bytes.extend(coefficients.bytes()),
            }
        }
        bytes
    }

    /// Writes all macroblocks. If the coefficients are apart from the rest, they are returned.
    fn write_macroblocks(
        &self,
        random: &mut Random,
        range: &mut RangeWriter,
        is_key: bool,
        is_separate: bool,
        blocks: &[Block],
    ) -> RangeWriter {
        let models = &self.models;
        let mut coefficients = RangeWriter::default();
        let field_probability = random.below(256);
        if self.is_interlaced {
            range.number(field_probability, 8);
        }
        let mut modes = ModeReader::new(&models.modes, self.columns, self.rows);
        let contexts = models.dc_contexts();
        let mut above: Vec<HasDc> = vec![[false; 4]; self.columns];
        let mut left: HasDc = [false; 4];
        let mut has_fields = false;
        for (number, blocks) in blocks.chunks(6).enumerate() {
            let column = number % self.columns;
            if column == 0 {
                left = [false; 4];
            }
            if self.is_interlaced {
                let probability = match (column, has_fields) {
                    (0, _) => field_probability,
                    (_, true) => field_probability - field_probability / 2,
                    (_, false) => field_probability + (256 - field_probability) / 2,
                };
                has_fields = random.one_in(2);
                range.put(has_fields, probability as u8);
            }
            if !is_key {
                write_mode(random, range, &mut modes, models);
            }
            let range = match is_separate {
                true => &mut coefficients,
                false => &mut *range,
            };
            for (index, block) in blocks.iter().enumerate() {
                let is_chroma = usize::from(index >= 4);
                let (left, above) = (&mut left[LEFT[index]], &mut above[column][ABOVE[index]]);
                let nearby = usize::from(*left) + usize::from(*above);
                write_block(
                    range,
                    models,
                    is_chroma,
                    &contexts[is_chroma][nearby],
                    block,
                );
                *left = block.values[0] != 0;
                *above = *left;
            }
        }
        coefficients
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vp6_matches_ffmpeg() {
    compare("vp6.avi", false);
}

/// FFmpeg 8.1 decodes these, but 6.1 does not.
#[test]
#[ignore = "needs FFmpeg"]
fn random_interlaced_vp6_matches_new_ffmpeg() {
    if env::var_os("VIDEO_TRACER_NEW_FFMPEG").is_none() {
        eprintln!("not compared without VIDEO_TRACER_NEW_FFMPEG");
        return;
    }
    compare("interlaced.vp6.avi", true);
}

fn compare(extension: &str, is_interlaced: bool) {
    const KINDS: [(Codec, &[u8; 4]); 3] = [
        (Codec::Vp6, b"VP62"),
        (Codec::Vp6Flash, b"VP6F"),
        (Codec::Vp6FlashAlpha, b"VP6A"),
    ];
    for_each_seed(extension, |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let (codec, fourcc) = KINDS[random.below(3) as usize];
        let [columns, rows] = [0; 2].map(|_| 1 + random.below(7) as usize);
        let mut size = (16 * columns, 16 * rows);
        // What is hidden comes either from the container or from a byte in front.
        let mut config = Vec::new();
        if codec != Codec::Vp6 {
            let hidden = [0; 2].map(|_| random.below(16) as usize);
            match random.one_in(2) {
                true => config.push((hidden[0] << 4 | hidden[1]) as u8),
                false => size = (size.0 - hidden[0], size.1 - hidden[1]),
            }
        }
        let mut layers = vec![Layer::new(random, columns, rows)];
        // Not in the video for transparency, where FFmpeg puts such rows in the wrong places.
        layers[0].is_interlaced = is_interlaced;
        if codec == Codec::Vp6FlashAlpha {
            layers.push(Layer::new(random, columns, rows));
        }
        let count = 1 + random.below(6);
        let packets: Vec<_> = (0..count)
            .map(|number| {
                let is_key = number == 0 || random.one_in(5);
                let parts = layers.iter_mut().map(|layer| layer.write(random, is_key));
                let parts: Vec<_> = parts.collect();
                let start = match parts.len() {
                    1 => Vec::new(),
                    _ => (parts[0].len() as u32).to_be_bytes()[1..].to_vec(),
                };
                [start, parts.concat()].concat()
            })
            .collect();
        let file = avi(*fourcc, size, &config, &packets);
        fs::write(path, &file).unwrap();
        (
            decode_avi(codec, &file),
            ffmpeg(path, &["-flags", "+unaligned"]),
        )
    });
}

/// Writes a picture of VP5. After the probabilities there are just `count` random bytes, which
/// all stand for something.
fn write_vp5(
    random: &mut Random,
    size: Option<[usize; 2]>,
    is_interlaced: bool,
    count: u32,
) -> Vec<u8> {
    let mut range = RangeWriter::default();
    range.flag(size.is_none());
    range.flag(random.one_in(2));
    range.number(random.below(64), 6);
    if let Some(size) = size {
        range.number(random.below(256), 8);
        range.number(random.below(6), 5);
        range.number(random.below(4), 2);
        range.flag(is_interlaced);
        for _ in 0..2 {
            for part in size {
                range.number(part as u32, 8);
            }
        }
        range.number(random.below(4), 2);
    }
    let rarity = [1, 3, 20, 1000][random.below(4) as usize];
    if size.is_none() {
        write_mode_updates(random, &mut range);
        for part in [0..4, 4..11] {
            for updates in &tables5::VECTOR_UPDATES {
                for &stays in &updates[part.clone()] {
                    write_update(random, &mut range, stays, rarity);
                }
            }
        }
    }
    let updates = [
        tables5::DC_UPDATES.as_flattened(),
        tables5::AC_UPDATES
            .as_flattened()
            .as_flattened()
            .as_flattened(),
    ];
    for &stays in updates.concat().iter() {
        write_update(random, &mut range, stays, rarity);
    }
    for _ in 0..8 * count {
        range.flag(random.one_in(2));
    }
    range.bytes()
}

fn write_vp5_file(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let random = &mut random;
    let size = [0; 2].map(|_| 1 + random.below(6) as usize);
    let is_interlaced = random.one_in(3);
    let file = |packets: &[Vec<u8>]| avi(*b"VP50", (16 * size[1], 16 * size[0]), &[], packets);
    let mut packets = Vec::new();
    for number in 0..1 + random.below(6) {
        let is_key = number == 0 || random.one_in(5);
        // So many bytes that none are missing.
        let mut count = 20;
        loop {
            packets.push(write_vp5(
                random,
                is_key.then_some(size),
                is_interlaced,
                count,
            ));
            LARGEST.set(0);
            let mut decoder = super::Decoder::new(Container::Vp5, 1);
            let mut output = Output::default();
            let is_whole = packets
                .iter()
                .all(|packet| decoder.decode(packet, None, &mut output).is_ok());
            // No sum may need more than 16 bits, as above.
            if is_whole && LARGEST.get() < 12_000 {
                break;
            }
            packets.pop();
            if !is_whole {
                count += count / 2;
            }
        }
    }
    file(&packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vp5_matches_ffmpeg() {
    for_each_seed("vp5.avi", |seed, path| {
        let file = write_vp5_file(seed);
        fs::write(path, &file).unwrap();
        (
            decode_avi(Codec::Vp5, &file),
            ffmpeg(path, &["-cpuflags", "0", "-flags", "+unaligned"]),
        )
    });
}
