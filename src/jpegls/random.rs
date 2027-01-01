//! Writes images with random contents.

use std::fs;

use super::model::{Around, Context, Model, Parameters, RUN_BITS};
use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode, decode_avi, ffmpeg, for_each_seed, raw};

/// Writes what [`Model`] reads.
struct Writer {
    model: Model,
    bits: BitWriter,
}

impl Writer {
    /// Writes an error without its sign.
    fn code(&mut self, code: i32, count: u32, most_zeros: u32) {
        let zeros = code as u32 >> count;
        if zeros < most_zeros {
            (0..zeros).for_each(|_| self.bits.flag(false));
            self.bits.flag(true);
            self.bits.put(code as u32 & ((1 << count) - 1), count);
        } else {
            (0..most_zeros).for_each(|_| self.bits.flag(false));
            self.bits.flag(true);
            self.bits.put(code as u32 - 1, self.model.bits);
        }
    }

    /// The smallest error that gets as near to a sample as it has to be.
    fn error(&self, difference: i32) -> i32 {
        let (near, range) = (self.model.step / 2, self.model.range);
        let error = match difference > 0 {
            true => (difference + near) / self.model.step,
            false => -((near - difference) / self.model.step),
        };
        let error = if error < 0 { error + range } else { error };
        if error >= (range + 1) / 2 {
            error - range
        } else {
            error
        }
    }

    fn sample(&mut self, sample: i32, around: Around, (number, is_turned): (usize, bool)) -> i32 {
        let guess = self.model.guess(around, (number, is_turned));
        let difference = sample - guess;
        let error = self.error(if is_turned { -difference } else { difference });
        let context = self.model.contexts[number];
        let count = context.bits(0);
        let stored = match self.model.is_swapped(&context, count) {
            true => !error,
            false => error,
        };
        let code = if stored < 0 {
            -2 * stored - 1
        } else {
            2 * stored
        };
        self.code(code, count, self.model.usual_zeros());
        let (step, reset) = (self.model.step, self.model.reset());
        self.model.contexts[number].add(error, step, reset);
        self.model
            .sample(guess, if is_turned { -error } else { error })
    }

    fn run(&mut self, component: usize, mut count: usize, is_last: bool) {
        loop {
            let run = &mut self.model.runs[component];
            let part = 1 << RUN_BITS[*run];
            if count < part {
                match (is_last, count) {
                    (true, 0) => {}
                    (true, _) => self.bits.flag(true),
                    (false, _) => {
                        self.bits.flag(false);
                        self.bits.put(count as u32, RUN_BITS[*run]);
                    }
                }
                return;
            }
            self.bits.flag(true);
            count -= part;
            *run = (*run + 1).min(31);
        }
    }

    fn end(&mut self, sample: i32, component: usize, left: i32, above: i32) -> i32 {
        let is_like_above = self.model.is_near(left, above);
        let guess = if is_like_above { left } else { above };
        let is_turned = left > above && !is_like_above;
        let difference = sample - guess;
        let error = self.error(if is_turned { -difference } else { difference });
        let context: &mut Context = &mut self.model.ends[usize::from(is_like_above)];
        let count = context.bits(if is_like_above { context.count >> 1 } else { 0 });
        let is_mostly_below = 2 * context.sum >= context.count;
        let has_more = match error.signum() {
            1 => count == 0 && !is_mostly_below,
            -1 => count > 0 || is_mostly_below,
            _ => false,
        };
        let code = 2 * error.abs() - i32::from(is_like_above) - i32::from(has_more);
        self.code(code, count, self.model.most_zeros(component));
        let reset = self.model.reset();
        self.model.ends[usize::from(is_like_above)].add_last(error, is_like_above, reset);
        let run = &mut self.model.runs[component];
        *run = run.saturating_sub(1);
        self.model
            .sample(guess, if is_turned { -error } else { error })
    }

    /// Writes a row, and changes it to what a decoder gets.
    fn row(&mut self, component: usize, last: &[i32], row: &mut [i32]) {
        let width = row.len() - 2;
        let mut x = 0;
        while x < width {
            let around = Around::new(last, row, x);
            let context = self.model.context(around);
            if context.0 > 0 {
                row[x + 1] = self.sample(row[x + 1], around, context);
                x += 1;
                continue;
            }
            let left = around.left;
            let samples = row[x + 1..=width].iter();
            let count = samples
                .take_while(|&&sample| self.model.is_near(sample, left))
                .count();
            row[x + 1..][..count].fill(left);
            x += count;
            self.run(component, count, x == width);
            if x < width {
                row[x + 1] = self.end(row[x + 1], component, left, last[x + 1]);
                x += 1;
            }
        }
    }

    /// The data with a 0 bit after each byte with 255.
    fn finish(self) -> Vec<u8> {
        let mut out = BitWriter::default();
        let mut last = 0;
        let count = self.bits.len();
        let bit = |at: usize| at < count && self.bits.bytes[at / 8] >> (7 - at % 8) & 1 != 0;
        let mut at = 0;
        while at < count || last == 0xff {
            let size = if last == 0xff { 7 } else { 8 };
            last = (at..at + size).fold(0, |byte, at| byte << 1 | u32::from(bit(at)));
            out.put(last, 8);
            at += size;
        }
        out.bytes
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, contents: &[u8]) {
    out.extend([0xff, marker]);
    out.extend((contents.len() as u16 + 2).to_be_bytes());
    out.extend(contents);
}

/// A plane with edges, flat parts and noise. Rows have a sample more on both sides.
fn plane(random: &mut Random, (width, height): (usize, usize), largest: i32) -> Vec<Vec<i32>> {
    let rare = [1, 4, 30, 200][random.below(4) as usize];
    let noise = [0, 0, 2, largest / 8][random.below(4) as usize];
    let mut value = random.below(largest as u32 + 1) as i32;
    let mut rows: Vec<Vec<i32>> = Vec::new();
    for y in 0..height {
        let is_copy = y > 0 && random.one_in(2);
        let mut row = vec![0; width + 2];
        for x in 1..=width {
            if random.one_in(rare) {
                value = random.below(largest as u32 + 1) as i32;
            }
            row[x] = match is_copy && !random.one_in(rare) {
                true => rows[y - 1][x],
                false => (value + random.signed(noise)).clamp(0, largest),
            };
        }
        rows.push(row);
    }
    rows
}

fn write_image(random: &mut Random, size: (usize, usize)) -> Vec<u8> {
    let has_colors = random.one_in(2);
    let bits = match has_colors {
        true => 8,
        false => 2 + random.below(15),
    };
    let count = if has_colors { 3 } else { 1 };
    let most = (1 << bits) - 1;
    let mut out = vec![0xff, 0xd8];
    let mut head = vec![bits as u8];
    head.extend((size.1 as u16).to_be_bytes());
    head.extend((size.0 as u16).to_be_bytes());
    head.push(count as u8);
    (0..count).for_each(|index| head.extend([index as u8 + 1, 0x11, 0]));
    segment(&mut out, 0xf7, &head);
    let near = match random.one_in(2) {
        true => 0,
        false => random.below(most as u32 / 2 + 1).min(9) as i32,
    };
    let mut parameters = Parameters::usual(most, near);
    if random.one_in(2) {
        let least = near + 1;
        let mut limits = [(); 3].map(|()| least + random.below((most - least) as u32 + 1) as i32);
        limits.sort();
        parameters = Parameters {
            largest: most,
            limits,
            reset: 3 + random.below(200) as i32,
        };
        let [first, second, third] = limits;
        let numbers = [most, first, second, third, parameters.reset];
        let numbers = numbers.iter().flat_map(|&n| (n as u16).to_be_bytes());
        let contents: Vec<u8> = [1].into_iter().chain(numbers).collect();
        segment(&mut out, 0xf8, &contents);
    }
    let is_mixed = has_colors && random.one_in(2);
    // FFmpeg would change the colors again after each scan.
    if is_mixed && random.one_in(2) {
        let kind = 1 + random.below(3) as u8;
        segment(&mut out, 0xe8, &[b'm', b'r', b'f', b'x', kind]);
    }
    let mut planes: Vec<_> = (0..count).map(|_| plane(random, size, most)).collect();
    let scans = match is_mixed {
        true => vec![vec![0, 1, 2]],
        false => (0..count).map(|index| vec![index]).collect(),
    };
    for scan in scans {
        let mut head = vec![scan.len() as u8];
        scan.iter()
            .for_each(|&index| head.extend([index as u8 + 1, 0]));
        head.extend([near as u8, u8::from(is_mixed), 0]);
        segment(&mut out, 0xda, &head);
        let mut writer = Writer {
            model: Model::new(parameters, near).unwrap(),
            bits: BitWriter::default(),
        };
        let mut last = vec![vec![0; size.0 + 2]; scan.len()];
        for y in 0..size.1 {
            for (place, &index) in scan.iter().enumerate() {
                let (row, last) = (&mut planes[index][y], &mut last[place]);
                last[size.0 + 1] = last[size.0];
                row[0] = last[1];
                writer.row(place, last, row);
                last.clone_from(row);
            }
        }
        out.extend(writer.finish());
    }
    out.extend([0xff, 0xd9]);
    out
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_jpegls_matches_ffmpeg() {
    for_each_seed("jpegls.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = (1 + random.below(90) as usize, 1 + random.below(60) as usize);
        let file = avi(*b"MJLS", size, &[], &[write_image(random, size)]);
        fs::write(path, &file).unwrap();
        let frames = decode_avi(Codec::JpegLs, &file);
        let mut expected = ffmpeg(path, &["-c:v", "jpegls"]);
        if frames[0].plane_count() == 3 {
            // FFmpeg has the colors of a pixel next to each other.
            let pixels = expected.as_chunks::<3>().0;
            let planes = [1, 2, 0].map(|color| pixels.iter().map(move |pixel| pixel[color]));
            expected = planes.into_iter().flatten().collect();
        }
        let bits = frames[0].bit_depth(0);
        if bits > 8 {
            // FFmpeg always makes 16 of them.
            for sample in expected.as_chunks_mut::<2>().0 {
                *sample = (u16::from_le_bytes(*sample) >> (16 - bits)).to_le_bytes();
            }
        }
        (frames, expected)
    });
}

/// Everything starts anew after each restart interval, as if it were another image.
#[test]
fn restart_intervals_are_like_images() {
    let random = &mut Random::new(5);
    let (width, height) = (40, 12);
    let header = |rows: usize| {
        let mut out = vec![0xff, 0xd8];
        let size = [0, rows as u8, 0, width as u8];
        segment(
            &mut out,
            0xf7,
            &[&[8], &size[..], &[1, 1, 0x11, 0]].concat(),
        );
        if rows > height {
            segment(&mut out, 0xdd, &(height as u16).to_be_bytes());
        }
        segment(&mut out, 0xda, &[1, 1, 0, 0, 0, 0]);
        out
    };
    let parts = [(); 3].map(|()| {
        let mut writer = Writer {
            model: Model::new(Parameters::usual(255, 0), 0).unwrap(),
            bits: BitWriter::default(),
        };
        let mut last = vec![0; width + 2];
        for mut row in plane(random, (width, height), 255) {
            last[width + 1] = last[width];
            row[0] = last[1];
            writer.row(0, &last, &mut row);
            last = row;
        }
        writer.finish()
    });
    let decode = |image: Vec<u8>| raw(&decode(Codec::JpegLs, &image)[0]);
    let images = parts
        .each_ref()
        .map(|part| decode([header(height), part.clone()].concat()));
    let [first, second, third] = parts;
    let (restart, next) = (vec![0xff, 0xd0], vec![0xff, 0xd1]);
    let whole = [header(3 * height), first, restart, second, next, third].concat();
    assert_eq!(decode(whole), images.concat());
}
