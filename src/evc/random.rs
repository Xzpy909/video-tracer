//! Writes streams with random contents.
//!
//! The headers are written here. For the blocks, the decoder itself asks for each bit that it
//! would read, gets a random one, and an arithmetic encoder writes it down. So all streams are
//! valid, and everything that the decoder knows is used.

use super::arithmetic::{self as models, adapt};
use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, decode, for_each_seed};
use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

thread_local! {
    /// What the blocks of the next picture are written with.
    static CODER: RefCell<Option<Box<Coder>>> = const { RefCell::new(None) };
}

/// Lets the decoder ask for bits.
pub fn hand_over(decoder: &mut Arithmetic) {
    decoder.writer = CODER.take();
}

pub fn take_back(decoder: &mut Arithmetic) {
    CODER.set(decoder.writer.take());
}

/// Makes up bits, and writes them with the same models that the decoder has.
pub struct Coder {
    random: Random,
    /// How often bits are 1, in units of 1/256.
    chances: [u32; models::COUNT],
    models: [u16; models::COUNT],
    bits: BitWriter,
    /// The bits that can still change, and how large the range is.
    low: u32,
    range: u32,
}

impl Coder {
    fn new(mut random: Random, bits: BitWriter, is_noisy: bool) -> Coder {
        let mut chances = [0; models::COUNT].map(|_: u32| 30 + random.below(190));
        chances[models::SPLIT] = 80 + random.below(140);
        chances[models::SKIP] = 20 + random.below(100);
        chances[models::INTRA] = 10 + random.below(100);
        chances[models::DIFFERENCE] = 30 + random.below(150);
        chances[models::QUANTIZER] = random.below(150);
        for plane in 0..2 {
            let level = models::LEVEL + 2 * plane;
            chances[level] = random.below(150);
            chances[level + 1] = random.below(if is_noisy { 240 } else { 100 });
            if !is_noisy {
                chances[models::LAST + plane] = 100 + random.below(150);
            }
        }
        Coder {
            random,
            chances,
            models: [256 << 1; models::COUNT],
            bits,
            low: 0,
            range: 1 << 14,
        }
    }

    pub fn bit(&mut self, model: usize) -> bool {
        let bit = self.random.below(256) < self.chances[model];
        self.put(model, bit)
    }

    pub fn even_bit(&mut self) -> bool {
        let bit = self.random.one_in(2);
        self.range >>= 1;
        if bit {
            self.low += self.range;
        }
        self.range <<= 1;
        self.shift();
        bit
    }

    /// Writes a certain bit.
    pub fn put(&mut self, model: usize, bit: bool) -> bool {
        let model = &mut self.models[model];
        let rare = ((u32::from(*model >> 1) * self.range) >> 9).max(437);
        self.range -= rare;
        if u16::from(bit) != *model & 1 {
            self.low += self.range;
            self.range = rare;
        }
        *model = adapt(*model, bit.into());
        while self.range < 1 << 13 {
            self.range <<= 1;
            self.shift();
        }
        bit
    }

    /// Writes the highest of the bits that can change.
    fn shift(&mut self) {
        if self.low >> 14 != 0 {
            // One more in front of them.
            let mut unit = 1 << ((8 - self.bits.len() % 8) % 8);
            for byte in self.bits.bytes.iter_mut().rev() {
                let is_over;
                (*byte, is_over) = byte.overflowing_add(unit);
                unit = is_over.into();
            }
        }
        self.bits.put(self.low >> 13 & 1, 1);
        self.low = (self.low & 0x1fff) << 1;
    }

    /// Writes that the picture ends here.
    pub fn end(&mut self) {
        self.low += self.range - 1;
        (0..14).for_each(|_| self.shift());
        self.bits.align();
    }
}

struct Writer {
    random: Random,
    decoder: Decoder,
    stream: Vec<u8>,
    bits: u32,
    group: u32,
    has_b_pictures: bool,
    is_noisy: bool,
    /// Blocks can have quantizers of their own.
    has_changes: bool,
}

/// Writes an exponential Golomb code.
fn write_number(bits: &mut BitWriter, number: u32) {
    bits.put(number + 1, 2 * (number + 1).ilog2() + 1);
}

fn write_signed(bits: &mut BitWriter, number: i32) {
    let sign = u32::from(number > 0);
    write_number(bits, 2 * number.unsigned_abs() - sign);
}

fn start(kind: u32, layer: u32) -> BitWriter {
    let mut bits = BitWriter::default();
    bits.put(kind + 1, 7);
    bits.put(layer, 3);
    bits.put(0, 6);
    bits
}

impl Writer {
    /// Adds a unit, and lets the decoder read it.
    fn push(&mut self, mut bits: BitWriter) {
        bits.align();
        self.add(&bits.bytes);
        let unit = [&(bits.bytes.len() as u32).to_be_bytes()[..], &bits.bytes].concat();
        self.decoder
            .decode(&unit, None, &mut Output::default())
            .unwrap();
    }

    fn add(&mut self, unit: &[u8]) {
        self.stream.extend((unit.len() as u32).to_be_bytes());
        self.stream.extend(unit);
    }

    fn sequence(&mut self, width: u32, height: u32) {
        let mut bits = start(SEQUENCE, 0);
        let random = &mut self.random;
        write_number(&mut bits, 0);
        bits.put(0, 8);
        bits.put(120, 8);
        bits.put(0, 32);
        bits.put(0, 32);
        write_number(&mut bits, 1);
        write_number(&mut bits, width);
        write_number(&mut bits, height);
        write_number(&mut bits, self.bits - 8);
        write_number(&mut bits, self.bits - 8);
        bits.put(0, 13);
        write_number(&mut bits, self.group);
        if self.group == 0 {
            write_number(&mut bits, random.below(3));
        }
        write_number(&mut bits, 1 + random.below(5));
        let is_cropped = random.one_in(3);
        bits.flag(is_cropped);
        if is_cropped {
            // The program of xevd ignores what is hidden on the left and at the top.
            for most in [1, 4, 1, 4] {
                write_number(&mut bits, random.below(most));
            }
        }
        let has_table = random.one_in(3);
        bits.flag(has_table);
        if has_table {
            let is_same = random.one_in(2);
            bits.flag(is_same);
            bits.flag(true);
            for _ in 0..if is_same { 1 } else { 2 } {
                let count = 1 + random.below(3);
                write_number(&mut bits, count - 1);
                for number in 0..count {
                    bits.put(random.below(12), 6);
                    // xevd reads outside of a table if quantizers for chroma get too large.
                    let less = if number == 0 { 6 } else { 0 };
                    write_signed(&mut bits, -((less + random.below(4)) as i32));
                }
            }
        }
        bits.flag(false);
        self.push(bits);
    }

    /// Writes what the next pictures have in common. xevd only knows one of these at a time.
    fn settings(&mut self) {
        let mut bits = start(PICTURES, 0);
        (0..5).for_each(|_| write_number(&mut bits, 0));
        bits.put(0b01, 2);
        write_number(&mut bits, 0);
        bits.put(0, 3);
        bits.flag(self.random.one_in(3));
        self.has_changes = !self.random.one_in(3);
        bits.flag(self.has_changes);
        if self.has_changes {
            write_number(&mut bits, 0);
        }
        self.push(bits);
    }

    /// Writes a picture that is in a layer of its group.
    fn picture(&mut self, kind: u32, layer: u32) {
        if kind == KEY_PICTURE || self.random.one_in(4) {
            self.settings();
        }
        let mut last = Ok(());
        for _ in 0..100 {
            let bits = self.header(kind, layer);
            let start = bits.bytes.clone();
            let coder = Coder::new(self.random.clone(), bits, self.is_noisy);
            CODER.set(Some(Box::new(coder)));
            let mut decoder = self.decoder.clone();
            let unit = [&(start.len() as u32).to_be_bytes()[..], &start].concat();
            let result = decoder.decode(&unit, None, &mut Output::default());
            let coder = CODER.take().unwrap();
            self.random = coder.random;
            // Some pictures have no others to be predicted from.
            if result.is_ok() {
                self.decoder = decoder;
                return self.add(&coder.bits.bytes);
            }
            last = result;
        }
        panic!("no picture that could be decoded: {last:?}");
    }

    fn header(&mut self, kind: u32, layer: u32) -> BitWriter {
        let random = &mut self.random;
        let is_intra = kind == KEY_PICTURE || random.one_in(8);
        let choice = match (is_intra, self.has_b_pictures && !random.one_in(4)) {
            (true, _) => 2,
            (_, true) => 0,
            _ => 1,
        };
        let mut bits = start(kind, layer);
        write_number(&mut bits, 0);
        write_number(&mut bits, choice);
        if kind == KEY_PICTURE {
            bits.flag(false);
        }
        if choice != 2 {
            bits.flag(false);
        }
        let most = if self.is_noisy { 52 } else { 36 };
        let quantizer = random.below(most);
        // The filter of xevd reads outside of its table if a quantizer for chroma is negative.
        let is_low = self.bits > 8 && (quantizer < 26 || self.has_changes);
        bits.flag(!is_low && !random.one_in(5));
        bits.put(quantizer, 6);
        write_signed(&mut bits, random.signed(8));
        write_signed(&mut bits, random.signed(8));
        bits.align();
        bits
    }
}

fn write(seed: u64, bits: u32) -> Vec<u8> {
    let mut random = Random::new(seed);
    let width = 16 + 8 * random.below(24);
    let height = 16 + 8 * random.below(20);
    let mut writer = Writer {
        decoder: Decoder::new(),
        stream: Vec::new(),
        bits,
        group: random.below(4),
        has_b_pictures: !random.one_in(4),
        is_noisy: random.one_in(3),
        has_changes: false,
        random,
    };
    writer.sequence(width, height);
    let count = 6 + writer.random.below(4);
    let mut last_key = 0;
    for number in 0..count {
        // xevd shows two key pictures in the wrong order if there is nothing between them.
        if number == 0 || (number > last_key + 1 && writer.random.one_in(8)) {
            writer.picture(KEY_PICTURE, 0);
            last_key = number;
            continue;
        }
        let group = writer.group;
        if group == 0 {
            writer.picture(0, 0);
            continue;
        }
        writer.picture(0, 0);
        for layer in 1..=group {
            for _ in 0..1 << (layer - 1) {
                writer.picture(0, layer);
            }
        }
    }
    writer.stream
}

/// Decodes a file with the program that an environment variable names.
fn reference(program: &str, path: &Path, bits: u32) -> Vec<u8> {
    let target = path.with_extension("yuv");
    // With 10 bits it stores all numbers as they are.
    let output = Command::new(program)
        .args(["-v", "0", "--output-bit-depth", "10", "-i"])
        .arg(path)
        .arg("-o")
        .arg(&target)
        .output()
        .expect("xevd should work");
    assert!(output.status.success(), "{output:?}");
    let samples = std::fs::read(&target).unwrap();
    std::fs::remove_file(target).unwrap();
    match bits {
        8 => samples.chunks(2).map(|sample| sample[0]).collect(),
        _ => samples,
    }
}

fn compare(extension: &str, bits: u32) {
    // It is no part of common systems.
    let Ok(program) = std::env::var("TRACER_XEVD") else {
        return println!("TRACER_XEVD does not name a program to compare with");
    };
    for_each_seed(extension, |seed, path| {
        let stream = write(seed, bits);
        std::fs::write(path, &stream).unwrap();
        let frames = decode(Codec::Evc, &stream);
        (frames, reference(&program, path, bits))
    });
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_matches_xevd() {
    compare("evc", 8);
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_with_10_bits_matches_xevd() {
    compare("10bit.evc", 10);
}
