//! Writes videos with random contents. What decides about a picture is made up while the functions
//! of the decoder ask for it.

use std::collections::VecDeque;
use std::fs;

use super::coder::{Coder, Model, find};
use super::runs::{self, Part, Pixel, Step};
use super::v2::{Decoder as Decoder2, Videos};
use super::{Colors, Models, Rectangle, Screen, Setup, Way};
use crate::Codec;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::Result;
use crate::old::{bytes, unpack};
use crate::output::Output;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed};

/// Gives random values to the decoder, and writes them.
#[derive(Clone)]
struct Writer {
    random: Random,
    is_second: bool,
    /// Bits for the first format and bytes for the second. They can be too large before
    /// [`Writer::finish`].
    units: Vec<u32>,
    low: u32,
    high: u32,
    /// What the next values are. Those without one are random.
    next: VecDeque<Option<usize>>,
}

impl Writer {
    fn new(random: &mut Random, is_second: bool) -> Writer {
        Writer {
            random: Random::new(random.below(u32::MAX).into()),
            is_second,
            units: Vec::new(),
            low: 0,
            high: if is_second { 0xff_ffff } else { 0xffff },
            next: VecDeque::new(),
        }
    }

    fn force(&mut self, values: &[Option<usize>]) {
        self.next = values.iter().copied().collect();
    }

    /// Takes a part of the interval and writes what is known then.
    fn narrow(&mut self, start: u32, end: u32) {
        self.high = self.low + end - 1;
        self.low += start;
        loop {
            let at = self.units.len();
            let (low, high) = (self.low, self.high);
            if self.is_second {
                if (high >> 15) - (low >> 15) >= 2 {
                    return;
                }
                let base = match (low ^ high) & 0x1_0000 {
                    0 => low >> 16 << 16,
                    _ => low >> 15 << 15,
                };
                self.units.push(0);
                self.pending(at, base >> 16, base >> 8 & 0xff);
                self.low = (low - base) << 8;
                self.high = (high - base) << 8 | 0xff;
            } else {
                let base = match (low, high) {
                    (_, ..0x8000) => 0,
                    (0x8000.., _) => 0x8000,
                    (0x4000.., ..0xc000) => 0x4000,
                    _ => return,
                };
                self.units.push(0);
                self.pending(at, base >> 15, base >> 14 & 1);
                self.low = (low - base) << 1;
                self.high = (high - base) << 1 | 1;
            }
        }
    }

    /// Adds a unit, and something for the next one. That is kept as a part of this one, in the
    /// higher half.
    fn pending(&mut self, at: usize, unit: u32, next: u32) {
        self.units[at] = unit | next << 16;
    }

    /// Writes one of `total` values with what comes before and after it.
    fn write(&mut self, start: u32, end: u32, total: u32) {
        let range = self.high - self.low + 1;
        if !self.is_second {
            return self.narrow(range * start / total, range * end / total);
        }
        let scale = (range / total).ilog2();
        let split = 2 * (total << scale) - range;
        let [start, end] = [start, end].map(|place| {
            let place = place << scale;
            place + place.saturating_sub(split)
        });
        self.narrow(start, end);
    }

    /// Everything that was written. In the second format something can follow.
    fn finish(self) -> Vec<u8> {
        let count = self.units.len();
        let (size, last) = match self.is_second {
            true if (self.high >> 16) - (self.low >> 16) == 1 => (8, (self.low >> 8) + 1),
            true => (8, ((self.low >> 16) + 1) << 8),
            false => (1, self.low),
        };
        let mut units = vec![0; count + if self.is_second { 2 } else { 16 }];
        let extra = units.len() - count;
        for (at, unit) in self.units.iter().enumerate() {
            units[at] += unit & 0xffff;
            units[at + 1] += unit >> 16;
        }
        for at in 0..extra {
            units[count + at] += last >> (size * (extra - 1 - at)) & ((1 << size) - 1);
        }
        for at in (1..units.len()).rev() {
            units[at - 1] += units[at] >> size;
            units[at] &= (1 << size) - 1;
        }
        if !self.is_second {
            let bytes = units.chunks(8);
            let byte =
                |bits: &[u32]| (0..8).fold(0, |byte, at| byte << 1 | bits.get(at).unwrap_or(&0));
            return bytes.map(|bits| byte(bits) as u8).collect();
        }
        if (self.high >> 16) - (self.low >> 16) > 1 {
            units.pop();
        }
        units.into_iter().map(|unit| unit as u8).collect()
    }

    fn next(&mut self) -> Option<usize> {
        self.next.pop_front().flatten()
    }
}

impl Coder for Writer {
    fn bit(&mut self) -> bool {
        let next = self.next();
        let bit = next.map_or_else(|| self.random.one_in(2), |bit| bit == 1);
        let range = self.high - self.low + 1;
        match bit {
            true => self.narrow(range / 2, range),
            false => self.narrow(0, range / 2),
        }
        bit
    }

    fn number(&mut self, count: usize) -> usize {
        let number = self.next();
        let number = number.unwrap_or_else(|| self.random.below(count as u32) as usize);
        assert!(number < count);
        self.write(number as u32, number as u32 + 1, count as u32);
        number
    }

    fn place(&mut self, sums: &[u32]) -> usize {
        let place = match self.random.one_in(4) {
            true => 1 + self.random.below(sums.len() as u32 - 1) as usize,
            false => find(sums, self.random.below(sums[0])),
        };
        self.write(sums[place], sums[place - 1], sums[0]);
        place
    }

    fn symbol(&mut self, model: &mut Model) -> usize {
        let value = self.next();
        let mut places = 1..model.values.len();
        let place = places.find(|&place| Some(model.values[place].into()) == value);
        let place = match place {
            Some(place) => {
                self.write(model.sums[place], model.sums[place - 1], model.sums[0]);
                place
            }
            None => self.place(&model.sums),
        };
        model.take(place)
    }

    fn check(&self) -> Result<()> {
        Ok(())
    }
}

/// Writes how pixels are predicted, as something that is possible. `read` is the function that
/// does it.
fn write_way(
    writer: &mut Writer,
    (ways, colors): (&mut Colors, usize),
    screen: &Screen,
    part: Rectangle,
    read: impl Fn(&mut Colors, &mut Writer) -> Result<u8>,
) -> u8 {
    let kinds: &[u8] = if writer.is_second {
        &[1, 2, 4]
    } else {
        &[0x80, 0xff]
    };
    loop {
        let way = usize::from(kinds[writer.random.below(kinds.len() as u32) as usize]);
        let gap = &[None][..writer.random.below(2) as usize];
        let is_forced = writer.random.one_in(2) && way < colors;
        let (mut new_ways, mut new) = (ways.clone(), writer.clone());
        if is_forced {
            new.force(&[gap, &[Some(ways.size - 4), Some(way)]].concat());
        }
        // Not all kinds of pixels have such a value.
        let way = read(&mut new_ways, &mut new).unwrap();
        writer.random = new.random.clone();
        let is_fine = match screen.way(way) {
            Ok(Way::Moved) => screen.clone().copy(part, screen.vector).is_ok(),
            way => way.is_ok(),
        };
        if is_fine {
            new.next.clear();
            (*ways, *writer) = (new_ways, new);
            return way;
        }
    }
}

/// Writes a rectangle with all those that it is divided into.
fn write(
    writer: &mut Writer,
    screen: &mut Screen,
    models: &mut Models,
    part: Rectangle,
    is_key: bool,
) {
    let kind = writer.random.below(3) as usize;
    let size = [part.height, part.width, 1][kind];
    let is_large = part.width * part.height > 200;
    if size > 1 && (is_large || writer.random.one_in(2)) {
        let most = size.div_ceil(2).max(2).min(size - 1);
        let place = 1 + writer.random.below(most as u32) as usize;
        writer.force(&[
            Some(kind),
            None,
            Some(place.min(3) - 1),
            place.checked_sub(3),
        ]);
        writer.symbol(&mut models.split);
        let first = models.read_place(writer, size).unwrap();
        writer.next.clear();
        let mut parts = [part; 2];
        if kind == 0 {
            parts[0].height = first;
            parts[1].height -= first;
            parts[1].y += first;
        } else {
            parts[0].width = first;
            parts[1].width -= first;
            parts[1].x += first;
        }
        return parts
            .into_iter()
            .for_each(|part| write(writer, screen, models, part, is_key));
    }
    writer.force(&[Some(2)]);
    writer.symbol(&mut models.split);
    if is_key {
        return screen.read_new(writer, models, part).unwrap();
    }
    let colors = models.colors.any.values.len() - 1;
    if writer.random.one_in(2) {
        writer.force(&[Some(0)]);
        writer.symbol(&mut models.has_ways);
        let ways = (&mut models.ways, colors);
        let way = write_way(writer, ways, screen, part, |ways, writer| {
            ways.read(writer, &[])
        });
        return screen.read_way(writer, models, part, way).unwrap();
    }
    writer.force(&[Some(1)]);
    writer.symbol(&mut models.has_ways);
    for y in 0..part.height {
        for x in 0..part.width {
            let at = screen.place(part, x, y);
            let pixel = Rectangle {
                x: part.x + x,
                y: part.y + y,
                width: 1,
                height: 1,
            };
            let all = (&screen.ways[..], screen.size.0);
            let ways = (&mut models.ways, colors);
            let way = write_way(writer, ways, screen, pixel, |ways, writer| {
                ways.read_near(writer, all, at, (x, y), part.width - x - 1)
            });
            screen.ways[at] = way;
        }
    }
    screen.read_ways(writer, models, part).unwrap();
}

/// What the container has.
fn write_config(random: &mut Random, is_second: bool, size: (usize, usize)) -> Vec<u8> {
    let free = match random.below(3) {
        0 => 0,
        1 => 256,
        _ => random.below(257),
    };
    let mut numbers = [0; 13];
    numbers[1] = if is_second { 2 } else { 1 };
    (numbers[5], numbers[6]) = (size.0 as u32, size.1 as u32);
    numbers[12] = free;
    let mut numbers = numbers.to_vec();
    if is_second {
        numbers.push(match random.below(3) {
            0 => 0,
            1 if size.1 > 1 => 1 + random.below(size.1 as u32 - 1),
            _ if size.1 > 1 => u32::MAX,
            _ => 0,
        });
        numbers.push(if random.one_in(2) {
            256
        } else {
            2 + random.below(255)
        });
    }
    numbers[0] = 4 * numbers.len() as u32 + 768;
    let mut config: Vec<u8> = numbers.into_iter().flat_map(u32::to_be_bytes).collect();
    config.extend(bytes(random, 768));
    config
}

fn whole((width, height): (usize, usize)) -> Rectangle {
    Rectangle {
        x: 0,
        y: 0,
        width,
        height,
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mss1_matches_ffmpeg() {
    for_each_seed("mss1.avi", |seed, path| {
        let mut random = Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(40) as usize);
        let size = (size[0], size[1]);
        let config = write_config(&mut random, false, size);
        let setup = Setup::new(&config, None, false).unwrap();
        let mut screen = Screen::new(size, setup.palette, false);
        let mut models = Models::new(256, false);
        let packets: Vec<_> = (0..1 + random.below(4))
            .map(|number| {
                let is_key = number == 0 || random.one_in(4);
                let mut writer = Writer::new(&mut random, false);
                writer.force(&[Some(usize::from(!is_key))]);
                writer.bit();
                if is_key {
                    models.reset();
                    if setup.free > 0 {
                        let count = writer.number(setup.free + 1);
                        (0..3 * count).for_each(|_| _ = writer.number(256));
                    }
                }
                write(&mut writer, &mut screen, &mut models, whole(size), is_key);
                writer.finish()
            })
            .collect();
        let file = avi(*b"MSS1", size, &config, &packets);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, "pal8");
        (decode_avi(Codec::Mss1, &file), expected)
    });
}

/// Steps for a part of a picture, which `put` writes.
fn write_steps(
    random: &mut Random,
    part: Part,
    (stride, is_key): (usize, bool),
    most: u32,
    mut put: impl FnMut(&mut Random, &Step),
) {
    let drawn = std::cell::Cell::new(0);
    let next = || {
        let step = match random.below(8) {
            0..3 => Step::Pixel(Pixel::Color(random.below(most))),
            3 | 4 => {
                let most = if random.one_in(8) { 3000 } else { 20 };
                Step::Repeat(random.below(most) as usize)
            }
            5 | 6 if !is_key => Step::Pixel(Pixel::Same),
            // Otherwise this is whatever was there.
            _ if !is_key || part.has_above || drawn.get() >= part.width => {
                Step::Pixel(Pixel::Above)
            }
            _ => Step::Pixel(Pixel::Color(random.below(most))),
        };
        put(random, &step);
        Ok(step)
    };
    runs::draw(part, stride, next, |_, _| drawn.set(drawn.get() + 1)).unwrap();
}

/// A part that changes.
fn random_part(random: &mut Random, (width, height): (usize, usize)) -> Rectangle {
    let [x, y] = [width, height].map(|size| random.below(size as u32) as usize);
    Rectangle {
        x,
        y,
        width: 1 + random.below((width - x) as u32) as usize,
        height: 1 + random.below((height - y) as u32) as usize,
    }
}

fn as_part(part: Rectangle, width: usize) -> Part {
    Part {
        start: part.y * width + part.x,
        width: part.width,
        height: part.height,
        has_above: part.y > 0,
    }
}

fn write_15_bits(random: &mut Random, size: (usize, usize), is_key: bool) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let mut part = whole(size);
    if !is_key {
        part = random_part(random, size);
        for (start, size) in [(part.x, part.width), (part.y, part.height)] {
            bits.put(start as u32, 12);
            bits.put((start + size - 1) as u32, 12);
        }
    }
    let mut data = bits.bytes;
    let part = as_part(part, size.0);
    write_steps(
        random,
        part,
        (size.0, is_key),
        1 << 15,
        |_, step| match *step {
            Step::Pixel(Pixel::Color(color)) => data.extend([(color >> 8) as u8, color as u8]),
            Step::Pixel(Pixel::Above) => data.push(128),
            Step::Pixel(Pixel::Same) => data.push(129),
            Step::Repeat(mut count) => {
                let mut digits = Vec::new();
                while count > 0 {
                    count -= 1;
                    digits.push(count as u8);
                    count >>= 8;
                }
                data.push(130 + digits.len() as u8);
                data.extend(digits.iter().rev());
            }
        },
    );
    data
}

/// Writes the codes, and returns them.
fn write_codes(random: &mut Random, bits: &mut BitWriter, is_key: bool) -> Vec<(u32, u8, u16)> {
    loop {
        let mut own = BitWriter::default();
        let mut has_code = [false; 270];
        let (mut next, mut count) = (0, 0);
        for length in 1..=10 {
            for _ in 0..count {
                let value = loop {
                    let value = random.below(270 - u32::from(is_key));
                    if !std::mem::replace(&mut has_code[value as usize], true) {
                        break value;
                    }
                };
                let special = 218 - 2 * u32::from(is_key);
                match value {
                    0..190 => own.put(value, 8),
                    _ if value < special => own.put(value + 190, 9),
                    _ => own.put(value - 14 + u32::from(is_key), 8),
                }
                next += 1;
            }
            next <<= 1;
            let left: u32 = (1 << length) - next;
            let unused = has_code.iter().filter(|&&has_code| !has_code).count() as u32;
            count = match random.below(4) {
                _ if length == 10 => left,
                0 => left,
                1 => random.below(left.min(unused - 1) + 1),
                _ => random.below(left.min(unused - 1).min(3) + 1),
            };
            if left > 0 {
                own.put(count, (2 * left).ilog2());
            }
            if count == left {
                break;
            }
        }
        let size = own.len();
        own.put(0, 32);
        if let Ok(codes) = runs::read_codes(&mut BitReader::new(&own.bytes), is_key) {
            let mut reader = BitReader::new(&own.bytes);
            (0..size).for_each(|_| bits.put(reader.take(1), 1));
            return codes;
        }
    }
}

/// Writes one or two parts with codes.
fn write_runs(
    random: &mut Random,
    size: (usize, usize),
    is_key: bool,
    split: Option<usize>,
) -> Vec<u8> {
    let mut bits = BitWriter::default();
    let ends = match split {
        Some(split) => vec![(0, split), (split, size.1)],
        None => vec![(0, size.1)],
    };
    for (y, end) in ends {
        let mut part = Rectangle {
            y,
            height: end - y,
            ..whole(size)
        };
        if !is_key {
            part = random_part(random, size);
            for value in [part.x, part.y, part.width - 1, part.height - 1] {
                bits.put(value as u32, 12);
            }
        }
        let codes = write_codes(random, &mut bits, is_key);
        let part = as_part(part, size.0);
        write_steps(random, part, (size.0, is_key), 256, |random, step| {
            let value = match *step {
                Step::Pixel(Pixel::Color(color)) => color as u16,
                Step::Pixel(Pixel::Above) => 268,
                Step::Pixel(Pixel::Same) => 269,
                Step::Repeat(count) => {
                    let size = (count as u32 + 1).ilog2();
                    let is_long = size > 10 || size == 10 && random.one_in(2);
                    bits.code(&codes, 256 + if is_long { 11 } else { size as u16 });
                    if is_long {
                        bits.put(size - 10, 4);
                    }
                    return bits.put(count as u32 + 1 - (1 << size), size);
                }
            };
            bits.code(&codes, value);
        });
        bits.align();
    }
    bits.bytes
}

/// Writes where videos are. All of them are gray.
fn write_videos(random: &mut Random, size: (usize, usize)) -> (Videos, Vec<u8>) {
    loop {
        let mut writer = Writer::new(random, true);
        let count = random.below(4) as usize;
        let mut values = vec![Some(usize::from(count > 0 || random.one_in(2)))];
        let mut first = 0;
        for _ in 0..count {
            let mut part = random_part(random, size);
            if random.one_in(2) {
                (part.y, part.height) = (0, size.1);
            } else if random.one_in(2) {
                (part.x, part.width) = (0, size.0);
            }
            let end = (part.x + part.width).max(first + 1);
            part.x = part.x.max(first);
            values.extend([1, part.x - first, part.y, end - part.x - 1, part.height - 1].map(Some));
            first = part.x;
        }
        values.push(Some(0));
        for index in 0..count.max(1) {
            if values[0] == Some(1) {
                values.push(Some(0));
            }
            if index == 0 {
                let has_mask = random.one_in(3);
                values.push(Some(has_mask.into()));
                if has_mask {
                    values.push(Some(random.below(8) as usize));
                }
            }
            values.push(Some(0));
        }
        if count == 0 && values[0] == Some(1) {
            values.truncate(2);
        }
        writer.force(&values);
        let videos = Videos::read(&mut writer, size).unwrap();
        assert!(writer.next.is_empty());
        let is_fine = match videos.parts_to_draw(size, None) {
            Ok(parts) => parts[0].width > 0 && parts[0].height > 0,
            Err(_) => videos.is_all,
        };
        if is_fine {
            return (videos, writer.finish());
        }
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mss2_matches_ffmpeg() {
    for_each_seed("mss2.avi", |seed, path| {
        let mut random = Random::new(seed);
        let random = &mut random;
        let size = [(); 2].map(|()| 1 + random.below(40) as usize);
        let size = (size[0], size[1]);
        let config = write_config(random, true, size);
        let setup = Setup::new(&config, None, true).unwrap();
        // This keeps the kind of samples the same.
        let has_15_bits = setup.split <= 0 && random.one_in(5);
        let mut decoder = Decoder2::default();
        decoder.set_size(size.0, size.1);
        decoder.configure(&config).unwrap();
        let mut packets = Vec::new();
        for number in 0..1 + random.below(5) {
            let is_key = number == 0 || random.one_in(5);
            let has_runs = has_15_bits || random.one_in(4);
            let has_videos = !has_15_bits && random.one_in(3);
            let has_vector = !is_key && !has_15_bits && random.one_in(2);
            let mut bits = BitWriter::default();
            bits.put(u32::from(is_key), 1);
            if is_key {
                bits.put(random.below(128), 7);
            }
            bits.flag(has_videos);
            if !is_key {
                bits.flag(has_vector);
            }
            bits.flag(has_runs);
            if has_runs {
                bits.flag(has_15_bits);
            }
            let mut split = match setup.split {
                0 => size.1,
                split if split > 0 => split as usize,
                _ => decoder.video.as_ref().map_or(0, |video| video.last_split),
            };
            if setup.split < 0 {
                let is_new = has_15_bits || random.one_in(2);
                bits.flag(is_new);
                if is_new {
                    split = match has_15_bits {
                        true => 0,
                        false => 1 + random.below(size.1 as u32 - 1) as usize,
                    };
                    let is_short = split % 16 == 0;
                    bits.flag(!is_short);
                    if is_short {
                        bits.put(split as u32 / 16, 8);
                    } else {
                        let is_long = random.one_in(2);
                        bits.flag(is_long);
                        bits.put(split as u32, if is_long { 16 } else { 12 });
                    }
                } else if is_key {
                    split = size.1 / 2;
                }
            }
            bits.align();
            let mut packet = bits.bytes;
            let mut videos = Videos::default();
            if has_videos {
                let (new, data) = write_videos(random, size);
                videos = new;
                packet.extend(data);
            }
            if is_key && !has_15_bits && setup.free > 0 {
                let count = random.below(setup.free.min(255) as u32 + 1) as usize;
                packet.push(count as u8);
                packet.extend(bytes(random, 3 * count));
            }
            let mut vector = (0, 0);
            if has_vector {
                let least = if has_runs { 0 } else { 5 };
                let [x, y] = [(); 2].map(|()| random.below(least + 6) as i32 - least as i32);
                // Numbers in the packet cannot be negative.
                vector = (x.max(-(size.0 as i32)), y.max(-(size.1 as i32)));
                let numbers = [vector.0 + size.0 as i32, vector.1 + size.1 as i32];
                packet.extend(
                    numbers
                        .iter()
                        .flat_map(|&number| (number as u16).to_be_bytes()),
                );
            }
            let is_split = setup.split != 0;
            if has_15_bits {
                packet.extend(write_15_bits(random, size, is_key));
            } else if has_runs {
                packet.extend(write_runs(random, size, is_key, is_split.then_some(split)));
            } else if videos.is_all && videos.mask.is_none() {
                packet.push(0);
            } else {
                let mut screen = Screen::new(size, setup.palette, true);
                let models = Models::new(setup.colors, true);
                let mut models = [models.clone(), models];
                if let Some(video) = &decoder.video {
                    let mut video = video.clone();
                    video.start(vector, false);
                    (screen, models) = (video.screen, video.models);
                }
                if is_key {
                    models.iter_mut().for_each(Models::reset);
                }
                let parts = videos.parts_to_draw(size, is_split.then_some(&mut split));
                for (part, models) in parts.unwrap().into_iter().zip(&mut models) {
                    let mut writer = Writer::new(random, true);
                    write(&mut writer, &mut screen, models, part, is_key);
                    packet.extend(writer.finish());
                }
            }
            decoder
                .decode(&packet, None, &mut Output::default())
                .unwrap();
            packets.push(packet);
        }
        let file = avi(*b"MSS2", size, &config, &packets);
        fs::write(path, &file).unwrap();
        let kind = if has_15_bits { "rgb555" } else { "rgb24" };
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, kind);
        (decode_avi(Codec::Mss2, &file), expected)
    });
}
