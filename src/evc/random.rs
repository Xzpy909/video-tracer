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
use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;

thread_local! {
    /// What the blocks of the next picture are written with.
    static CODER: RefCell<Option<Box<Coder>>> = const { RefCell::new(None) };
}

/// Lets the decoder ask for bits.
pub fn hand_over(decoder: &mut Arithmetic) {
    decoder.writer = CODER.take();
    decoder.share_models();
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
    /// Bits that come before the random ones.
    forced: VecDeque<bool>,
    /// The size of the stream at the end of each tile.
    ends: Vec<usize>,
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
            forced: VecDeque::new(),
            ends: Vec::new(),
            low: 0,
            range: 1 << 14,
        }
    }

    /// Starts a tile with the models of the decoder.
    pub fn start(&mut self, models: &[u16; models::COUNT]) {
        self.models = *models;
        self.low = 0;
        self.range = 1 << 14;
    }

    pub fn bit(&mut self, model: usize) -> bool {
        let forced = self.forced.pop_front();
        let bit = forced.unwrap_or_else(|| self.random.below(256) < self.chances[model]);
        self.put(model, bit)
    }

    /// Writes as many bits that are 1 as are possible, and a 0.
    pub fn count_even_bits(&mut self, most: usize) -> usize {
        let count = self.random.below(most as u32 + 1) as usize;
        self.forced.extend((0..=count).map(|number| number < count));
        for _ in 0..=count {
            self.even_bit();
        }
        count
    }

    /// Makes the next bits a number below 4, which are 1 up to the last one.
    pub fn offer_small_number(&mut self) {
        let number = self.random.below(4);
        self.forced.extend((0..=number).map(|bit| bit < number));
    }

    /// Makes the next bit 0.
    pub fn refuse(&mut self) {
        self.forced.push_back(false);
    }

    /// Tries a few vectors for a copy from the same picture.
    pub fn offer_copy(&mut self, is_possible: impl Fn(i16, i16) -> bool) {
        let mut vector = None;
        if !self.random.one_in(3) {
            for _ in 0..20 {
                let (x, y) = (self.random.signed(64), self.random.signed(64));
                let (x, y) = (x as i16, y as i16);
                if is_possible(x, y) {
                    vector = Some([x, y]);
                    break;
                }
            }
        }
        self.forced.push_back(vector.is_some());
        for value in vector.into_iter().flatten() {
            if value == 0 {
                self.forced.push_back(true);
                continue;
            }
            let size = value.unsigned_abs() + 1;
            let length = size.ilog2();
            self.forced.push_back(false);
            self.forced
                .extend((1..=length).map(|number| number == length));
            self.forced
                .extend((0..length).rev().map(|at| size >> at & 1 != 0));
            self.forced.push_back(value < 0);
        }
    }

    pub fn even_bit(&mut self) -> bool {
        let forced = self.forced.pop_front();
        let bit = forced.unwrap_or_else(|| self.random.one_in(2));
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
        self.ends.push(self.bits.bytes.len());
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
    main: Option<Main>,
    /// Where the sizes of the tiles of a picture are in bits.
    sizes_at: usize,
}

/// What is only needed for streams with the Main profile.
#[derive(Default)]
struct Main {
    /// The time as the pictures are written.
    now: Moment,
    /// The number of the last change of the range.
    last_range: u32,
    grid: [u32; 2],
    /// Whether a picture can name each of its tiles. xevd needs the same for all pictures.
    has_any_order: bool,
}

/// How many bits the sizes of tiles have here.
const SIZE_LENGTH: u32 = 32;
/// The same for their numbers.
const NUMBER_LENGTH: u32 = 10;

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
        bits.put(self.main.is_some().into(), 8);
        bits.put(120, 8);
        bits.put(0, 32);
        bits.put(0, 32);
        write_number(&mut bits, 1);
        write_number(&mut bits, width);
        write_number(&mut bits, height);
        write_number(&mut bits, self.bits - 8);
        write_number(&mut bits, self.bits - 8);
        let (needs_groups, has_lists, has_range) = match self.main {
            Some(_) => write_tools(&mut bits, random, self.bits),
            None => {
                bits.put(0, 13);
                (true, false, false)
            }
        };
        if needs_groups {
            write_number(&mut bits, self.group);
            if self.group == 0 {
                write_number(&mut bits, random.below(3));
            }
        }
        if has_lists {
            write_number(&mut bits, 15);
            bits.put(0, 2);
            for _ in 0..2 {
                // xevd does not choose the first list if it is the only one.
                let count = if random.one_in(2) {
                    0
                } else {
                    2 + random.below(3)
                };
                write_number(&mut bits, count);
                for _ in 0..count {
                    let list = (0..1 + random.below(3)).map(|_| random.signed(5));
                    let list: Vec<_> = list.collect();
                    write_list(&mut bits, &list);
                }
            }
        } else {
            write_number(&mut bits, 1 + random.below(5));
        }
        // xevd forgets to hide anything if it changes the range.
        let is_cropped = !has_range && random.one_in(3);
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

    fn tools(&self) -> Arc<Tools> {
        Arc::clone(self.decoder.sequences[&0].tools.as_ref().unwrap())
    }

    /// Writes what the next pictures have in common.
    fn main_settings(&mut self) {
        let tools = self.tools();
        let (width, height) = {
            let sequence = &self.decoder.sequences[&0];
            (sequence.width, sequence.height)
        };
        let has_range = tools.has_range && !self.random.one_in(4);
        if has_range {
            self.range();
        }
        let random = &mut self.random;
        let main = self.main.as_mut().unwrap();
        let mut bits = start(PICTURES, 0);
        write_number(&mut bits, 0);
        write_number(&mut bits, 0);
        (0..2).for_each(|_| write_number(&mut bits, random.below(3)));
        write_number(&mut bits, 0);
        bits.flag(random.one_in(2));
        let most = [width, height].map(|size| size.div_ceil(1 << tools.tree_log) as u32);
        // After tiles, xevd does not go back to a single one.
        let has_tiles = match main.grid {
            [0, 0] => random.one_in(2),
            grid => grid != [1; 2],
        };
        main.grid = [1; 2];
        while has_tiles && most != [1; 2] && main.grid == [1; 2] {
            main.grid = most.map(|most| 1 + random.below(most.min(4)));
        }
        let count = main.grid[0] * main.grid[1];
        bits.flag(count == 1);
        if count > 1 {
            for count in main.grid {
                write_number(&mut bits, count - 1);
            }
            let is_even = random.one_in(2);
            bits.flag(is_even);
            if !is_even {
                for (count, most) in main.grid.into_iter().zip(most) {
                    let mut rest = most;
                    for number in 1..count {
                        let size = 1 + random.below(rest - (count - number));
                        write_number(&mut bits, size - 1);
                        rest -= size;
                    }
                }
            }
            bits.flag(random.one_in(2));
            write_number(&mut bits, SIZE_LENGTH - 1);
        }
        write_number(&mut bits, NUMBER_LENGTH - 1);
        // xevd uses the numbers of tiles as their places.
        bits.flag(false);
        bits.flag(has_range);
        if has_range {
            bits.put(main.last_range, 5);
        }
        bits.flag(main.has_any_order);
        bits.flag(random.one_in(3));
        self.has_changes = !random.one_in(3);
        bits.flag(self.has_changes);
        if self.has_changes {
            write_number(&mut bits, random.below(4));
        }
        self.push(bits);
    }

    /// Writes how the range changes, each time with a new number, because xevd keeps the first
    /// one otherwise.
    fn range(&mut self) {
        let random = &mut self.random;
        let main = self.main.as_mut().unwrap();
        main.last_range += 1;
        let mut bits = start(PARAMETERS, 0);
        bits.put(main.last_range, 5);
        bits.put(1, 3);
        bits.put(0x49, 8);
        let count = 1 + random.below(6);
        write_number(&mut bits, count - 1);
        let is_even = random.one_in(2);
        bits.flag(is_even);
        let most = if self.bits == 8 { 255 } else { 1023 };
        bits.put(1 + random.below(most / 4), 10);
        for _ in 0..if is_even { 1 } else { count } {
            bits.put(1 + random.below(most / count), 10);
        }
        (0..count).for_each(|_| bits.put(300 + random.below(800), 13));
        (0..2).for_each(|_| bits.put(300 + random.below(800), 13));
        let quantizer = if random.one_in(4) {
            58
        } else {
            random.below(58)
        };
        write_number(&mut bits, quantizer);
        bits.flag(false);
        self.push(bits);
    }

    /// Writes filters that pictures can use.
    fn filters(&mut self) {
        loop {
            let bits = self.make_filters();
            let unit = [&(bits.bytes.len() as u32).to_be_bytes()[..], &bits.bytes].concat();
            // Numbers can be too large.
            let mut decoder = self.decoder.clone();
            if decoder.decode(&unit, None, &mut Output::default()).is_ok() {
                return self.push(bits);
            }
        }
    }

    fn make_filters(&mut self) -> BitWriter {
        let random = &mut self.random;
        let mut bits = start(PARAMETERS, 0);
        bits.put(random.below(32), 5);
        bits.put(0, 3);
        let has_chroma = !random.one_in(3);
        bits.flag(true);
        bits.flag(has_chroma);
        let count = match random.below(4) {
            0 => 1,
            1 => 25,
            _ => 1 + random.below(25),
        };
        write_number(&mut bits, count - 1);
        let is_large = random.one_in(2);
        bits.flag(is_large);
        if count > 1 {
            let size = (count - 1).ilog2() + 1;
            (0..25).for_each(|_| bits.put(random.below(count), size));
        }
        let uses = random.below(3);
        write_size(&mut bits, uses, 0);
        let mut known = 25 * u32::from(uses == 1);
        if uses == 2 {
            for _ in 0..25 {
                let is_known = random.one_in(2);
                bits.flag(is_known);
                known += u32::from(is_known);
            }
        }
        (0..known).for_each(|_| bits.put(random.below(16), 4));
        let has_empty = random.one_in(2);
        bits.flag(has_empty);
        let adds_last = random.one_in(2);
        if !has_empty && count > 1 {
            bits.flag(adds_last);
        }
        let groups: &[usize] = match is_large {
            true => &[0, 0, 1, 0, 0, 1, 2, 1, 0, 0, 1, 2],
            false => &[0, 0, 1, 0, 0, 1],
        };
        let orders = write_orders(&mut bits, random, if is_large { 3 } else { 2 });
        let mut is_sent = vec![true; count as usize];
        if has_empty {
            for is_sent in &mut is_sent {
                *is_sent = random.one_in(2);
                bits.flag(*is_sent);
            }
        }
        for _ in is_sent.iter().filter(|is_sent| **is_sent) {
            groups
                .iter()
                .for_each(|group| write_value(&mut bits, random, orders[*group]));
        }
        if has_chroma {
            let orders = write_orders(&mut bits, random, 2);
            for group in [0, 0, 1, 0, 0, 1] {
                write_value(&mut bits, random, orders[group]);
            }
        }
        bits.flag(false);
        bits.align();
        bits
    }

    /// Writes what the next pictures have in common. xevd only knows one of these at a time.
    fn settings(&mut self) {
        if self.main.is_some() {
            return self.main_settings();
        }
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
        if self.main.is_some() {
            if self.tools().has_adaptive_filter && self.random.one_in(2) {
                self.filters();
            }
            let main = self.main.as_mut().unwrap();
            if kind == KEY_PICTURE {
                main.now = Moment::default();
            } else {
                main.now.next(layer, self.group).unwrap();
            }
        }
        let mut last = Ok(());
        for _ in 0..100 {
            let bits = match self.main {
                Some(_) => self.main_header(kind, layer),
                None => self.header(kind, layer),
            };
            let start = bits.bytes.clone();
            let coder = Coder::new(self.random.clone(), bits, self.is_noisy);
            CODER.set(Some(Box::new(coder)));
            let mut decoder = self.decoder.clone();
            let unit = [&(start.len() as u32).to_be_bytes()[..], &start].concat();
            let result = decoder.decode(&unit, None, &mut Output::default());
            let coder = CODER.take().unwrap();
            self.random = coder.random;
            // Some pictures have no others to be predicted from.
            if result.is_ok() && !has_far_source(&decoder, self.bits) {
                self.decoder = decoder;
                // Now the sizes of the tiles are known.
                let mut bytes = coder.bits.bytes;
                let ends = &coder.ends;
                for (number, pair) in ends.windows(2).enumerate() {
                    let last = if number == 0 {
                        start.len()
                    } else {
                        ends[number - 1]
                    };
                    let size = (pair[0] - last - 1) as u32;
                    for bit in 0..SIZE_LENGTH {
                        let at = self.sizes_at + (number as u32 * SIZE_LENGTH + bit) as usize;
                        let value = (size >> (SIZE_LENGTH - 1 - bit) & 1) as u8;
                        bytes[at / 8] |= value << (7 - at % 8);
                    }
                }
                return self.add(&bytes);
            }
            last = result;
        }
        panic!("no picture that could be decoded: {last:?}");
    }

    fn main_header(&mut self, kind: u32, layer: u32) -> BitWriter {
        let tools = self.tools();
        let main = self.main.as_ref().unwrap();
        let random = &mut self.random;
        let is_key = kind == KEY_PICTURE;
        let choice = match (is_key || random.one_in(8), self.has_b_pictures) {
            (true, _) => 2,
            // A P picture can take the vector for the second list from a B picture. Then it has none
            // that it can use, and xevd shows what was there before.
            (_, true) if tools.has_merges || !random.one_in(4) => 0,
            _ => 1,
        };
        let mut bits = start(kind, layer);
        write_number(&mut bits, 0);
        let tiles = main.grid[0] * main.grid[1];
        if tiles > 1 {
            bits.flag(false);
            bits.put(0, NUMBER_LENGTH);
            let is_any = main.has_any_order && random.one_in(2);
            if main.has_any_order {
                bits.flag(is_any);
            }
            if is_any {
                write_number(&mut bits, tiles - 2);
                for _ in 1..tiles {
                    write_number(&mut bits, 0);
                }
            } else {
                bits.put(tiles - 1, NUMBER_LENGTH);
            }
        }
        write_number(&mut bits, choice);
        if is_key {
            bits.flag(false);
        }
        if tools.has_steps && choice != 2 {
            bits.flag(random.one_in(2));
        }
        if tools.has_adaptive_filter {
            let mut choose = |has: fn(&Filters) -> bool| {
                let filters = &self.decoder.filters;
                let numbers = filters.iter().filter(|(_, filters)| has(filters));
                let numbers: Vec<_> = numbers.map(|(number, _)| *number).collect();
                let count = numbers.len() as u32;
                (count > 0).then(|| numbers[random.below(count) as usize])
            };
            let luma = choose(|filters| filters.luma.is_some());
            let chroma = choose(|filters| filters.chroma.is_some());
            let luma = luma.filter(|_| !random.one_in(5));
            bits.flag(luma.is_some());
            if let Some(luma) = luma {
                bits.put(luma, 5);
                bits.flag(random.one_in(2));
                let planes = chroma.map_or(0, |_| random.below(4));
                bits.put(planes, 2);
                if let Some(chroma) = chroma.filter(|_| planes > 0) {
                    bits.put(chroma, 5);
                }
            }
        }
        let time = main.now.time;
        if let Some(count) = tools.time_bits.filter(|_| !is_key) {
            bits.put(time as u32 & ((1 << count) - 1), count);
        }
        let settings = &self.decoder.settings[&0];
        let mut lengths = [usize::MAX; 2];
        if tools.has_lists && !is_key {
            let kept: Vec<i32> = match self.bits {
                8 => self.decoder.bytes.times(),
                _ => self.decoder.words.times(),
            };
            let mut number = None;
            for i in 0..2 {
                let known = &tools.lists[i];
                if i == 0 || settings.has_second_choice {
                    let count = known.len() as u32;
                    number = (count > 0 && random.one_in(4)).then(|| random.below(count));
                    if count > 0 {
                        bits.flag(number.is_some());
                    }
                    if let Some(number) = number.filter(|_| count > 1) {
                        write_number(&mut bits, number);
                    }
                }
                // Without a choice, both lists have the same number.
                if let Some(number) = number {
                    lengths[i] = known.get(number as usize).map_or(0, Vec::len);
                    continue;
                }
                let mut list: Vec<i32> = kept.iter().map(|kept| time - kept).collect();
                for number in (1..list.len()).rev() {
                    list.swap(number, random.below(number as u32 + 1) as usize);
                }
                list.truncate(list.len().min(1 + random.below(6) as usize));
                if random.one_in(4) {
                    list.extend(list.first().copied());
                }
                lengths[i] = list.len();
                write_list(&mut bits, &list);
            }
        }
        if choice != 2 {
            bits.flag(true);
            for length in &lengths[..2 - choice as usize] {
                write_number(&mut bits, random.below((*length).clamp(1, 5) as u32));
            }
            if tools.has_merges {
                // xevd uses the lists of the last B picture for a P picture too.
                let is_chosen = (choice == 0 || !self.has_b_pictures) && random.one_in(2);
                bits.flag(is_chosen);
                if is_chosen {
                    let count = if choice == 0 { 3 } else { 1 };
                    (0..count).for_each(|_| bits.flag(random.one_in(2)));
                }
            }
        }
        let most = if self.is_noisy { 52 } else { 36 };
        let quantizer = random.below(most);
        // The filter of xevd reads outside of its table if a quantizer for chroma is negative.
        let is_low = self.bits > 8 && (quantizer < 26 || self.has_changes);
        let has_filter = (tools.has_wide_edges || !is_low) && !random.one_in(5);
        bits.flag(has_filter);
        if has_filter && tools.has_wide_edges {
            (0..2).for_each(|_| write_signed(&mut bits, random.signed(13)));
        }
        bits.put(quantizer, 6);
        (0..2).for_each(|_| write_signed(&mut bits, random.signed(8).min(3)));
        self.sizes_at = bits.len();
        (1..tiles).for_each(|_| bits.put(0, SIZE_LENGTH));
        bits.align();
        bits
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

/// Whether the last picture uses a picture of the second list whose place in the first list does
/// not exist. xevd takes times from the first list for both, and there it finds old ones.
fn has_far_source(decoder: &Decoder, bits: u32) -> bool {
    fn has<S>(pictures: &Pictures<S>) -> bool {
        pictures.0.last().is_some_and(|kept| {
            let (motions, count) = (&kept.reference.motions, kept.reference.times.len());
            motions
                .iter()
                .any(|motion| motion.sources[1] >= count as i8)
        })
    }
    match bits {
        8 => has(&decoder.bytes),
        _ => has(&decoder.words),
    }
}

/// Switches tools of the Main profile on. Returns if groups of pictures and lists follow.
fn write_tools(bits: &mut BitWriter, random: &mut Random, depth: u32) -> (bool, bool, bool) {
    // All, or any of them.
    let rare = [1000, 2, 4][random.below(3) as usize];
    let choose = |bits: &mut BitWriter, random: &mut Random| {
        let is_used = !random.one_in(rare);
        bits.flag(is_used);
        is_used
    };
    if choose(bits, random) {
        for most in [3, 2, 3, 3, 2] {
            write_number(bits, random.below(most));
        }
    }
    if choose(bits, random) {
        write_number(bits, random.below(3));
        write_number(bits, random.below(3));
    }
    if choose(bits, random) {
        for _ in 0..5 {
            choose(bits, random);
        }
    }
    if choose(bits, random) && choose(bits, random) {
        write_number(bits, random.below(5));
    }
    // Two pairs of tools, where the second one needs the first one.
    for _ in 0..2 {
        if choose(bits, random) {
            choose(bits, random);
        }
    }
    for _ in 0..3 {
        choose(bits, random);
    }
    let has_lists = choose(bits, random);
    let has_times = choose(bits, random);
    choose(bits, random);
    // xevd takes it for granted that samples have 10 bits when it changes the range.
    let has_range = depth == 10 && random.one_in(2);
    bits.flag(has_range);
    if has_times {
        write_number(bits, 1 + random.below(8));
    }
    (!has_lists || !has_times, has_lists, has_range)
}

fn write_list(bits: &mut BitWriter, list: &[i32]) {
    write_number(bits, list.len() as u32);
    let mut last = 0;
    for distance in list {
        let step = distance - last;
        write_number(bits, step.unsigned_abs());
        if step != 0 {
            bits.flag(step < 0);
        }
        last = *distance;
    }
}

/// Writes a size for the adaptive filter.
fn write_size(bits: &mut BitWriter, size: u32, order: u32) {
    let zeros = ((size >> order) + 1).ilog2();
    bits.put(1, zeros + 1);
    bits.put(size - (((1 << zeros) - 1) << order), zeros + order);
}

fn write_value(bits: &mut BitWriter, random: &mut Random, order: u32) {
    let size = random.below(10);
    write_size(bits, size, order);
    if size > 0 {
        bits.flag(random.one_in(2));
    }
}

fn write_orders(bits: &mut BitWriter, random: &mut Random, count: usize) -> [u32; 3] {
    let first = random.below(3);
    write_number(bits, first);
    let mut order = first + 1;
    let mut orders = [0; 3];
    for target in &mut orders[..count] {
        let is_more = random.one_in(2);
        bits.flag(is_more);
        order += u32::from(is_more);
        *target = order;
    }
    orders
}

fn write(seed: u64, bits: u32, is_main: bool) -> Vec<u8> {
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
        main: is_main.then(|| Main {
            has_any_order: random.one_in(4),
            ..Main::default()
        }),
        sizes_at: 0,
        random,
    };
    writer.sequence(width, height);
    let count = 6 + writer.random.below(4);
    // xevd does not start the time again for a key picture.
    let has_keys = !is_main || writer.tools().time_bits.is_none();
    let mut last_key = 0;
    for number in 0..count {
        // xevd shows two key pictures in the wrong order if there is nothing between them.
        if number == 0 || (has_keys && number > last_key + 1 && writer.random.one_in(8)) {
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

/// The programs for both profiles.
const BASELINE: &str = "TRACER_XEVDB";
const MAIN: &str = "TRACER_XEVD";

fn compare(variable: &str, extension: &str, bits: u32) {
    // It is no part of common systems.
    let Ok(program) = std::env::var(variable) else {
        return println!("{variable} does not name a program to compare with");
    };
    for_each_seed(extension, |seed, path| {
        let stream = write(seed, bits, variable != BASELINE);
        std::fs::write(path, &stream).unwrap();
        let frames = decode(Codec::Evc, &stream);
        (frames, reference(&program, path, bits))
    });
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_matches_xevd() {
    compare(BASELINE, "evc", 8);
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_with_10_bits_matches_xevd() {
    compare(BASELINE, "10bit.evc", 10);
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_main_matches_xevd() {
    compare(MAIN, "main.evc", 8);
}

#[test]
#[ignore = "needs xevd"]
fn random_evc_main_with_10_bits_matches_xevd() {
    compare(MAIN, "main10.evc", 10);
}
