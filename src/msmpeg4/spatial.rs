//! The second kind of I pictures in WMV2 and WMV3, which is known as X8. Each block of 8x8
//! samples continues the samples next to it in one of several directions, and then come
//! coefficients for what is different.

use std::sync::LazyLock;

use super::spatial_tables::*;
use super::transform;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::idct;
use crate::picture::{Picture, Plane};
use crate::vc1::tables::{SCANS, codes};
use crate::vlc::Vlc;

/// All of these are first for quantisers from 13 on, and then for smaller ones.
struct Codes {
    directions: [Vec<Vlc>; 2],
    first: [Vec<Vlc>; 2],
    others: [[Vec<Vlc>; 2]; 2],
}

static CODES: LazyLock<Codes> = LazyLock::new(|| {
    fn all<const N: usize>(lists: &[[(u8, u8); N]]) -> Vec<Vlc> {
        lists.iter().map(|list| Vlc::new(codes(list))).collect()
    }
    Codes {
        directions: [all(&DIRECTION_CODES_LARGE), all(&DIRECTION_CODES_SMALL)],
        first: FIRST_CODES.each_ref().map(|lists| all(lists)),
        others: OTHER_CODES
            .each_ref()
            .map(|lists| lists.each_ref().map(|lists| all(lists))),
    }
});

// The directions with a meaning of their own. All others are only numbers.
const NONE: u8 = 0;
const DOWN: u8 = 4;
const RIGHT: u8 = 8;
/// Between what is above and what is on the left.
const MIXED_RIGHT: u8 = 10;
const MIXED_DOWN: u8 = 11;

/// The samples around a block, from the bottom left to the top right. Before them there is
/// the column to the left of the first one, and behind them the row above the last one.
type Around = [u8; 41];
const LEFT: usize = 8;
const CORNER: usize = 16;
const ABOVE: usize = 17;
const ABOVE_RIGHT: usize = 25;
const SECOND_ABOVE: usize = 33;

/// Which sides of a block are at the edge of the picture.
#[derive(Debug, Clone, Copy)]
struct Edges {
    left: bool,
    top: bool,
    right: bool,
}

/// What later blocks need to know about one.
#[derive(Debug, Clone, Copy, Default)]
struct Neighbor {
    /// The number of coefficients.
    count: u8,
    direction: u8,
}

/// How a block is predicted.
struct Prediction {
    around: Around,
    direction: u8,
    /// The code for the direction, or 0 if there was none.
    code: u8,
    /// If all samples around are almost the same, what they are.
    flat: Option<i32>,
}

pub struct Reader<'a, 'b> {
    bits: &'a mut BitReader<'b>,
    picture: &'a mut Picture<u8>,
    quant: i32,
    quant_chroma: i32,
    /// How much a coefficient gets for each step, and once more.
    scale: (i32, i32),
    has_filter: bool,
    has_weights: bool,
    /// Which codes there are is told when they are needed for the first time.
    directions: Option<&'static Vlc>,
    first: [Option<&'static Vlc>; 3],
    others: [Option<&'static Vlc>; 4],
    /// What is known about the blocks of the row above and of this one.
    above: Vec<Neighbor>,
    row: Vec<Neighbor>,
}

/// If the samples around a block are almost the same, their mean.
fn flat(range: i32, sum: i32) -> Option<i32> {
    // This is close to a division by 19.
    (range < 3).then_some(((sum + 9) * 6899) >> 17)
}

impl<'a, 'b> Reader<'a, 'b> {
    pub fn new(
        bits: &'a mut BitReader<'b>,
        picture: &'a mut Picture<u8>,
        quant: i32,
        scale: (i32, i32),
        has_filter: bool,
    ) -> Reader<'a, 'b> {
        let columns = picture.planes[0].width / 8;
        Reader {
            has_weights: bits.flag(),
            bits,
            picture,
            quant,
            scale,
            quant_chroma: match quant < 5 {
                true => quant,
                false => quant + ((quant + 3) >> 3),
            },
            has_filter,
            directions: None,
            first: [None; 3],
            others: [None; 4],
            above: vec![Neighbor::default(); columns],
            row: vec![Neighbor::default(); columns],
        }
    }

    /// Reads all blocks. Returns how many macroblocks there are before the first error.
    pub fn read(&mut self) -> (usize, Result<()>) {
        let luma = &self.picture.planes[0];
        let (columns, rows) = (luma.width / 8, luma.height / 8);
        for row in 0..rows {
            for column in 0..columns {
                let result = self.read_luma(column, row, columns).and_then(|()| {
                    // Chroma comes after the last luma block of each macroblock.
                    match column & row & 1 {
                        1 => self.read_chroma(column / 2, row / 2),
                        _ => Ok(()),
                    }
                });
                if let Err(error) = result.and_then(|()| self.bits.check()) {
                    let known = row / 2 * columns / 2;
                    let more = if row % 2 == 1 { column / 2 } else { 0 };
                    return (known + more, Err(error));
                }
            }
            std::mem::swap(&mut self.above, &mut self.row);
        }
        (rows * columns / 4, Ok(()))
    }

    fn is_small(&self) -> usize {
        usize::from(self.quant < 13)
    }

    fn read_luma(&mut self, column: usize, row: usize, columns: usize) -> Result<()> {
        #[cfg(test)]
        super::random::start_macroblock(self.bits.position());
        let edges = Edges {
            left: column == 0,
            top: row == 0,
            right: column + 1 == columns,
        };
        // What is expected: how many coefficients, and no direction, down, or to the right.
        let (count, expected) = match (edges.left, edges.top) {
            (true, true) => (16, 0),
            (true, false) => (self.above[0].count, 1),
            (false, true) => (self.row[column - 1].count, 2),
            (false, false) => {
                let left = self.row[column - 1];
                let above = self.above[column];
                let corner = self.above[column - 1];
                let mut count = left.count.min(above.count);
                // Only some blocks look at this one, for no known reason.
                if column & row != 0 {
                    count = count.min(corner.count);
                }
                let expected = match (left.direction, above.direction) {
                    (RIGHT, _) => 2,
                    (_, DOWN) => 1,
                    (NONE, _) | (_, NONE) => 0,
                    _ if self.quant > 12 => 2,
                    _ => match corner.direction {
                        NONE => 0,
                        DOWN => 2,
                        _ => 1,
                    },
                };
                (count, expected)
            }
        };
        let place = (0, 8 * column, 8 * row);
        let (around, range, sum) = self.look_around(place, edges);
        let flat = flat(range, sum);
        let mut code = 0;
        let expected = if range < self.quant.max(3) {
            0
        } else {
            expected
        };
        let direction = if range < 2 * self.quant {
            match expected {
                _ if edges.left || edges.top => NONE,
                0 => NONE,
                1 => MIXED_DOWN,
                _ => MIXED_RIGHT,
            }
        } else {
            let small = self.is_small();
            let codes = match self.directions {
                Some(codes) => codes,
                None => {
                    let table = self.bits.take(1 + small as u32) as usize;
                    self.directions.insert(&CODES.directions[small][table])
                }
            };
            code = codes.read(self.bits)? as u8;
            DIRECTIONS[expected][usize::from(code)]
        };
        let prediction = Prediction {
            around,
            direction,
            code,
            flat,
        };
        let count = self.read_block(place, edges, &prediction, count.into())?;
        self.row[column] = Neighbor {
            count: count as u8,
            direction: match direction {
                DOWN | RIGHT => direction,
                _ => NONE,
            },
        };
        Ok(())
    }

    fn read_chroma(&mut self, column: usize, row: usize) -> Result<()> {
        let edges = Edges {
            left: column == 0,
            top: row == 0,
            right: 16 * (column + 1) == self.picture.planes[0].width,
        };
        let expected = match (edges.left, edges.top) {
            (_, true) => RIGHT,
            (true, false) => DOWN,
            // The first luma block of the macroblock.
            _ => self.above[2 * column].direction,
        };
        for plane in 1..3 {
            let place = (plane, 8 * column, 8 * row);
            let (around, range, sum) = self.look_around(place, edges);
            let prediction = Prediction {
                around,
                direction: match range < self.quant_chroma.max(3) {
                    true => NONE,
                    false => expected,
                },
                code: 0,
                flat: flat(range, sum),
            };
            self.read_block(place, edges, &prediction, 0)?;
        }
        Ok(())
    }

    /// Collects the samples around a block. Returns also how far those next to it are apart,
    /// and their sum with some more.
    fn look_around(&self, place: (usize, usize, usize), edges: Edges) -> (Around, i32, i32) {
        let (plane, x, y) = place;
        let Plane { samples, width, .. } = &self.picture.planes[plane];
        let mut around = [0x80; 41];
        if edges.left && edges.top {
            return (around, 0, 19 * 0x80);
        }
        let start = y * width + x;
        if !edges.left {
            for i in 0..8 {
                let row = start + (7 - i) * width;
                around[i] = samples[row - 2];
                around[LEFT + i] = samples[row - 1];
            }
        }
        if !edges.top {
            let above = &samples[start - width..];
            around[ABOVE..ABOVE_RIGHT].copy_from_slice(&above[..8]);
            match edges.right {
                true => around[ABOVE_RIGHT..SECOND_ABOVE].fill(above[7]),
                false => around[ABOVE_RIGHT..SECOND_ABOVE].copy_from_slice(&above[8..16]),
            }
            around[SECOND_ABOVE..].copy_from_slice(&samples[start - 2 * width..][..8]);
        }
        let near = match (edges.left, edges.top) {
            (true, _) => ABOVE..ABOVE_RIGHT,
            (_, true) => LEFT..CORNER,
            _ => {
                around[CORNER] = samples[start - width - 1];
                LEFT..ABOVE_RIGHT
            }
        };
        let sum: i32 = near.clone().map(|i| i32::from(around[i])).sum();
        // The one in the corner counts for the sum, but not for this.
        let sizes = near.filter(|&i| i != CORNER).map(|i| i32::from(around[i]));
        let range = sizes.clone().max().unwrap_or(0) - sizes.min().unwrap_or(0);
        let mut sum = sum;
        if edges.left || edges.top {
            let mean = (sum + 4) >> 3;
            match edges.left {
                true => around[..ABOVE].fill(mean as u8),
                false => around[CORNER..].fill(mean as u8),
            }
            sum += 9 * mean;
        }
        sum += i32::from(around[ABOVE_RIGHT]) + i32::from(around[ABOVE_RIGHT + 1]);
        (around, range, sum)
    }

    /// Reads a block and works out its samples. `expected` is the number of coefficients that
    /// it may have. Returns how many there were.
    fn read_block(
        &mut self,
        (plane, x, y): (usize, usize, usize),
        edges: Edges,
        prediction: &Prediction,
        expected: usize,
    ) -> Result<usize> {
        let is_chroma = plane > 0;
        let quant = if is_chroma {
            self.quant_chroma
        } else {
            self.quant
        };
        let direction = prediction.direction;
        let kind = if is_chroma {
            2
        } else {
            usize::from(expected > 0)
        };
        let (dc, is_last) = self.read_first(kind)?;
        let mut values = [0; 64];
        let mut count = 0;
        let start = y * self.picture.planes[plane].width + x;
        // The filter takes blocks for these if they have only one value.
        let mut has_values = true;
        let mut is_flat = false;
        if !is_last {
            let has_weights = self.has_weights && (is_chroma || prediction.code >= 3);
            let (mut kind, expected) = match (is_chroma, prediction.code) {
                (true, _) => (1, 64),
                (false, 5..) => (0, 64),
                _ if expected > 1 => (2, expected),
                _ => (3, 64),
            };
            self.choose_codes(kind);
            let scan = match direction {
                1 | 7 | RIGHT | MIXED_DOWN => &SCANS[3],
                3 | DOWN | 5 | MIXED_RIGHT => &SCANS[2],
                _ => &SCANS[0],
            };
            let mut at = 0;
            loop {
                count += 1;
                if count >= expected {
                    kind = 3;
                    self.choose_codes(kind);
                }
                let (zeros, size, is_last) = self.read_other(kind)?;
                at += zeros + 1;
                let too_many = Error::Invalid("a block has too many coefficients");
                let &place = scan.get(at).ok_or(too_many)?;
                let size = self.scale.0 * (size + 1) + self.scale.1;
                let mut value = if self.bits.flag() { -size } else { size };
                if has_weights {
                    value = (value * WEIGHTS[at]) >> 8;
                }
                values[usize::from(place)] = value as i16;
                if is_last {
                    break;
                }
            }
        } else {
            if let (Some(flat), -1..=1) = (prediction.flat, dc) {
                let inverse = ((1 << 16) + (quant >> 1)) / quant;
                let dc = dc + ((flat * inverse + (1 << 12)) >> 13);
                let value = ((dc * quant + 4) >> 3).clamp(0, 255) as u8;
                self.fill(plane, start, |_, _| value);
                is_flat = true;
            } else {
                has_values = dc != 0;
            }
        }
        if !is_flat {
            values[0] = (dc * quant) as i16;
            if !(-1..=1).contains(&dc) && !(edges.left && edges.top) {
                remove_slope(&mut values, direction);
            }
            match prediction.flat {
                Some(flat) => self.fill(plane, start, |_, _| flat as u8),
                None => {
                    let samples = predict(&prediction.around, direction);
                    self.fill(plane, start, |x, y| samples[y][x]);
                }
            }
            if has_values {
                transform::whole(&mut values);
                let plane = &mut self.picture.planes[plane];
                idct::add(&values, &mut plane.samples[start..], plane.width);
            }
        }
        if self.has_filter {
            let plane = &mut self.picture.planes[plane];
            let width = plane.width;
            if !edges.top && (has_values || !matches!(direction, NONE | DOWN)) {
                filter(&mut plane.samples, start, width, 1, self.quant);
            }
            if !edges.left && (has_values || !matches!(direction, NONE | RIGHT)) {
                filter(&mut plane.samples, start, 1, width, self.quant);
            }
        }
        Ok(count)
    }

    fn fill(&mut self, plane: usize, start: usize, sample: impl Fn(usize, usize) -> u8) {
        let plane = &mut self.picture.planes[plane];
        let rows = plane.samples[start..].chunks_mut(plane.width).take(8);
        for (y, row) in rows.enumerate() {
            for (x, target) in row[..8].iter_mut().enumerate() {
                *target = sample(x, y);
            }
        }
    }

    /// Reads the first coefficient, and whether there are no others.
    fn read_first(&mut self, kind: usize) -> Result<(i32, bool)> {
        let codes = match self.first[kind] {
            Some(codes) => codes,
            None => {
                let table = self.bits.take(3) as usize;
                self.first[kind].insert(&CODES.first[self.is_small()][table])
            }
        };
        let code = usize::from(codes.read(self.bits)?);
        let (code, is_last) = match code {
            0..17 => (code, false),
            _ => (code - 17, true),
        };
        if code == 0 {
            return Ok((0, is_last));
        }
        let more = match code.div_ceil(2) {
            1 => 1,
            half => half - 1,
        };
        let size = FIRST_SIZES[code] + self.bits.take(more as u32 - 1) as i32;
        Ok((if self.bits.flag() { -size } else { size }, is_last))
    }

    fn choose_codes(&mut self, kind: usize) {
        if self.others[kind].is_none() {
            let table = self.bits.take(3) as usize;
            self.others[kind] = Some(&CODES.others[self.is_small()][kind >> 1][table]);
        }
    }

    /// Reads another coefficient: how many zeros are before it, its size, and whether it is
    /// the last one.
    fn read_other(&mut self, kind: usize) -> Result<(usize, i32, bool)> {
        let codes = self.others[kind].ok_or(Error::Missing("the codes"))?;
        let code = usize::from(codes.read(self.bits)?);
        Ok(match code {
            0..46 => {
                let (code, is_last) = (code % 23, code > 22);
                let (first, size) = match code {
                    0..16 => (0, 0),
                    16..20 => (16, 1),
                    20..22 => (20, 2),
                    _ => (22, 3),
                };
                (code - first, size, is_last)
            }
            46..73 => {
                let (count, is_for_zeros, zeros, size) = MORE_BITS[code - 46];
                let more = self.bits.take(count) as i32;
                let (zeros, size) = (usize::from(zeros), i32::from(size));
                match is_for_zeros {
                    true => (zeros + more as usize, size, code > 58),
                    false => (zeros, size + more, code > 58),
                }
            }
            73 | 74 => {
                let (zeros, size) = MIXED[self.bits.take(5) as usize];
                (zeros.into(), size.into(), code == 74)
            }
            _ => {
                let size = self.bits.take(if code == 75 { 4 } else { 7 }) as i32;
                let zeros = self.bits.take(6) as usize;
                (zeros, size, self.bits.flag())
            }
        })
    }
}

/// Continues the samples around a block.
fn predict(around: &Around, direction: u8) -> [[u8; 8]; 8] {
    if direction == NONE {
        return predict_from_all(around);
    }
    let mean = |a: u8, b: u8| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8;
    let mix = |a: u8, b: u8, part: usize| {
        let sum = usize::from(a) * (8 - part) + usize::from(b) * part + 4;
        (sum >> 3) as u8
    };
    let sample = |x: usize, y: usize| match direction {
        1 => around[ABOVE + (2 * y + x + 2).min(15)],
        2 => around[ABOVE + 1 + y + x],
        3 => around[ABOVE + y.div_ceil(2) + x],
        DOWN => mean(around[ABOVE + x], around[SECOND_ABOVE + x]),
        5 if 2 * x < y => around[LEFT + 9 + 2 * x - y],
        5 => around[ABOVE + x - y.div_ceil(2)],
        6 => around[CORNER + x - y],
        7 if x > 2 * y => {
            let at = CORNER + x - 2 * y;
            mean(around[at - 1], around[at])
        }
        7 => around[LEFT + 8 - y + x / 2],
        RIGHT => mean(around[7 - y], around[LEFT + 7 - y]),
        9 => around[LEFT + 6 - (x + y).min(6)],
        MIXED_RIGHT => mix(around[LEFT + 7 - y], around[ABOVE + x], x),
        _ => mix(around[ABOVE + x], around[LEFT + 7 - y], y),
    };
    std::array::from_fn(|y| std::array::from_fn(|x| sample(x, y)))
}

/// Every sample next to the block counts, but the farther away it is the less.
fn predict_from_all(around: &Around) -> [[u8; 8]; 8] {
    let sums = |samples: &[u8], reach: &dyn Fn(usize) -> usize| -> [u32; 8] {
        std::array::from_fn(|at| {
            // Two steps halve how much a sample counts. The sums are for even and odd
            // numbers of steps.
            let mut sums = [0; 2];
            for (i, &sample) in samples.iter().enumerate().take(reach(at)) {
                let steps = i.abs_diff(at);
                sums[steps & 1] += (u32::from(sample) << 4) >> (steps >> 1);
            }
            sums[0] + ((sums[1] * 181 + 128) >> 8)
        })
    };
    // Some more to the right count for the last columns.
    let above = sums(&around[ABOVE..], &|at| match at {
        0..5 => 8,
        5..7 => 10,
        _ => 12,
    });
    let mut left: [u8; 8] = std::array::from_fn(|i| around[LEFT + i]);
    left.reverse();
    let left = sums(&left, &|_| 8);
    let sample = |x: usize, y: usize| {
        let (for_above, for_left) = SIDES[y][x];
        ((above[x] * for_above + left[y] * for_left + 0x8000) >> 16) as u8
    };
    std::array::from_fn(|y| std::array::from_fn(|x| sample(x, y)))
}

/// If the mean of a block is far from what is around it, it is expected to change slowly from
/// one to the other. This changes the coefficients for that.
fn remove_slope(values: &mut idct::Block, direction: u8) {
    let dc = i32::from(values[0]);
    let part = |weight: i32| ((weight * dc + 0x8000) >> 16) as i16;
    let step = match direction {
        1 | 2 => return,
        3 | DOWN | MIXED_DOWN => 8,
        RIGHT | 9 | MIXED_RIGHT => 1,
        _ => {
            const FIRST: [i32; 7] = [3811, 487, 506, 135, 173, 61, 42];
            for (i, weight) in (1..8).zip(FIRST) {
                for place in [i, 8 * i] {
                    values[place] = values[place].wrapping_sub(part(weight));
                }
            }
            #[rustfmt::skip]
            const OTHERS: [(usize, usize, i32); 10] = [
                (2, 1, 135), (1, 2, 135), (3, 1, 135), (1, 3, 135), (5, 1, 61), (1, 5, 61),
                (4, 1, 42), (1, 4, 42), (4, 4, 42), (1, 1, 1084),
            ];
            for (x, y, weight) in OTHERS {
                values[8 * y + x] = values[8 * y + x].wrapping_add(part(weight));
            }
            return;
        }
    };
    for (i, weight) in [(1, 6269), (3, 708), (5, 172), (7, 73)] {
        values[i * step] = values[i * step].wrapping_sub(part(weight));
    }
}

/// Smooths 8 places along an edge between blocks. `across` leads from one sample to the next
/// over the edge, and `along` to the next place.
fn filter(samples: &mut [u8], start: usize, across: usize, along: usize, quant: i32) {
    let limit = (quant + 10) >> 3;
    for place in 0..8 {
        let first = start + place * along - 5 * across;
        let p: [i32; 10] = std::array::from_fn(|i| samples[first + i * across].into());
        let similar = |i: usize| (p[i] - p[i + 1]).abs() <= limit;
        let count = (0..9).filter(|&i| similar(i)).count();
        let range = |places: &[usize]| {
            let values = places.iter().map(|&i| p[i]);
            values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
        };
        let is_smooth = count >= 6 && range(&[1, 2, 3, 4, 5, 6, 7, 8]) < 2 * quant;
        let near = first + 3 * across;
        if is_smooth {
            let values = [
                4 * p[2] + 3 * p[3] + p[7],
                3 * p[2] + 3 * p[4] + 2 * p[7],
                2 * p[2] + 3 * p[5] + 3 * p[7],
                p[2] + 3 * p[6] + 4 * p[7],
            ];
            for (i, value) in values.into_iter().enumerate() {
                samples[near + i * across] = ((value + 4) >> 3) as u8;
            }
            continue;
        }
        let step = |i: usize| (2 * p[i] - 5 * p[i + 1] + 5 * p[i + 2] - 2 * p[i + 3] + 4) >> 3;
        let own = step(3);
        if own.abs() >= quant {
            continue;
        }
        let more = own.abs() - step(1).abs().min(step(5).abs());
        let difference = p[4] - p[5];
        if more > 0 && (difference ^ own) < 0 {
            let change = ((5 * more) >> 3).min(difference.abs() >> 1) * difference.signum();
            samples[near + across] = (p[4] - change) as u8;
            samples[near + 2 * across] = (p[5] + change) as u8;
        }
    }
}
