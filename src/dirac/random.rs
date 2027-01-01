//! Writes videos with random contents. What the arithmetic coder gives is made up while the decoder
//! asks for it, so a mistake in the decoder shows up as a difference to FFmpeg.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;

use super::header::Sequence;
use super::motion::Motion;
use super::numbers::{Bits, place};
use super::residue::{Kind, Layout, Options, coefficient_counts, read_band, test_bands};
use crate::random::{BitWriter, Random, decode, ffmpeg, for_each_seed};
use crate::{Codec, FieldOrder};

thread_local! {
    /// What the next coders are like, and what the ones before have written.
    static MAKERS: RefCell<(VecDeque<Maker>, Vec<Vec<u8>>)> = RefCell::default();
}

/// Makes up data for the arithmetic coder, and writes it at the same time.
pub(super) struct Maker {
    random: Random,
    /// Which coder this is.
    number: usize,
    /// One flag in so many starts a number other than 0.
    rarity: u32,
    /// How often numbers go on at most.
    most: u32,
    /// How often this one did.
    length: u32,
    /// What is written already, and the 16 bits after it.
    bits: Vec<bool>,
    low: u32,
}

impl Maker {
    fn new(random: &mut Random, rarity: u32, most: u32) -> Maker {
        Maker {
            random: Random::new(random.below(u32::MAX).into()),
            number: 0,
            rarity,
            most,
            length: 0,
            bits: Vec::new(),
            low: 0,
        }
    }

    /// For a new coder.
    pub fn next() -> Option<Maker> {
        MAKERS.with_borrow_mut(|(makers, written)| {
            let mut maker = makers.pop_front()?;
            maker.number = written.len();
            written.push(Vec::new());
            Some(maker)
        })
    }

    /// Chooses a flag, and gives the state that leads to it.
    pub fn low(&mut self, place: usize, range: u32, chance: u16) -> u32 {
        let goes_on = matches!(place, place::AFTER_ZERO..place::DATA | place::QUANT);
        let bit = if goes_on {
            let most = if place == place::QUANT { 1 } else { self.most };
            let is_last = self.length >= most || self.random.one_in(2);
            self.length = if is_last { 0 } else { self.length + 1 };
            is_last
        } else if place < place::AFTER_ZERO && self.rarity > 1 {
            let goes_on = self.random.one_in(self.rarity);
            self.length = u32::from(goes_on);
            !goes_on
        } else {
            self.random.one_in(2)
        };
        let zeros = (range * u32::from(chance)) >> 16;
        if bit { zeros << 16 } else { 0 }
    }

    pub fn write(&mut self, bit: bool, zeros: u32, shift: u32) {
        if bit {
            self.low += zeros;
        }
        if self.low > 0xffff {
            self.low &= 0xffff;
            let last = self.bits.iter().rposition(|bit| !bit).unwrap();
            self.bits[last] = true;
            self.bits[last + 1..].fill(false);
        }
        for _ in 0..shift {
            self.bits.push(self.low & 0x8000 != 0);
            self.low = self.low << 1 & 0xffff;
        }
    }
}

impl Drop for Maker {
    fn drop(&mut self) {
        for bit in (0..16).rev() {
            self.bits.push(self.low >> bit & 1 != 0);
        }
        let bytes = self.bits.chunks(8).map(|bits| {
            let bit = |at: usize| bits.get(at).is_none_or(|&bit| bit);
            (0..8).fold(0, |byte, at| byte << 1 | u8::from(bit(at)))
        });
        let bytes = bytes.collect();
        MAKERS.with_borrow_mut(|(_, written)| written[self.number] = bytes);
    }
}

/// Does something with coders that make data up, and returns the data.
fn make<T>(makers: impl IntoIterator<Item = Maker>, work: impl FnOnce() -> T) -> (T, Vec<Vec<u8>>) {
    MAKERS.with_borrow_mut(|state| *state = (makers.into_iter().collect(), Vec::new()));
    let result = work();
    let (_, written) = MAKERS.take();
    (result, written)
}

fn number(out: &mut BitWriter, value: u32) {
    let value = value + 1;
    for bit in (0..value.ilog2()).rev() {
        out.put(value >> bit & 1, 2);
    }
    out.flag(true);
}

fn signed(out: &mut BitWriter, value: i32) {
    number(out, value.unsigned_abs());
    if value != 0 {
        out.flag(value < 0);
    }
}

fn number_length(value: u32) -> u32 {
    2 * (value + 1).ilog2() + 1
}

/// A number of up to so many bits, which is often small.
fn coefficient(random: &mut Random, rarity: u32, most: u32) -> i32 {
    if !random.one_in(rarity) {
        return 0;
    }
    let bits = random.below(most + 1);
    random.signed(1 << bits)
}

fn unit(out: &mut Vec<u8>, last: &mut usize, code: u8, data: &[u8]) {
    out.extend(b"BBCD");
    out.push(code);
    let size = 13 + data.len();
    out.extend((size as u32).to_be_bytes());
    out.extend((*last as u32).to_be_bytes());
    out.extend(data);
    *last = size;
}

/// How a whole video is.
struct Look {
    sequence: Sequence,
    /// The upper bits of the code of pictures.
    code: u8,
    kind: Kind,
    /// How large coefficients are.
    rarity: u32,
    most: u32,
    quant: u32,
    has_blocks: bool,
}

impl Look {
    fn new(random: &mut Random, out: &mut Vec<u8>, last: &mut usize, has_fields: bool) -> Look {
        let (code, kind) = match random.below(7) {
            0..4 => (0x08, Kind::Bands),
            4 => (0x48, Kind::Bands),
            5 => (0xc8, Kind::FixedSlices),
            _ => (0xe8, Kind::OwnSlices),
        };
        let version = 2 + u32::from(has_fields);
        let mut bits = BitWriter::default();
        for value in [version, 2, 0, 0, random.below(21)] {
            number(&mut bits, value);
        }
        let chroma = random.below(3);
        // FFmpeg has trouble with planes that are smaller than the largest blocks.
        let width = 2 * (32 + random.below(50));
        let height = 2 * (32 + random.below(30));
        let whole = height << u32::from(has_fields);
        for (value, has_flag) in [(width, true), (whole, false), (chroma, true)] {
            if has_flag {
                bits.flag(true);
            }
            number(&mut bits, value);
        }
        // The fields, the rate, the ratio of pixels and the clean area.
        for most in [2, 11, 7] {
            let value = random.below(most);
            bits.flag(value > 0);
            if value > 0 {
                number(&mut bits, value);
            }
        }
        bits.flag(false);
        bits.flag(true);
        number(&mut bits, 1 + random.below(4));
        let color = random.below(5);
        bits.flag(true);
        number(&mut bits, color);
        if color == 0 {
            (0..3).for_each(|_| bits.flag(false));
        }
        number(&mut bits, has_fields.into());
        unit(out, last, 0, &bits.bytes);
        // More coefficients of a picture are 0 if there are larger ones.
        let most = random.below(7);
        Look {
            sequence: Sequence::read(&bits.bytes).unwrap(),
            code,
            kind,
            rarity: pick(random, &[1, 2, 5, 20, 200]),
            most,
            // With more than 16 bits, samples would overflow in FFmpeg.
            quant: 4 * (8 - most),
            has_blocks: random.one_in(2),
        }
    }

    /// Writes a picture behind the head of its unit. `sources` are the pictures to predict from.
    fn picture(
        &self,
        random: &mut Random,
        number_: u32,
        sources: &[u32],
        retired: Option<u32>,
    ) -> Option<Vec<u8>> {
        let mut out = BitWriter::default();
        out.put(number_, 32);
        for &source in sources {
            signed(&mut out, source.wrapping_sub(number_) as i32);
        }
        if let Some(retired) = retired {
            signed(&mut out, retired.wrapping_sub(number_) as i32);
        }
        let size = self.sequence.size(0);
        if !sources.is_empty() {
            out.align();
            self.motion(random, &mut out, sources.len())?;
        }
        out.align();
        if !sources.is_empty() {
            // FFmpeg adds something old if there are no coefficients.
            out.flag(false);
        }
        let layout = self.layout(random, &mut out);
        let layout = Layout::read(
            &mut Bits::new(&layout),
            self.kind,
            size,
            self.sequence.has_row_wavelets,
        )
        .unwrap();
        out.align();
        let is_intra = sources.is_empty();
        match self.kind {
            Kind::Bands => self.bands(random, &mut out, &layout, is_intra)?,
            _ => self.slices(random, &mut out, &layout),
        }
        out.align();
        Some(out.bytes)
    }

    /// Writes how the coefficients are stored, and also returns that.
    fn layout(&self, random: &mut Random, out: &mut BitWriter) -> Vec<u8> {
        let (width, height) = self.sequence.size(0);
        let mut bits = BitWriter::default();
        // FFmpeg rounds the last filter in another way.
        let filter = random.below(6);
        let chroma = self.sequence.size(1);
        // FFmpeg needs at least three pairs for the third filter.
        let most = if filter == 2 {
            (chroma.0 / 3).ilog2()
        } else {
            5
        };
        let depth = 1 + random.below(most.min(5));
        let mut both = |work: &mut dyn FnMut(&mut BitWriter)| {
            work(&mut bits);
            work(out);
        };
        both(&mut |bits| {
            number(bits, filter);
            number(bits, depth);
            if self.sequence.has_row_wavelets {
                bits.put(0, 2);
            }
        });
        if self.kind == Kind::Bands {
            both(&mut |bits| bits.flag(self.has_blocks));
            if self.has_blocks {
                for level in 0..=depth {
                    let most = |size: usize| (size as u32 >> (depth - level)).min(6);
                    for most in [most(width), most(height)] {
                        let count = 1 + random.below(most);
                        both(&mut |bits| number(bits, count));
                    }
                }
                let has_changes = random.below(2);
                both(&mut |bits| number(bits, has_changes));
            }
            return bits.bytes;
        }
        let count = [width, height].map(|size| 1 + random.below(size as u32 / 8));
        let area = (width + 32) * (height + 32);
        let values = match self.kind {
            Kind::FixedSlices => {
                // All coefficients have at least one bit, and some have more.
                let area = area * 3 / 8;
                let parts = 1 + random.below(20);
                let bytes = area as u32 / (count[0] * count[1]) * (2 + random.below(4)) + 20;
                [bytes * parts + random.below(parts), parts]
            }
            _ => [random.below(3), 1 + random.below(9) + area as u32 / 600],
        };
        both(&mut |bits| {
            count
                .iter()
                .chain(&values)
                .for_each(|&value| number(bits, value))
        });
        let has_matrix = depth > 4 || random.one_in(3);
        both(&mut |bits| bits.flag(has_matrix));
        for _ in 0..if has_matrix { 3 * depth + 1 } else { 0 } {
            let value = random.below(12);
            both(&mut |bits| number(bits, value));
        }
        bits.bytes
    }

    fn bands(
        &self,
        random: &mut Random,
        out: &mut BitWriter,
        layout: &Layout,
        is_intra: bool,
    ) -> Option<()> {
        let options = Options {
            is_intra,
            has_coder: self.code == 0x08,
            has_expected: is_intra,
            lacks_changes: false,
        };
        for plane in 0..3 {
            let mut to = test_bands(self.sequence.size(plane), layout);
            for (place, parts, has_changes) in coefficient_counts(&to, layout) {
                out.align();
                if random.one_in(8) {
                    number(out, 0);
                    continue;
                }
                let quant = random.below(self.quant + 1);
                let data = if options.has_coder {
                    let maker = Maker::new(random, self.rarity, self.most);
                    let (is_fine, mut data) = make([maker], || {
                        read_band(&mut to, place, (quant, &[]), layout, options)
                    });
                    // FFmpeg only has room for 16 bits.
                    if !is_fine || to.samples.iter().any(|sample| sample.abs() > 3000) {
                        return None;
                    }
                    data.swap_remove(0)
                } else {
                    let mut bits = BitWriter::default();
                    let is_one = parts.len() == 1;
                    let mut own = quant as i32;
                    for count in parts {
                        if !is_one {
                            let is_empty = random.one_in(4);
                            bits.flag(is_empty);
                            if is_empty {
                                continue;
                            }
                        }
                        if has_changes {
                            let change = random.signed(3).clamp(-own, self.quant as i32 - own);
                            own += change;
                            signed(&mut bits, change);
                        }
                        for _ in 0..count {
                            signed(&mut bits, coefficient(random, self.rarity, self.most));
                        }
                    }
                    bits.align();
                    // FFmpeg takes the end of the data for a mistake.
                    bits.put(0xff, 8);
                    bits.bytes
                };
                number(out, data.len() as u32);
                number(out, quant);
                out.align();
                data.into_iter().for_each(|byte| out.put(byte.into(), 8));
            }
        }
        Some(())
    }

    fn slices(&self, random: &mut Random, out: &mut BitWriter, layout: &Layout) {
        let planes = [0, 1, 2].map(|plane| test_bands(self.sequence.size(plane), layout));
        let (slices, size) = layout.slices();
        for (number_, slice) in (0..slices.0 * slices.1).enumerate() {
            let counts = [0, 1, 2].map(|plane| planes[plane].count_in_slice(slice, slices));
            let quant = random.below(self.quant + 1);
            match size {
                Err((bytes, parts)) => {
                    let number_ = number_ as u64;
                    let bytes = (number_ + 1) * bytes / parts - number_ * bytes / parts;
                    let all = 8 * bytes as u32;
                    let size_bits = all.ilog2() + 1;
                    let mut left = all - 7 - size_bits;
                    let counts = counts.map(|count| count as u32);
                    let mut values = |count: u32, mut reserved: u32| {
                        let mut bits = BitWriter::default();
                        for _ in 0..count {
                            reserved -= 1;
                            let value = coefficient(random, self.rarity, self.most);
                            let length = number_length(value.unsigned_abs()) + 1;
                            let value = if left >= length + reserved { value } else { 0 };
                            let before = bits.len();
                            signed(&mut bits, value);
                            left -= (bits.len() - before) as u32;
                        }
                        bits
                    };
                    let chroma = counts[1] + counts[2];
                    let luma = values(counts[0], counts[0] + chroma);
                    let chroma = values(chroma, chroma);
                    out.put(quant, 7);
                    out.put(luma.len() as u32, size_bits);
                    copy(out, &luma);
                    copy(out, &chroma);
                    (0..left).for_each(|_| out.flag(random.one_in(2)));
                }
                Ok((before, factor)) => {
                    (0..before).for_each(|_| out.put(random.below(256), 8));
                    out.put(quant, 8);
                    for count in counts {
                        let mut bits = BitWriter::default();
                        for _ in 0..count {
                            let most = 255 * 8 * factor - 2 * count - 64;
                            let value = coefficient(random, self.rarity, self.most);
                            let value = if bits.len() < most { value } else { 0 };
                            signed(&mut bits, value);
                        }
                        while bits.len() % (8 * factor) != 0 {
                            bits.flag(true);
                        }
                        let size = bits.bytes.len() / factor;
                        out.put(size as u32, 8);
                        bits.bytes
                            .into_iter()
                            .for_each(|byte| out.put(byte.into(), 8));
                    }
                }
            }
        }
    }

    fn motion(&self, random: &mut Random, out: &mut BitWriter, sources: usize) -> Option<()> {
        let size = self.sequence.size(0);
        let chroma = self.sequence.chroma.shifts(1);
        let mut head = BitWriter::default();
        let index = random.below(5);
        number(&mut head, index);
        if index == 0 {
            let sides = [chroma.0, chroma.1].map(|shift| {
                let shared = (random.below(4) * 2) << shift;
                let step = (2 << shift) * (1 + random.below(8 >> shift)).max(shared);
                (step + shared, step)
            });
            let sides = sides.map(|(size, step)| (size.min(32), step.min(32)));
            for value in [sides[0].0, sides[1].0, sides[0].1, sides[1].1] {
                number(&mut head, value);
            }
        }
        // FFmpeg mixes up the samples of smaller parts in small pictures.
        number(&mut head, random.below(2));
        let has_global = random.one_in(4);
        head.flag(has_global);
        for _ in 0..if has_global { sources } else { 0 } {
            let parts = [(2, 40), (4, 200), (2, 3)];
            for (number_, (count, most)) in parts.into_iter().enumerate() {
                let has_part = random.one_in(2);
                head.flag(has_part);
                if has_part {
                    if number_ > 0 {
                        number(&mut head, random.below(9));
                    }
                    (0..count).for_each(|_| signed(&mut head, random.signed(most)));
                }
            }
        }
        number(&mut head, 0);
        // FFmpeg applies other weights twice to most samples.
        head.flag(false);
        let header = head.bytes.clone();
        let (splits, kinds) = ((1, 1), (1, 0));
        let others = [(1, 1 + random.below(5)), (1, 1 + random.below(6))];
        let vectors = std::iter::repeat_n(others[0], 2 * sources);
        let colors = std::iter::repeat_n(others[1], 3);
        let makers = [splits, kinds].into_iter().chain(vectors).chain(colors);
        let makers = makers.map(|(rarity, most)| Maker::new(random, rarity, most));
        let makers: Vec<_> = makers.collect();
        let (motion, data) = make(makers, || {
            Motion::read(&mut Bits::new(&header), sources, size, chroma)
        });
        // In FFmpeg, blocks far outside get into the next row.
        let (motion, _) = motion.ok()?;
        if motion.width() > size.0 + 32 {
            return None;
        }
        copy(out, &head);
        for data in data {
            out.align();
            number(out, data.len() as u32);
            out.align();
            data.into_iter().for_each(|byte| out.put(byte.into(), 8));
        }
        Some(())
    }
}

fn copy(out: &mut BitWriter, from: &BitWriter) {
    for at in 0..from.len() {
        out.flag(from.bytes[at / 8] >> (7 - at % 8) & 1 != 0);
    }
}

fn pick<T: Copy>(random: &mut Random, all: &[T]) -> T {
    all[random.below(all.len() as u32) as usize]
}

/// With `has_fields`, each picture is every second row of a frame, and the version is newer.
fn write_stream(random: &mut Random, has_fields: bool) -> Vec<u8> {
    let (mut out, mut last) = (Vec::new(), 0);
    let look = Look::new(random, &mut out, &mut last, has_fields);
    // FFmpeg does not know the code of all other kinds of pictures.
    let can_predict = look.sequence.bits == 8 && look.code == 0x08;
    let can_be_reference = look.kind != Kind::OwnSlices;
    let mut next = 2 * random.below(500);
    let mut references: Vec<u32> = Vec::new();
    for _ in 0..1 + random.below(3) {
        // One picture goes ahead of some others that are shown before it.
        let ahead = if can_predict && !references.is_empty() {
            random.below(4)
        } else {
            0
        };
        let numbers = std::iter::once(next + ahead).chain(next..next + ahead);
        for (index, number) in numbers.enumerate() {
            let count = match references.is_empty() || !can_predict || random.one_in(6) {
                true => 0,
                false => 1 + random.below(2),
            };
            let sources: Vec<_> = (0..count).map(|_| pick(random, &references)).collect();
            let is_reference = can_be_reference && (index == 0 || random.one_in(4));
            let mut retired = None;
            if is_reference {
                retired = Some(match references.len() > 2 {
                    true => references[0],
                    false => number,
                });
            }
            let data = loop {
                if let Some(data) = look.picture(random, number, &sources, retired) {
                    break data;
                }
            };
            if is_reference {
                references.retain(|&old| Some(old) != retired);
                references.push(number);
            }
            let kind = if is_reference { 0xc } else { 0 };
            unit(&mut out, &mut last, look.code | kind | count as u8, &data);
        }
        next += ahead + 1;
    }
    unit(&mut out, &mut last, 0x10, &[]);
    out
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dirac_matches_ffmpeg() {
    for_each_seed("drc", |seed, path| {
        let stream = write_stream(&mut Random::new(seed), false);
        fs::write(path, &stream).unwrap();
        let expected = ffmpeg(path, &["-cpuflags", "0"]);
        (decode(Codec::Dirac, &stream), expected)
    });
}

#[test]
fn fields_become_frames() {
    for seed in 0..40 {
        let [pictures, frames] = [false, true].map(|has_fields| {
            let stream = write_stream(&mut Random::new(seed), has_fields);
            decode(Codec::Dirac, &stream)
        });
        assert_eq!(frames.len(), pictures.len().div_ceil(2), "seed {seed}");
        let (pairs, _) = pictures.as_chunks::<2>();
        for (frame, fields) in frames.iter().zip(pairs) {
            let is_swapped = frame.info.interlaced == Some(FieldOrder::BottomFirst);
            for plane in 0..3 {
                for parity in 0..2 {
                    let field = &fields[parity ^ usize::from(is_swapped)];
                    if frame.bit_depth(plane) > 8 {
                        let rows = frame.rows_16(plane).unwrap().skip(parity).step_by(2);
                        assert!(rows.eq(field.rows_16(plane).unwrap()));
                    } else {
                        let rows = frame.rows(plane).unwrap().skip(parity).step_by(2);
                        assert!(rows.eq(field.rows(plane).unwrap()));
                    }
                }
            }
        }
    }
}
