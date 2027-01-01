//! How likely each value is, which changes with every one that is read.

use crate::error::{Error, Result};

/// A value, where its part of all possible numbers starts, and how large that part is.
pub(super) type Found = (usize, u32, u32);

const DAMAGED: Error = Error::Invalid("a code of a value");

/// The numbers that are not colors, before version 3.
#[derive(Debug, Clone)]
pub(super) struct Counts {
    counts: Vec<u32>,
    pub total: u32,
    step: u32,
}

/// The sum of the counts may not be larger.
const MOST: u32 = 1 << 16;

impl Counts {
    pub fn new(values: usize, step: u32) -> Counts {
        Counts {
            counts: vec![1; values],
            total: values as u32,
            step,
        }
    }

    pub fn take(&mut self, place: u32) -> Result<Found> {
        let mut start = 0;
        for value in 0..self.counts.len() {
            let count = self.counts[value];
            if place >= start + count {
                start += count;
                continue;
            }
            self.counts[value] += self.step;
            self.total += self.step;
            if self.total > MOST {
                self.counts.iter_mut().for_each(|c| *c = (*c >> 1) + 1);
                self.total = self.counts.iter().sum();
            }
            return Ok((value, start, count));
        }
        Err(DAMAGED)
    }
}

/// The same for a part of a color. The sums of each 16 counts make it faster.
#[derive(Debug, Clone)]
pub(super) struct Part {
    counts: [u32; 256],
    sums: [u32; 16],
    pub total: u32,
}

impl Part {
    pub fn new() -> Part {
        Part {
            counts: [1; 256],
            sums: [16; 16],
            total: 256,
        }
    }

    pub fn take(&mut self, place: u32) -> Result<Found> {
        if place >= self.total {
            return Err(DAMAGED);
        }
        let (mut start, mut value) = (0, 0);
        while place >= start + self.sums[value / 16] {
            start += self.sums[value / 16];
            value += 16;
        }
        while place >= start + self.counts[value] {
            start += self.counts[value];
            value += 1;
        }
        let count = self.counts[value];
        self.counts[value] += 400;
        self.sums[value / 16] += 400;
        self.total += 400;
        if self.total > MOST {
            self.counts.iter_mut().for_each(|c| *c = (*c >> 1) + 1);
            for (sum, counts) in self.sums.iter_mut().zip(self.counts.as_chunks::<16>().0) {
                *sum = counts.iter().sum();
            }
            self.total = self.sums.iter().sum();
        }
        Ok((value, start, count))
    }
}

/// From version 3 on, parts are of 4,096 numbers. They only change once in a while, from counts
/// that change with each value.
#[derive(Debug, Clone)]
pub(super) struct Shares {
    starts: Vec<u32>,
    sizes: Vec<u32>,
    counts: Vec<u32>,
    sum: u32,
}

/// All numbers of a place.
pub(super) const ALL: u32 = 4096;

impl Shares {
    pub fn new(values: usize) -> Shares {
        let size = ALL / values as u32;
        let count = size - size / 2;
        Shares {
            starts: (0..values as u32).map(|value| value * size).collect(),
            sizes: vec![size; values],
            counts: vec![count; values],
            sum: count * values as u32,
        }
    }

    /// Sets where each part starts.
    fn arrange(&mut self) -> Result<()> {
        let mut at = 0;
        for (start, size) in self.starts.iter_mut().zip(&self.sizes) {
            *start = at;
            at += size;
        }
        if at > ALL { Err(DAMAGED) } else { Ok(()) }
    }

    pub fn take(&mut self, place: u32) -> Result<Found> {
        let value = self.starts.partition_point(|&start| start <= place) - 1;
        let found = (value, self.starts[value], self.sizes[value]);
        self.counts[value] += 16;
        self.sum += 16;
        if self.sum + 16 > ALL {
            self.sizes.copy_from_slice(&self.counts);
            self.arrange()?;
            self.counts.iter_mut().for_each(|c| *c -= *c / 2);
            self.sum = self.counts.iter().sum();
        }
        Ok(found)
    }
}

/// A part of a color from version 3 on. How much is known about it decides how it is stored.
#[derive(Debug, Clone)]
pub(super) enum Color {
    /// These values were there once. They are in order, and each is a byte of its own.
    Once(Vec<u8>),
    Few(Few),
    Several(Box<Several>),
    All(Box<Shares>),
}

impl Color {
    /// Takes a value that is a byte of its own.
    pub fn learn(&mut self, value: u8) -> Result<()> {
        let Color::Once(seen) = self else {
            return Err(DAMAGED);
        };
        let index = match seen.binary_search(&value) {
            Ok(index) => index,
            Err(index) => {
                seen.insert(index, value);
                return Ok(());
            }
        };
        *self = match seen.len() {
            0..=14 => Color::Few(Few::new(seen, index)),
            15..=64 => Color::Several(Box::new(Several::new(seen, index))),
            count => {
                let size = (ALL - (256 - count as u32)) / (count as u32 + 1);
                let mut all = Shares {
                    starts: vec![0; 256],
                    sizes: vec![1; 256],
                    counts: vec![1; 256],
                    sum: 0,
                };
                for &value in &*seen {
                    all.sizes[usize::from(value)] = size;
                    all.counts[usize::from(value)] = size - size / 2;
                }
                all.sizes[usize::from(value)] += size;
                all.counts[usize::from(value)] += 16;
                all.sum = all.counts.iter().sum();
                all.arrange()?;
                Color::All(Box::new(all))
            }
        };
        Ok(())
    }

    /// Finds the value of a place, if values have one.
    pub fn take(&mut self, place: u32) -> Result<Found> {
        match self {
            Color::Once(_) => Err(DAMAGED),
            Color::Few(few) => {
                let (found, is_full) = few.take(place);
                let value = u8::try_from(found.0).map_err(|_| DAMAGED)?;
                if is_full && few.most == 4 {
                    few.widen(value);
                } else if is_full {
                    *self = Color::Several(Box::new(Several::from_few(few, value)));
                }
                Ok(found)
            }
            Color::Several(several) => {
                let (found, is_full) = several.take(place);
                if found.0 > 255 {
                    return Err(DAMAGED);
                }
                if is_full {
                    *self = Color::All(Box::new(several.all()?));
                }
                Ok(found)
            }
            Color::All(all) => all.take(place),
        }
    }
}

/// Values in their order, and how often they were there. All others were not.
#[derive(Debug, Clone)]
pub(super) struct Few {
    values: Vec<(u8, u32)>,
    /// The number of the one that was there most often.
    first: usize,
    most: usize,
    total: u32,
}

/// What a value counts.
const STEP: u32 = 50;

/// How far to shift a sum so that it is more than half of all.
fn shift_of(sum: u32) -> u32 {
    (0..12).find(|shift| sum << shift > ALL / 2).unwrap_or(12)
}

impl Few {
    fn new(seen: &[u8], index: usize) -> Few {
        let mut values: Vec<_> = seen.iter().map(|&value| (value, STEP)).collect();
        values[index].1 *= 2;
        let mut few = Few {
            most: if values.len() <= 4 { 4 } else { 16 },
            values,
            first: index,
            total: 0,
        };
        few.total = few.sum();
        few
    }

    /// Values that were not there count once.
    fn sum(&self) -> u32 {
        let sum: u32 = self.values.iter().map(|value| value.1).sum();
        sum + 256 - self.values.len() as u32
    }

    fn take(&mut self, place: u32) -> (Found, bool) {
        if self.most == 4 {
            self.total = self.sum();
        }
        let shift = shift_of(self.total);
        let place = place >> shift;
        // The most usual one gets the rest.
        let rest = (ALL - (self.total << shift)) >> shift;
        let (mut start, mut next) = (0, 0);
        let mut index = 0;
        while let Some(&(value, count)) = self.values.get(index) {
            let count = count + if index == self.first { rest } else { 0 };
            let value = u32::from(value);
            let own = start + value - next;
            if place < own {
                break;
            }
            if place < own + count {
                self.values[index].1 += STEP;
                if self.values[index].1 > self.values[self.first].1 {
                    self.first = index;
                }
                self.count_step();
                return ((value as usize, own << shift, count << shift), false);
            }
            (start, next) = (own + count, value + 1);
            index += 1;
        }
        let value = place - start + next;
        let found = (value as usize, place << shift, 1 << shift);
        if self.values.len() == self.most || value > 255 {
            return (found, true);
        }
        self.values.insert(index, (value as u8, STEP));
        self.first += usize::from(self.first >= index);
        self.count_step();
        (found, false)
    }

    fn count_step(&mut self) {
        self.total += STEP;
        if self.total + STEP > ALL {
            self.values
                .iter_mut()
                .for_each(|value| value.1 -= value.1 / 2);
            self.total = self.sum();
        }
    }

    /// Makes room for more than four values.
    fn widen(&mut self, value: u8) {
        let index = self.values.partition_point(|known| known.0 < value);
        self.values.insert(index, (value, STEP));
        self.first = 0;
        self.most = 16;
        self.total = self.sum();
    }
}

/// A value with a part that only changes once in a while.
#[derive(Debug, Clone, Copy)]
struct Entry {
    value: u8,
    start: u32,
    size: u32,
    count: u32,
}

/// The same for more values. Those that are there often come first.
#[derive(Debug, Clone)]
pub(super) struct Several {
    entries: Vec<Entry>,
    /// The size of the parts of all other values, as a power of two.
    shift: u32,
    most: usize,
    sum: u32,
}

impl Several {
    /// Gives each value a part. `count` tells its size.
    fn arrange(values: impl Iterator<Item = (u8, u32)>, shift: u32) -> Vec<Entry> {
        let (mut start, mut next) = (0, 0);
        let entry = |(value, count): (u8, u32)| {
            start += (u32::from(value) - next) << shift;
            let size = count << shift;
            let entry = Entry {
                value,
                start,
                size,
                count: size - size / 2,
            };
            start += size;
            next = u32::from(value) + 1;
            entry
        };
        values.map(entry).collect()
    }

    fn new(seen: &[u8], index: usize) -> Several {
        let count = seen.len() as u32;
        let shift = shift_of(256 - count + 64 * count + 64);
        let size = |own| if own == index { 128 } else { 64 };
        let values = (0..).zip(seen).map(|(own, &value)| (value, size(own)));
        let mut entries = Several::arrange(values, shift);
        entries.swap(0, index);
        let mut some = Several {
            entries,
            shift,
            most: if count <= 32 { 32 } else { 64 },
            sum: 0,
        };
        some.sum = some.sum();
        some
    }

    fn from_few(few: &Few, value: u8) -> Several {
        let shift = shift_of(few.sum());
        let mut entries = Several::arrange(few.values.iter().copied(), shift);
        let before = entries.iter().rfind(|entry| entry.value < value);
        let start = before.map_or(u32::from(value) << shift, |entry| {
            entry.start + entry.size + (u32::from(value - entry.value - 1) << shift)
        });
        let size = 1 << shift;
        entries.push(Entry {
            value,
            start,
            size,
            count: size - size / 2 + (25 << shift),
        });
        // The order of equal ones matters, so this cannot be another way to sort.
        for a in 0..entries.len() {
            for b in a + 1..entries.len() {
                if entries[b].size > entries[a].size {
                    entries.swap(a, b);
                }
            }
        }
        let mut some = Several {
            entries,
            shift,
            most: 32,
            sum: 0,
        };
        some.sum = some.sum();
        some
    }

    fn sum(&self) -> u32 {
        let others = (256 - self.entries.len() as u32) << self.shift.saturating_sub(1);
        self.entries.iter().map(|entry| entry.count).sum::<u32>() + others
    }

    /// The flag tells that there is no room for a new value.
    fn take(&mut self, place: u32) -> (Found, bool) {
        let mut before: Option<&Entry> = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.start > place {
                continue;
            }
            if place < entry.start + entry.size {
                let found = (entry.value.into(), entry.start, entry.size);
                self.count_step(index);
                return (found, false);
            }
            if before.is_none_or(|before| entry.start >= before.start) {
                before = Some(entry);
            }
        }
        let (start, next) = before.map_or((0, 0), |entry| {
            (entry.start + entry.size, u32::from(entry.value) + 1)
        });
        let others = (place - start) >> self.shift;
        let value = next + others;
        let size = 1 << self.shift;
        let start = start + (others << self.shift);
        let found = (value as usize, start, size);
        if value > 255 {
            return (found, true);
        }
        if self.entries.len() >= self.most {
            self.most = 64;
        }
        if self.entries.len() >= 40 {
            return (found, true);
        }
        self.entries.push(Entry {
            value: value as u8,
            start,
            size,
            count: size - size / 2,
        });
        self.count_step(self.entries.len() - 1);
        (found, false)
    }

    fn count_step(&mut self, index: usize) {
        let step = 25 << self.shift;
        self.entries[index].count += step;
        self.sum += step;
        if index > 0 && self.entries[index].count > self.entries[index - 1].count {
            self.entries.swap(index, index - 1);
        }
        if self.sum + step <= ALL {
            return;
        }
        // The counts become the sizes.
        let mut counts = [1 << self.shift.saturating_sub(1); 256];
        for entry in &self.entries {
            counts[usize::from(entry.value)] = entry.count;
        }
        let mut starts = [0; 256];
        let mut at = 0;
        for (start, count) in starts.iter_mut().zip(&counts) {
            *start = at;
            at += count;
        }
        for entry in &mut self.entries {
            entry.size = entry.count;
            entry.start = starts[usize::from(entry.value)];
            entry.count -= entry.count / 2;
        }
        self.shift = self.shift.saturating_sub(1);
        self.sum = self.sum();
    }

    /// Makes parts for all values.
    fn all(&self) -> Result<Shares> {
        let size = 1 << self.shift;
        let mut all = Shares {
            starts: vec![0; 256],
            sizes: vec![size; 256],
            counts: vec![size - size / 2; 256],
            sum: self.sum,
        };
        for entry in &self.entries {
            all.sizes[usize::from(entry.value)] = entry.size;
            all.counts[usize::from(entry.value)] = entry.count;
        }
        all.arrange()?;
        Ok(all)
    }
}
