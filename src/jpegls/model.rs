//! What a decoder remembers about the samples so far, and how it reads the next ones from it.

use crate::bits::BitReader;
use crate::error::{Error, Result};

/// How many bits there are for the rest of a run, which gets longer with each part that is full.
#[rustfmt::skip]
pub(super) const RUN_BITS: [u32; 32] = [
    0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10, 11, 12, 13,
    14, 15,
];

/// The numbers that the header of an image or of a scan can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parameters {
    /// The largest sample.
    pub largest: i32,
    /// Where each group of differences ends.
    pub limits: [i32; 3],
    /// After how many samples older ones count only half.
    pub reset: i32,
}

impl Parameters {
    /// What an image has without others. `near` is how far samples can be from the original.
    pub fn usual(largest: i32, near: i32) -> Parameters {
        let clip = |value: i32, least: i32| match value {
            value if value > largest || value < least => least,
            value => value,
        };
        let limits = if largest >= 128 {
            let factor = (largest.min(4095) + 128) >> 8;
            [factor + 2, 4 * factor + 3, 17 * factor + 4]
        } else {
            let factor = 256 / (largest + 1);
            [3, 7, 21].map(|limit| limit / factor)
        };
        let first = clip(2.max(limits[0] + 3 * near), near + 1);
        let second = clip(3.max(limits[1] + 5 * near), first);
        let third = clip(4.max(limits[2] + 7 * near), second);
        Parameters {
            largest,
            limits: [first, second, third],
            reset: 64,
        }
    }

    /// Replaces those that are 0.
    pub fn or(self, usual: Parameters) -> Parameters {
        let or = |value: i32, usual: i32| if value == 0 { usual } else { value };
        Parameters {
            largest: or(self.largest, usual.largest),
            limits: std::array::from_fn(|at| or(self.limits[at], usual.limits[at])),
            reset: or(self.reset, usual.reset),
        }
    }

    fn are_valid(&self, near: i32) -> bool {
        let [first, second, third] = self.limits;
        let order = [near + 1, first, second, third, self.largest];
        order.is_sorted() && (3..=self.largest.max(255)).contains(&self.reset)
    }
}

/// What is known of samples with similar neighbors.
#[derive(Debug, Clone, Copy)]
pub(super) struct Context {
    /// The sum of the errors without their signs.
    size: i32,
    /// The sum of the errors. At the end of a run, how many were below 0.
    pub sum: i32,
    /// What to add to the next guess.
    pub correction: i32,
    pub count: i32,
}

impl Context {
    /// How many bits of an error are stored as they are.
    pub fn bits(&self, more: i32) -> u32 {
        let size = self.size + more;
        (0..31)
            .find(|bits| self.count << bits >= size)
            .unwrap_or(31)
    }

    fn half(&mut self, reset: i32) {
        if self.count == reset {
            self.size >>= 1;
            self.sum >>= 1;
            self.count >>= 1;
        }
        self.count += 1;
    }

    /// Learns from an error.
    pub fn add(&mut self, error: i32, step: i32, reset: i32) {
        self.size += error.abs();
        self.sum += error * step;
        self.half(reset);
        if self.sum <= -self.count {
            self.sum = (self.sum + self.count).max(1 - self.count);
            self.correction = (self.correction - 1).max(-128);
        } else if self.sum > 0 {
            self.sum = (self.sum - self.count).min(0);
            self.correction = (self.correction + 1).min(127);
        }
    }

    /// The same at the end of a run.
    pub fn add_last(&mut self, error: i32, is_same: bool, reset: i32) {
        self.size += error.abs() - i32::from(is_same);
        self.sum += i32::from(error < 0);
        self.half(reset);
    }
}

/// The samples around the next one: left, above, above left and above right.
#[derive(Clone, Copy)]
pub(super) struct Around {
    pub left: i32,
    pub above: i32,
    corner: i32,
    right: i32,
}

impl Around {
    /// Rows have a sample more on both sides.
    #[inline(always)]
    pub fn new(last: &[i32], row: &[i32], x: usize) -> Around {
        Around {
            left: row[x],
            above: last[x + 1],
            corner: last[x],
            right: last[x + 2],
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Model {
    parameters: Parameters,
    near: i32,
    /// How far apart two errors are.
    pub step: i32,
    /// How many errors there are.
    pub range: i32,
    /// How many bits an error can have.
    pub bits: u32,
    /// How many zeros can come first.
    most_zeros: u32,
    pub contexts: [Context; 365],
    /// At the end of a run: for a sample unlike those before it, and one that is like the one above.
    pub ends: [Context; 2],
    /// The place in [`RUN_BITS`] for each component.
    pub runs: [usize; 3],
}

impl Model {
    pub fn new(parameters: Parameters, near: i32) -> Result<Model> {
        if !parameters.are_valid(near) {
            return Err(Error::Invalid("the parameters of an image"));
        }
        let step = 2 * near + 1;
        let range = (parameters.largest + 2 * near) / step + 1;
        let bits = 32 - (range as u32 - 1).leading_zeros();
        let sample_bits = (32 - parameters.largest.leading_zeros()).max(2);
        let context = Context {
            size: 2.max((range + 32) >> 6),
            sum: 0,
            correction: 0,
            count: 1,
        };
        Ok(Model {
            parameters,
            near,
            step,
            range,
            bits,
            most_zeros: 2 * (sample_bits + sample_bits.max(8)) - bits - 1,
            contexts: [context; 365],
            ends: [context; 2],
            runs: [0; 3],
        })
    }

    pub fn reset(&self) -> i32 {
        self.parameters.reset
    }

    /// The group of a difference, from -4 to 4.
    #[inline(always)]
    fn group(&self, difference: i32) -> i32 {
        let size = difference.abs();
        let group = match self.parameters.limits {
            _ if size <= self.near => 0,
            [first, ..] if size < first => 1,
            [_, second, _] if size < second => 2,
            [.., third] if size < third => 3,
            _ => 4,
        };
        group * difference.signum()
    }

    /// Which context the next sample has, and whether its sign is turned around. The number is 0
    /// where a run can start.
    #[inline(always)]
    pub fn context(&self, around: Around) -> (usize, bool) {
        let number = 81 * self.group(around.right - around.above)
            + 9 * self.group(around.above - around.corner)
            + self.group(around.corner - around.left);
        (number.unsigned_abs() as usize, number < 0)
    }

    /// Guesses the next sample.
    #[inline(always)]
    pub fn guess(&self, around: Around, (context, is_turned): (usize, bool)) -> i32 {
        let Around { left, above, .. } = around;
        let guess = (left + above - around.corner).clamp(left.min(above), left.max(above));
        let correction = self.contexts[context].correction;
        let guess = guess + if is_turned { -correction } else { correction };
        guess.clamp(0, self.parameters.largest)
    }

    /// Whether errors change their places, because most are below 0.
    #[inline(always)]
    pub fn is_swapped(&self, context: &Context, bits: u32) -> bool {
        self.near == 0 && bits == 0 && 2 * context.sum <= -context.count
    }

    /// Puts an error and a guess together.
    #[inline(always)]
    pub fn sample(&self, guess: i32, error: i32) -> i32 {
        let largest = self.parameters.largest;
        let mut sample = guess.wrapping_add(error.wrapping_mul(self.step));
        if sample < -self.near {
            sample += self.range * self.step;
        } else if sample > largest + self.near {
            sample -= self.range * self.step;
        }
        sample.clamp(0, largest)
    }

    pub fn is_near(&self, a: i32, b: i32) -> bool {
        (a - b).abs() <= self.near
    }

    #[cfg(test)]
    pub fn usual_zeros(&self) -> u32 {
        self.most_zeros
    }

    /// How many zeros can come before an error at the end of a run.
    pub fn most_zeros(&self, component: usize) -> u32 {
        self.most_zeros - RUN_BITS[self.runs[component]] - 1
    }

    /// Reads an error without its sign.
    #[inline(always)]
    fn read_code(&self, bits: &mut BitReader, count: u32, most_zeros: u32) -> Result<i32> {
        let mut zeros = bits.peek(32).leading_zeros();
        if zeros == 32 {
            // This is only possible with many bits for each sample.
            bits.skip(32);
            let rest = bits.peek(32).leading_zeros();
            bits.skip(rest + 1);
            zeros += rest;
        } else {
            bits.skip(zeros + 1);
        }
        let value = if zeros < most_zeros {
            (zeros << count) + bits.take(count)
        } else if zeros == most_zeros {
            bits.take(self.bits) + 1
        } else {
            return Err(Error::Invalid("there is no such code"));
        };
        match value < 1 << 17 {
            true => Ok(value as i32),
            false => Err(Error::Invalid("an error is too large")),
        }
    }

    /// Reads a sample that is not part of a run.
    #[inline(always)]
    fn read_sample(
        &mut self,
        bits: &mut BitReader,
        around: Around,
        (number, is_turned): (usize, bool),
    ) -> Result<i32> {
        let guess = self.guess(around, (number, is_turned));
        let context = self.contexts[number];
        let count = context.bits(0);
        let code = self.read_code(bits, count, self.most_zeros)?;
        let mut error = code >> 1 ^ -(code & 1);
        if self.is_swapped(&context, count) {
            error = !error;
        }
        let reset = self.reset();
        self.contexts[number].add(error, self.step, reset);
        Ok(self.sample(guess, if is_turned { -error } else { error }))
    }

    /// Reads how many samples a run has. `left` is how many there are up to the end of the row.
    fn read_run(&mut self, bits: &mut BitReader, component: usize, left: usize) -> Result<usize> {
        let mut count = 0;
        let run = &mut self.runs[component];
        while bits.flag() {
            let part = 1 << RUN_BITS[*run];
            count += part;
            if count <= left {
                *run = (*run + 1).min(31);
            }
            if count >= left {
                return Ok(left);
            }
        }
        count += bits.take(RUN_BITS[*run]) as usize;
        match count < left {
            true => Ok(count),
            false => Err(Error::Invalid("a run behind the end of a row")),
        }
    }

    /// Reads the sample that ends a run.
    fn read_end(
        &mut self,
        bits: &mut BitReader,
        component: usize,
        (left, above): (i32, i32),
        is_like_above: bool,
    ) -> Result<i32> {
        let context = self.ends[usize::from(is_like_above)];
        let more = if is_like_above { context.count >> 1 } else { 0 };
        let count = context.bits(more);
        let code = self.read_code(bits, count, self.most_zeros(component))?;
        let is_swapped =
            count == 0 && (is_like_above || code > 0) && 2 * context.sum < context.count;
        let code = code + i32::from(is_like_above) + i32::from(is_swapped);
        let error = match code & 1 {
            0 => code >> 1,
            _ => i32::from(is_swapped) - ((code + 1) >> 1),
        };
        let reset = self.reset();
        self.ends[usize::from(is_like_above)].add_last(error, is_like_above, reset);
        Ok(match left > above && !is_like_above {
            true => self.sample(above, -error),
            false if is_like_above => self.sample(left, error),
            false => self.sample(above, error),
        })
    }

    /// Reads a row of one component.
    pub fn read_row(
        &mut self,
        bits: &mut BitReader,
        component: usize,
        last: &[i32],
        row: &mut [i32],
    ) -> Result<()> {
        let width = row.len() - 2;
        let mut x = 0;
        while x < width {
            let around = Around::new(last, row, x);
            let context = self.context(around);
            if context.0 > 0 {
                row[x + 1] = self.read_sample(bits, around, context)?;
                x += 1;
                continue;
            }
            bits.check()?;
            let count = self.read_run(bits, component, width - x)?;
            row[x + 1..][..count].fill(around.left);
            x += count;
            if x == width {
                break;
            }
            let above = last[x + 1];
            let is_near = self.is_near(around.left, above);
            row[x + 1] = self.read_end(bits, component, (around.left, above), is_near)?;
            let run = &mut self.runs[component];
            *run = run.saturating_sub(1);
            x += 1;
        }
        bits.check()
    }

    /// Reads a row where the components take turns after each sample.
    pub fn read_mixed_row(
        &mut self,
        bits: &mut BitReader,
        last: &[Vec<i32>],
        rows: &mut [Vec<i32>],
    ) -> Result<()> {
        let width = rows[0].len() - 2;
        let mut x = 0;
        while x < width {
            let mut contexts = [(0, false); 3];
            for (context, (last, row)) in contexts.iter_mut().zip(last.iter().zip(&*rows)) {
                *context = self.context(Around::new(last, row, x));
            }
            if contexts.iter().any(|context| context.0 > 0) {
                for (context, (last, row)) in contexts.into_iter().zip(last.iter().zip(&mut *rows))
                {
                    row[x + 1] = self.read_sample(bits, Around::new(last, row, x), context)?;
                }
                x += 1;
                continue;
            }
            bits.check()?;
            let count = self.read_run(bits, 0, width - x)?;
            for row in &mut *rows {
                let left = row[x];
                row[x + 1..][..count].fill(left);
            }
            x += count;
            if x == width {
                break;
            }
            for (last, row) in last.iter().zip(&mut *rows) {
                row[x + 1] = self.read_end(bits, 0, (row[x], last[x + 1]), false)?;
            }
            self.runs[0] = self.runs[0].saturating_sub(1);
            x += 1;
        }
        bits.check()
    }
}
