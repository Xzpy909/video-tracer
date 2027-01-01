//! Tiles with text and lines. Most pixels have a color that is beside or above them, or that
//! was there after the same color before.

use std::collections::HashMap;

use super::bits::{Bits, Number, Source};
use super::*;

/// What is known about a tile.
#[derive(Clone)]
pub(super) struct Tile<S> {
    pub bits: S,
    width: usize,
    /// Red, green and blue.
    pub pixels: Vec<u32>,
    /// Where the last run ended.
    run_end: usize,
    number: Number,
    /// States of bits, by what they tell.
    is_not_left: u8,
    is_not_above: u8,
    goes_on: [u8; 256],
    is_not_above_in_run: [u8; 512],
    is_above_left: [u8; 256],
    is_above_right: [u8; 256],
    is_whole_run: [u8; 15],
    run_bit: [u8; 15],
    later_run_bit: u8,
    /// The colors that the next pixel cannot have.
    excluded: Vec<u32>,
    /// The colors that came after each color, and the state of each. The last one comes first.
    after: HashMap<u32, Vec<(u32, u8)>>,
}

/// The pixels around the next one, in the two rows above.
struct Around {
    above: u32,
    above_right: u32,
    above_left: u32,
    /// Which of those side by side are different, as bits.
    differences: usize,
}

/// A sign is in the lowest bit.
fn signed(value: u32) -> i32 {
    (value >> 1) as i32 ^ -((value & 1) as i32)
}

const DAMAGED: Error = Error::Invalid("a tile");

/// Reads the pixels of a tile. Also returns the color that stands for those of an image.
pub(super) fn read_tile(data: &[u8], size: (usize, usize)) -> Result<(Vec<u32>, u32)> {
    let mut tile = Tile::new(Bits::new(data), size);
    let open = tile.color()?;
    for y in 0..size.1 {
        let mut x = 0;
        while x < size.0 {
            if tile.bits.has_failed() {
                return Err(Error::UnexpectedEnd);
            }
            x += tile.read_run(x, y)?;
        }
    }
    Ok((tile.pixels, open))
}

impl<S: Source> Tile<S> {
    pub fn new(bits: S, (width, height): (usize, usize)) -> Tile<S> {
        Tile {
            bits,
            width,
            pixels: vec![0; width * height],
            run_end: 0,
            number: Number::default(),
            is_not_left: 0,
            is_not_above: 0,
            goes_on: [0; 256],
            is_not_above_in_run: [0; 512],
            is_above_left: [0; 256],
            is_above_right: [0; 256],
            is_whole_run: [0; 15],
            run_bit: [0; 15],
            later_run_bit: 0,
            excluded: Vec::new(),
            after: HashMap::new(),
        }
    }

    fn number(&mut self) -> u32 {
        self.bits.number(&mut self.number)
    }

    pub fn color(&mut self) -> Result<u32> {
        let parts = [self.number(), self.number(), self.number()];
        match parts.iter().all(|&part| part < 256) {
            true => Ok(parts[0] << 16 | parts[1] << 8 | parts[2]),
            false => Err(DAMAGED),
        }
    }

    /// Notes that the next pixel does not have this color.
    fn exclude(&mut self, color: u32) -> Result<()> {
        self.excluded.push(color);
        if self.excluded.len() < 1024 {
            Ok(())
        } else {
            Err(DAMAGED)
        }
    }

    /// Reads pixels of the same color, and returns how many there are.
    pub fn read_run(&mut self, x: usize, y: usize) -> Result<usize> {
        if x == 0 {
            self.run_end = 0;
        }
        let at = y * self.width + x;
        self.excluded.clear();
        if y > 0 && x > 1 {
            let left = self.pixels[at - 1];
            let others = [
                at - 2,
                at - 1 - self.width,
                at - 2 - self.width,
                at - self.width,
            ];
            if others.iter().all(|&other| self.pixels[other] != left)
                && !self.after.contains_key(&left)
            {
                self.pixels[at] = self.predict(x, y)?;
                return Ok(1);
            }
        }
        let (known, length) = match y < 2 || x < 2 || x == self.width - 1 {
            true => (self.read_at_edge(x, y)?, 1),
            false => self.read_length(x, y)?,
        };
        let known = match known {
            Some(color) => Some(color),
            None => self.read_diagonal(x, y, length)?,
        };
        let color = match known {
            Some(color) => color,
            None => self.read_known(x, y)?,
        };
        self.pixels[at..at + length].fill(color);
        Ok(length)
    }

    /// Reads a color that is different from the one that the colors around it suggest.
    fn predict(&mut self, x: usize, y: usize) -> Result<u32> {
        let at = y * self.width + x;
        let parts = |color: u32| [color >> 16, color >> 8, color].map(|part| (part & 255) as i32);
        let color = if x > 0 && y > 0 {
            let around = [at - self.width, at - 1, at - self.width - 1];
            let [above, left, corner] = around.map(|place| parts(self.pixels[place]));
            let mut median = |part: &dyn Fn([i32; 3]) -> i32| {
                let (above, left) = (part(above), part(left));
                let slope = above + left - part(corner);
                slope.clamp(above.min(left), above.max(left)) - signed(self.number())
            };
            let green = median(&|color| color[1]);
            let red = green + median(&|color| color[0] - color[1]);
            [red, green, green + median(&|color| color[2] - color[1])]
        } else {
            let near = if x > 0 { at - 1 } else { at - self.width };
            parts(self.pixels[near]).map(|part| part - signed(self.number()))
        };
        color.iter().try_fold(0, |color, &part| match part {
            0..=255 => Ok(color << 8 | part as u32),
            _ => Err(DAMAGED),
        })
    }

    /// Whether the color is the one on the left or above, where there is not enough around.
    fn read_at_edge(&mut self, x: usize, y: usize) -> Result<Option<u32>> {
        let at = y * self.width + x;
        if at == 0 {
            return self.color().map(Some);
        }
        if x > 0 {
            let left = self.pixels[at - 1];
            if !self.bits.bit(&mut self.is_not_left) {
                return Ok(Some(left));
            }
            self.exclude(left)?;
        }
        if y > 0 {
            let above = self.pixels[at - self.width];
            if !self.excluded.contains(&above) {
                if !self.bits.bit(&mut self.is_not_above) {
                    return Ok(Some(above));
                }
                self.exclude(above)?;
            }
        }
        Ok(None)
    }

    fn around(&self, at: usize) -> Around {
        let row = &self.pixels[at - self.width - 2..][..4];
        let second = &self.pixels[at - 2 * self.width - 1..][..3];
        let pairs = [
            (row[2], row[3]),
            (row[1], row[2]),
            (row[0], row[1]),
            (second[2], row[3]),
            (second[1], row[2]),
            (second[0], row[1]),
        ];
        Around {
            above: row[2],
            above_right: row[3],
            above_left: row[1],
            differences: (pairs.iter()).fold(0, |bits, (a, b)| bits << 1 | usize::from(a != b)),
        }
    }

    /// Reads the length of a run, and its color if that is the one on the left or above.
    fn read_length(&mut self, x: usize, y: usize) -> Result<(Option<u32>, usize)> {
        let start = y * self.width + x;
        let (left, second) = (self.pixels[start - 1], self.pixels[start - 2]);
        let mut around = self.around(start);
        // The last run would have been longer if this was the same color.
        let mut is_new = self.run_end == x || {
            let state = usize::from(second != left) << 7
                | usize::from(around.above_left != left) << 6
                | around.differences;
            self.bits.bit(&mut self.goes_on[state])
        };
        let mut color = None;
        if is_new {
            self.exclude(left)?;
        } else {
            color = Some(left);
        }
        let mut length = 0;
        let mut was_new = second != left;
        loop {
            let above = around.above;
            let is_edge = around.above_left != above;
            let mut differs = match color {
                Some(color) => color != above,
                None => length > 0 || around.above_left != left,
            };
            if color.is_none() {
                let is_excluded = self.excluded.contains(&above);
                let state = usize::from(is_new) << 8
                    | usize::from(was_new) << 7
                    | usize::from(differs) << 6
                    | around.differences;
                // With only one of these, it cannot be the color above.
                let is_possible = [is_edge, differs, is_new]
                    .iter()
                    .filter(|&&flag| flag)
                    .count()
                    > 1;
                if is_possible
                    && !is_excluded
                    && !self.bits.bit(&mut self.is_not_above_in_run[state])
                {
                    differs = false;
                    color = Some(above);
                } else {
                    differs = true;
                    was_new = is_new;
                    if !is_excluded {
                        self.exclude(above)?;
                    }
                }
            }
            length += 1;
            if x + length >= self.width - 1 {
                break;
            }
            around = self.around(start + length);
            let is_flat = around.above_left == around.above && around.above == around.above_right;
            if !differs && is_flat {
                // The row above may have the same color for some more pixels.
                let above = &self.pixels[start + length - self.width..][..self.width - x - length];
                let most = above[1..]
                    .iter()
                    .take_while(|&&color| color == above[1])
                    .count();
                let size = most.next_power_of_two().ilog2() as usize;
                if !self.bits.bit(&mut self.is_whole_run[size]) {
                    length += self.read_part(most, size);
                    break;
                }
                length += most;
                if x + length >= self.width - 1 {
                    break;
                }
                around = self.around(start + length);
                is_new = false;
            }
            let state = usize::from(is_new) << 7 | usize::from(differs) << 6 | around.differences;
            is_new = self.bits.bit(&mut self.goes_on[state]);
            if is_new {
                break;
            }
        }
        self.run_end = x + length;
        Ok((color, length))
    }

    /// Reads a number that is less than `most`, which has at most `size` bits.
    fn read_part(&mut self, most: usize, size: usize) -> usize {
        let mut part = 0;
        for bit in (0..size).rev() {
            let state = match part {
                0 => &mut self.run_bit[bit],
                _ => &mut self.later_run_bit,
            };
            if part + (1 << bit) < most && self.bits.bit(state) {
                part |= 1 << bit;
            }
        }
        part
    }

    /// Whether the color is the one above on the left, or the one above after the run.
    fn read_diagonal(&mut self, x: usize, y: usize, length: usize) -> Result<Option<u32>> {
        if y == 0 {
            return Ok(None);
        }
        let above = (y - 1) * self.width + x;
        if x > 0 {
            let color = self.pixels[above - 1];
            let others = [self.pixels[above + self.width - 1], self.pixels[above]];
            if !others.contains(&color) && !self.excluded.contains(&color) {
                if self.bits.bit(&mut self.is_above_left[color as usize & 255]) {
                    return Ok(Some(color));
                }
                self.exclude(color)?;
            }
        }
        if x + length < self.width {
            let color = self.pixels[above + length];
            if color != self.pixels[above + length - 1] && !self.excluded.contains(&color) {
                if self
                    .bits
                    .bit(&mut self.is_above_right[color as usize & 255])
                {
                    return Ok(Some(color));
                }
                self.exclude(color)?;
            }
        }
        Ok(None)
    }

    /// Reads one of the colors that came after the one on the left before, or a new one.
    fn read_known(&mut self, x: usize, y: usize) -> Result<u32> {
        let left = (x > 0).then(|| self.pixels[y * self.width + x - 1]);
        if let Some(colors) = left.and_then(|left| self.after.get_mut(&left)) {
            for index in (0..colors.len()).rev() {
                let (color, state) = &mut colors[index];
                if self.excluded.contains(color) {
                    continue;
                }
                if self.bits.bit(state) {
                    let found = colors.remove(index);
                    colors.push(found);
                    return Ok(found.0);
                }
                self.excluded.push(*color);
                if self.excluded.len() >= 1024 {
                    return Err(DAMAGED);
                }
            }
        }
        let color = self.predict(x, y)?;
        if self.excluded.contains(&color) {
            return Err(DAMAGED);
        }
        if let Some(left) = left {
            self.after.entry(left).or_default().push((color, 0));
        }
        Ok(color)
    }
}
