//! MobiClip, for games on Nintendo DS, and for videos on Nintendo 3DS. It is a bit like H.264, but
//! has no filter between blocks.

use std::sync::{Arc, LazyLock};

use super::mobiclip_tables::*;
use super::playstation::swap;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

struct Codes {
    coefficients: [Vlc; 2],
    /// For both versions, and then by the size of the block: the height and the width.
    kinds: [[Vlc; 16]; 2],
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    let kinds = |codes: &&[(u8, u8)]| {
        let codes = codes.iter().map(|&(length, kind)| (length, kind.into()));
        Vlc::new(in_order(codes))
    };
    Codes {
        coefficients: MEANINGS
            .map(|meanings| Vlc::new(in_order(LENGTHS.into_iter().zip(meanings)))),
        kinds: KINDS.each_ref().map(|all| all.each_ref().map(kinds)),
    }
});

/// Makes codes that go up from 0, from their lengths and meanings.
pub(super) fn in_order(
    codes: impl Iterator<Item = (u8, u16)>,
) -> impl Iterator<Item = (u32, u8, u16)> {
    let mut next = 0u64;
    codes.map(move |(length, meaning)| {
        let code = (next >> (32 - length)) as u32;
        next += 1 << (32 - length);
        (code, length, meaning)
    })
}

/// A number with zeros in front that tell how long it is.
fn number(bits: &mut BitReader) -> Result<u32> {
    let zeros = bits.peek(32).leading_zeros();
    if zeros > 15 {
        return Err(Error::Invalid("a number that is too long"));
    }
    Ok(bits.take(2 * zeros + 1) - 1)
}

fn signed(bits: &mut BitReader) -> Result<i32> {
    let value = number(bits)? as i32;
    Ok(if value % 2 == 1 {
        (value + 1) / 2
    } else {
        -value / 2
    })
}

/// The samples go on from above.
const DOWN: u32 = 0;
/// A slope between the samples around the block and one more that is stored.
const SLOPE: u32 = 2;
/// All samples are the same.
const FLAT: u32 = 3;
/// The prediction is there already.
const NOTHING: u32 = 9;

/// How far to the right and down a block comes from, in halves of a sample.
type Vector = [i32; 2];

/// What does not change inside a picture.
struct Scale {
    weights_4: [i32; 16],
    weights_8: [i32; 64],
}

impl Scale {
    fn new(scale: i32) -> Result<Scale> {
        if !(12..=161).contains(&scale) {
            return Err(Error::Invalid("the scale"));
        }
        let (rest, shift) = (scale as usize % 6, scale / 6);
        Ok(Scale {
            weights_4: WEIGHTS_4[rest].map(|weight| i32::from(weight) << shift),
            weights_8: WEIGHTS_8[rest].map(|weight| i32::from(weight) << (shift - 2)),
        })
    }
}

/// A picture that is being decoded.
struct Drawing<'a> {
    bits: BitReader<'a>,
    codes: &'static Codes,
    picture: Picture<u8>,
    /// The pictures before this one, the last one first.
    others: [Option<&'a Picture<u8>>; 5],
    scale: Scale,
    /// Which of the two tables for coefficients is used.
    table: usize,
    /// 1 for the newer version.
    version: usize,
}

/// A place in a block and around it.
struct Near<'a> {
    plane: &'a Plane<u8>,
    place: (usize, usize),
    size: i32,
}

impl Near<'_> {
    /// Gives a sample near the block. Some places stand for others.
    fn at(&self, x: i32, y: i32) -> i32 {
        let (x, y) = match (x, y) {
            (-1, y) if y >= self.size => (-1, self.size - 1),
            (-1, -2) => (0, -1),
            (-2, -1) => (-1, 0),
            other => other,
        };
        let limit = |value: i32, size: usize| value.clamp(0, size as i32 - 1) as usize;
        let x = limit(self.place.0 as i32 + x, self.plane.width);
        let y = limit(self.place.1 as i32 + y, self.plane.height);
        self.plane.samples[y * self.plane.width + x].into()
    }

    /// The average of a sample and the one to its right.
    fn two_across(&self, x: i32, y: i32) -> i32 {
        (self.at(x, y) + self.at(x + 1, y) + 1) / 2
    }

    fn two_down(&self, x: i32, y: i32) -> i32 {
        (self.at(x, y) + self.at(x, y + 1) + 1) / 2
    }

    /// The same with one on both sides, and the one in the middle counts twice.
    fn across(&self, x: i32, y: i32) -> i32 {
        average(self.at(x - 1, y), self.at(x, y), self.at(x + 1, y))
    }

    fn down(&self, x: i32, y: i32) -> i32 {
        average(self.at(x, y - 1), self.at(x, y), self.at(x, y + 1))
    }

    /// Predicts a sample in the directions from 4 on. Most come from samples in the block that are
    /// there already.
    fn slanted(&self, mode: u32, x: i32, y: i32) -> i32 {
        match (mode, x, y) {
            // From the left, and up to the right.
            (4, _, _) if x % 2 == 0 => self.two_down(-1, y + x / 2),
            (4, _, _) => self.down(-1, y + x / 2 + 1),
            // Down to the right, more across than down.
            (5, 0, _) => self.two_down(-1, y - 1),
            (5, _, 0) => self.across(x - 2, -1),
            (5, 1, _) => self.down(-1, y - 1),
            (5, _, _) => self.at(x - 2, y - 1),
            // The same, more down than across.
            (6, _, 0) => self.two_across(x - 1, -1),
            (6, 0, _) => self.down(-1, y - 2),
            (6, _, 1) => self.across(x - 1, -1),
            (6, _, _) => self.at(x - 1, y - 2),
            // In the middle of these two.
            (7, 0, 0) => average(self.at(-1, 0), self.at(-1, -1), self.at(0, -1)),
            (7, 0, _) => average(self.at(-1, y), self.at(-1, y - 1), self.at(-1, y - 2)),
            (7, _, 0) => average(self.at(x - 2, -1), self.at(x - 1, -1), self.at(x, -1)),
            (7, _, _) => self.at(x - 1, y - 1),
            // Down to the left.
            (_, _, 0) => self.two_across(x, -1),
            (_, _, 1) => self.across(x + 1, -1),
            _ if x < self.size - 1 => self.at(x + 1, y - 2),
            _ if y % 2 == 0 => self.two_across(y / 2 + self.size - 1, -1),
            _ => self.across(y / 2 + self.size, -1),
        }
    }
}

fn average(a: i32, b: i32, c: i32) -> i32 {
    ((a + 2 * b + c) / 2 + 1) / 2
}

impl Drawing<'_> {
    fn stride(&self, plane: usize) -> usize {
        self.picture.planes[plane].width
    }

    /// The planes for the two blocks of chroma. In the older version, the second one comes first.
    fn chroma(&self) -> [usize; 2] {
        [2 - self.version, 1 + self.version]
    }

    /// Reads a code for a coefficient: whether it is the last one, the run before it and the level.
    fn read_code(&mut self) -> Result<(bool, usize, i32)> {
        let code = self.codes.coefficients[self.table].read(&mut self.bits)?;
        Ok((
            code >> 11 == 1,
            usize::from(code >> 5 & 63),
            (code & 31).into(),
        ))
    }

    /// Reads the coefficients of a block, and adds what they become.
    fn add(&mut self, plane: usize, (x, y): (usize, usize), size: usize) -> Result<()> {
        let mut block = [0; 64];
        let block = &mut block[..size * size];
        let mut next = 0;
        while self.bits.left() > 0 {
            let (mut is_last, mut run, mut level) = self.read_code()?;
            let mut has_sign = true;
            if level == 0 {
                // One that is larger, comes after more zeros, or has no code at all.
                let is_larger = !self.bits.flag();
                if is_larger || !self.bits.flag() {
                    (is_last, run, level) = self.read_code()?;
                    let half = 64 * usize::from(is_last);
                    if is_larger {
                        level += i32::from(MORE_LEVEL[self.table][half + run]);
                    } else {
                        run += usize::from(MORE_RUN[self.table][half + level as usize]);
                    }
                } else {
                    is_last = self.bits.flag();
                    run = self.bits.take(6) as usize;
                    level = self.bits.take_signed(12);
                    has_sign = false;
                }
            }
            if has_sign && self.bits.flag() {
                level = -level;
            }
            next += run;
            if next >= size * size {
                return Err(Error::Invalid("a block has too many coefficients"));
            }
            let (place, weight) = match size {
                8 => (ZIGZAG[next], self.scale.weights_8[next]),
                _ => (ZIGZAG_4[next], self.scale.weights_4[next]),
            };
            block[usize::from(place)] = level.wrapping_mul(weight);
            next += 1;
            if is_last {
                break;
            }
        }
        block[0] += 32;
        transform_rows(block, size);
        for y in 0..size {
            for x in y + 1..size {
                block.swap(y * size + x, x * size + y);
            }
        }
        transform_rows(block, size);
        let stride = self.stride(plane);
        let rows = self.picture.planes[plane].samples[y * stride..].chunks_mut(stride);
        for (row, values) in rows.zip(block.chunks_exact(size)) {
            for (sample, value) in row[x..].iter_mut().zip(values) {
                *sample = (i32::from(*sample) + (value >> 6)).clamp(0, 255) as u8;
            }
        }
        Ok(())
    }

    /// Fills a block with a prediction from the samples around it.
    fn predict(
        &mut self,
        plane: usize,
        place: (usize, usize),
        size: usize,
        mode: u32,
    ) -> Result<()> {
        let stride = self.stride(plane);
        let (left, top) = place;
        let start = top * stride + left;
        match mode {
            DOWN => {
                let above = start - if top > 0 { stride } else { 0 };
                let samples = &mut self.picture.planes[plane].samples;
                for row in 0..size {
                    samples.copy_within(above..above + size, start + row * stride);
                }
            }
            1 => {
                let samples = &mut self.picture.planes[plane].samples;
                for row in samples[start - left..].chunks_mut(stride).take(size) {
                    let sample = row[left.saturating_sub(1)];
                    row[left..left + size].fill(sample);
                }
            }
            SLOPE => self.predict_slope(plane, place, size)?,
            FLAT => {
                let samples = &self.picture.planes[plane].samples;
                let mut sum = 0;
                if left > 0 {
                    let rows = samples[start - 1..].iter().step_by(stride).take(size);
                    sum += rows.map(|&sample| u32::from(sample)).sum::<u32>();
                }
                if top > 0 {
                    let above = samples[start - stride..][..size].iter();
                    sum += above.map(|&sample| u32::from(sample)).sum::<u32>();
                }
                let count = size as u32 * (u32::from(left > 0) + u32::from(top > 0));
                let value = match count {
                    0 => 128,
                    _ => (2 * sum / count).div_ceil(2) as u8,
                };
                self.fill(plane, place, size, |_, _, _| value);
            }
            4..=8 => {
                self.fill(plane, place, size, |near, x, y| {
                    near.slanted(mode, x, y) as u8
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// Sets the samples of a block one after the other.
    fn fill(
        &mut self,
        plane: usize,
        place: (usize, usize),
        size: usize,
        sample: impl Fn(&Near, i32, i32) -> u8,
    ) {
        let plane = &mut self.picture.planes[plane];
        for y in 0..size {
            for x in 0..size {
                let near = Near {
                    plane,
                    place,
                    size: size as i32,
                };
                let value = sample(&near, x as i32, y as i32);
                plane.samples[(place.1 + y) * plane.width + place.0 + x] = value;
            }
        }
    }

    fn predict_slope(
        &mut self,
        plane: usize,
        (left, top): (usize, usize),
        size: usize,
    ) -> Result<()> {
        let stride = self.stride(plane);
        let change = signed(&mut self.bits)?;
        let samples = &mut self.picture.planes[plane].samples;
        let before = left.saturating_sub(1);
        let (mut beside, mut above) = ([0; 16], [0; 16]);
        for (number, (beside, above)) in beside.iter_mut().zip(&mut above).take(size).enumerate() {
            *beside = i32::from(samples[(top + number) * stride + before]);
            *above = i32::from(samples[top.saturating_sub(1) * stride + left + number]);
        }
        let (bottom, right) = (beside[size - 1], above[size - 1]);
        // The sample in the corner that is the last one.
        let corner = (bottom + right + 1) / 2 + 2 * change;
        let halve = |value: i32| match size {
            16 => (value + 1) >> 1,
            _ => value,
        };
        let shift = if size == 4 { 2 } else { 3 };
        let (to_bottom, to_right) = (halve(corner - bottom), halve(corner - right));
        let slope = |from: i32, to: i32, step: i32, number: usize| {
            halve(((to - from) << shift) + step * (number as i32 + 1))
        };
        let downwards: [i32; 16] = std::array::from_fn(|x| slope(above[x], bottom, to_bottom, x));
        let across: [i32; 16] = std::array::from_fn(|y| slope(beside[y], right, to_right, y));
        // At the edges of the picture, the samples of the block itself count as those around it.
        let row_above = top.saturating_sub(1) * stride + left;
        for y in 0..size {
            let start = (top + y) * stride;
            for x in 0..size {
                let sum = downwards[x] * (y as i32 + 1) + across[y] * (x as i32 + 1);
                let around = i32::from(samples[row_above + x]) + i32::from(samples[start + before]);
                samples[start + left + x] = ((around + (sum >> (2 * shift)) + 1) / 2) as u8;
            }
        }
        Ok(())
    }

    /// Reads the mode of a block, which is often that of one next to it. `modes` has those of the
    /// blocks of 4x4 in the macroblock, with a row above.
    fn read_mode(&mut self, modes: &mut [u8; 20], (x, y): (usize, usize), size: usize) -> u32 {
        let index = y & 12 | (x / 4 % 4);
        let beside = if index % 4 == 0 { 9 } else { modes[index + 3] };
        let mut mode = match modes[index].min(beside) {
            9 => 3,
            mode => mode,
        };
        if !self.bits.flag() {
            let other = self.bits.take(3) as u8;
            mode = other + u8::from(other >= mode);
        }
        modes[index + 4] = mode;
        if size == 8 {
            for near in [5, 8, 9] {
                modes[index + near] = mode;
            }
        }
        mode.into()
    }

    /// Decodes a block of 8x8. Without `mode`, it has one of its own, or its parts do.
    fn read_block(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        mode: Option<u32>,
        modes: &mut [u8; 20],
        has_coefficients: bool,
    ) -> Result<()> {
        let parts = match has_coefficients {
            true => number(&mut self.bits)?,
            false => 0,
        };
        if parts == 0 {
            let mode = mode.unwrap_or_else(|| self.read_mode(modes, (x, y), 8));
            self.predict(plane, (x, y), 8, mode)?;
            return match has_coefficients {
                true => self.add(plane, (x, y), 8),
                false => Ok(()),
            };
        }
        let flags = PARTS_INTRA.get(parts as usize - 1);
        let flags = flags.ok_or(Error::Invalid("the parts of a block"))?;
        for part in 0..4 {
            let place = (x + 4 * (part & 1), y + 4 * (part / 2));
            let mode = mode.unwrap_or_else(|| self.read_mode(modes, place, 4));
            self.predict(plane, place, 4, mode)?;
            if flags >> part & 1 != 0 {
                self.add(plane, place, 4)?;
            }
        }
        Ok(())
    }

    /// Decodes a macroblock that only needs what is around it.
    fn read_intra(&mut self, (x, y): (usize, usize), has_modes: bool) -> Result<()> {
        let flags = BLOCKS_INTRA.get(number(&mut self.bits)? as usize);
        let flags = flags.ok_or(Error::Invalid("the blocks of a macroblock"))?;
        let mut modes = [9; 20];
        let mut mode = None;
        if !has_modes {
            mode = Some(self.bits.take(3));
            if mode == Some(SLOPE) {
                self.predict(0, (x, y), 16, SLOPE)?;
                mode = Some(NOTHING);
            }
        }
        for block in 0..4 {
            let place = (x + 8 * (block & 1), y + 8 * (block / 2));
            self.read_block(0, place, mode, &mut modes, flags >> block & 1 != 0)?;
        }
        let place = (x / 2, y / 2);
        let mut mode = self.bits.take(3);
        if mode == SLOPE {
            for plane in self.chroma() {
                self.predict(plane, place, 8, SLOPE)?;
            }
            mode = NOTHING;
        }
        for (block, plane) in self.chroma().into_iter().enumerate() {
            let has_coefficients = flags >> (4 + block) & 1 != 0;
            self.read_block(plane, place, Some(mode), &mut modes, has_coefficients)?;
        }
        Ok(())
    }

    /// Reads how a block comes from other pictures, and copies it. It can be divided several times.
    /// `expected` is the vector around it. Gives the last vector.
    fn read_inter(
        &mut self,
        kind: u16,
        place: (usize, usize),
        size: (usize, usize),
        expected: Vector,
    ) -> Result<Vector> {
        if kind <= 5 {
            let mut vector = expected;
            if kind > 0 {
                for side in &mut vector {
                    *side = side.wrapping_add(signed(&mut self.bits)?);
                }
            }
            self.copy(usize::from(kind).max(1) - 1, place, size, vector)?;
            return Ok(vector);
        }
        let (half, step) = match kind {
            8 => ((size.0, size.1 / 2), (0, size.1 / 2)),
            9 => ((size.0 / 2, size.1), (size.0 / 2, 0)),
            _ => return Err(Error::Invalid("how a block is predicted")),
        };
        let mut vector = expected;
        for number in 0..2 {
            let index = |size: usize| (16 / size).ilog2() as usize;
            let codes = &self.codes.kinds[self.version][4 * index(half.1) + index(half.0)];
            let kind = codes.read(&mut self.bits)?;
            let place = (place.0 + number * step.0, place.1 + number * step.1);
            vector = self.read_inter(kind, place, half, expected)?;
        }
        Ok(vector)
    }

    /// Copies a block of all planes from another picture.
    fn copy(
        &mut self,
        other: usize,
        place: (usize, usize),
        size: (usize, usize),
        vector: Vector,
    ) -> Result<()> {
        let other = self.others[other].ok_or(Error::Missing("the picture to predict from"))?;
        for (number, (to, from)) in self
            .picture
            .planes
            .iter_mut()
            .zip(&other.planes)
            .enumerate()
        {
            let shift = usize::from(number > 0);
            let (width, height) = (size.0 >> shift, size.1 >> shift);
            let (x, y) = (place.0 >> shift, place.1 >> shift);
            let [right, down] = vector.map(|side| side >> shift);
            let left = fits(x, width, right, from.width);
            let top = fits(y, height, down, from.height);
            let (Some(left), Some(top)) = (left, top) else {
                return Err(Error::Invalid("a vector out of the picture"));
            };
            let stride = to.width;
            for row in 0..height {
                let target = &mut to.samples[(y + row) * stride + x..][..width];
                let start = (top + row) * stride + left;
                let source = &from.samples[start..];
                // Between samples, each of them loses its last bit.
                match (right & 1 != 0, down & 1 != 0) {
                    (false, false) => target.copy_from_slice(&source[..width]),
                    (true, false) => {
                        for (target, pair) in target.iter_mut().zip(source.windows(2)) {
                            *target = (pair[0] >> 1) + (pair[1] >> 1);
                        }
                    }
                    (false, true) => {
                        for (target, (a, b)) in
                            target.iter_mut().zip(source.iter().zip(&source[stride..]))
                        {
                            *target = (a >> 1) + (b >> 1);
                        }
                    }
                    (true, true) => {
                        let pairs = source.windows(2).zip(source[stride..].windows(2));
                        for (target, (a, b)) in target.iter_mut().zip(pairs) {
                            let half = |pair: &[u8]| ((pair[0] >> 1) + (pair[1] >> 1)) >> 1;
                            *target = half(a) + half(b);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Adds the coefficients of a block of 8x8 that came from another picture.
    fn read_rest(&mut self, plane: usize, (x, y): (usize, usize)) -> Result<()> {
        let parts = number(&mut self.bits)?;
        if parts == 0 {
            return self.add(plane, (x, y), 8);
        }
        let flags = PARTS_INTER.get(parts as usize);
        let flags = flags.ok_or(Error::Invalid("the parts of a block"))?;
        for part in (0..4).filter(|part| flags >> part & 1 != 0) {
            self.add(plane, (x + 4 * (part & 1), y + 4 * (part / 2)), 4)?;
        }
        Ok(())
    }

    fn read_key_picture(&mut self) -> Result<()> {
        for (x, y) in self.places() {
            let has_modes = self.bits.flag();
            self.read_intra((x, y), has_modes)?;
            self.bits.check()?;
        }
        Ok(())
    }

    fn places(&self) -> impl Iterator<Item = (usize, usize)> + use<> {
        let (width, height) = (self.picture.planes[0].width, self.picture.planes[0].height);
        let rows = (0..height).step_by(16);
        rows.flat_map(move |y| (0..width).step_by(16).map(move |x| (x, y)))
    }

    fn read_picture(&mut self) -> Result<()> {
        // The vectors of the macroblocks above, with one more on both sides.
        let mut vectors = vec![[0; 2]; self.picture.planes[0].width / 16 + 2];
        for (x, y) in self.places() {
            let at = x / 16;
            // To the left, above, and above to the right.
            let near = [
                vectors[at],
                vectors[at + 1],
                vectors.get(at + 2).copied().unwrap_or_default(),
            ];
            let expected = [0, 1].map(|side| {
                let mut all = near.map(|vector: Vector| vector[side]);
                all.sort_unstable();
                all[1]
            });
            vectors[at + 1] = [0; 2];
            match self.codes.kinds[self.version][0].read(&mut self.bits)? {
                kind @ 6..=7 => self.read_intra((x, y), kind == 7)?,
                kind => {
                    vectors[at + 1] = self.read_inter(kind, (x, y), (16, 16), expected)?;
                    let flags = BLOCKS_INTER.get(number(&mut self.bits)? as usize);
                    let flags = flags.ok_or(Error::Invalid("the blocks of a macroblock"))?;
                    for block in (0..4).filter(|block| flags >> block & 1 != 0) {
                        self.read_rest(0, (x + 8 * (block & 1), y + 8 * (block / 2)))?;
                    }
                    for (block, plane) in self.chroma().into_iter().enumerate() {
                        if flags >> (4 + block) & 1 != 0 {
                            self.read_rest(plane, (x / 2, y / 2))?;
                        }
                    }
                }
            }
            self.bits.check()?;
        }
        Ok(())
    }
}

/// Moves the place of a block by halves of a sample. `all` is the size of the plane, which the block
/// may not leave.
pub(super) fn fits(place: usize, size: usize, vector: i32, all: usize) -> Option<usize> {
    let start = place as i64 + i64::from(vector >> 1);
    let end = start + size as i64 + i64::from(vector & 1);
    (start >= 0 && end <= all as i64).then_some(start as usize)
}

/// Transforms all rows of a block.
fn transform_rows(block: &mut [i32], size: usize) {
    if size == 4 {
        for row in block.as_chunks_mut::<4>().0 {
            *row = transform_4(*row);
        }
        return;
    }
    for row in block.as_chunks_mut::<8>().0 {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = *row;
        let even = transform_4([x0, x2, x4, x6]);
        let sum = |values: [i32; 4]| values.into_iter().fold(0, i32::wrapping_add);
        let minus = i32::wrapping_neg;
        let e = sum([x7, x1, minus(x3), minus(x3 >> 1)]);
        let f = sum([x7, minus(x1), x5, x5 >> 1]);
        let g = sum([x5, minus(x3), minus(x7), minus(x7 >> 1)]);
        let h = sum([x5, x3, x1, x1 >> 1]);
        let odd = [
            h.wrapping_sub(g >> 2),
            (e >> 2).wrapping_sub(f),
            e.wrapping_add(f >> 2),
            g.wrapping_add(h >> 2),
        ];
        for (index, (even, odd)) in even.into_iter().zip(odd).enumerate() {
            row[index] = even.wrapping_add(odd);
            row[7 - index] = even.wrapping_sub(odd);
        }
    }
}

fn transform_4([x0, x1, x2, x3]: [i32; 4]) -> [i32; 4] {
    let (a, b) = (x0.wrapping_add(x2), x0.wrapping_sub(x2));
    let c = x1.wrapping_add(x3 >> 1);
    let d = (x1 >> 1).wrapping_sub(x3);
    [
        a.wrapping_add(c),
        b.wrapping_add(d),
        b.wrapping_sub(d),
        a.wrapping_sub(c),
    ]
}

/// How many pictures there are at a time. Each new one takes the place of the oldest.
const PICTURES: usize = 6;

#[derive(Default)]
pub(crate) struct MobiClip {
    size: Option<(usize, usize)>,
    pictures: [Option<Arc<Picture<u8>>>; PICTURES],
    /// The place for the next one.
    next: usize,
    version: usize,
    scale: i32,
    is_damaged: bool,
}

impl Format for MobiClip {
    fn set_size(&mut self, width: usize, height: usize) {
        if self.size != Some((width, height)) {
            self.reset();
            self.size = Some((width, height));
        }
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        if size.0 % 16 != 0 || size.1 % 16 != 0 {
            return Err(Error::Unsupported("sides that are no multiple of 16"));
        }
        if data.len() * 4 < size.0 / 16 * (size.1 / 16) {
            return Err(Error::UnexpectedEnd);
        }
        let data = swap(data);
        let mut bits = BitReader::new(&data);
        let is_key = bits.flag();
        let mut table = 0;
        if is_key {
            self.version = bits.take(1).try_into().unwrap();
            table = bits.take(1) as usize;
            self.scale = bits.take(6) as i32;
        } else {
            self.scale = self.scale.wrapping_add(signed(&mut bits)?);
        }
        let scale = Scale::new(self.scale)?;
        // Blocks can use samples that come later. There are still those of an older picture.
        let picture = match self.pictures[self.next].take() {
            Some(picture) => Arc::unwrap_or_clone(picture),
            None => Picture::new(size.0, size.1, ChromaFormat::Yuv420, 3, 0)?,
        };
        let other = |distance: usize| {
            self.pictures[(self.next + PICTURES - distance) % PICTURES].as_deref()
        };
        let mut drawing = Drawing {
            bits,
            codes: &CODES,
            picture,
            others: [1, 2, 3, 4, 5].map(other),
            scale,
            table,
            version: self.version,
        };
        let result = match is_key {
            true => drawing.read_key_picture(),
            false => drawing.read_picture(),
        };
        let picture = Arc::new(drawing.picture);
        self.pictures[self.next] = Some(picture.clone());
        self.next = (self.next + 1) % PICTURES;
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        if self.version == 0 {
            // YCgCo.
            info.color.matrix = 8;
        }
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        *self = MobiClip {
            size: self.size,
            ..MobiClip::default()
        };
    }
}
