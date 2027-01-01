//! Writes pictures with random contents. The places of the blocks are those that the decoder
//! finds, so a mistake there shows up as a difference to FFmpeg.

use std::collections::HashMap;
use std::fs;

use super::block::Style;
use super::fast::RUN_BITS;
use super::fast_tables::{FIRST_ROW, OTHER_ROWS};
use super::tile::{Area, Component, Group, Layout, Order, groups};
use super::{Header, Settings};
use crate::random::{BitWriter, Random, avi, decode, ffmpeg, for_each_seed, raw};
use crate::{Codec, Decoder};

fn segment(out: &mut Vec<u8>, marker: u8, contents: &[u8]) {
    out.extend([0xff, marker]);
    if marker != 0x93 {
        out.extend((contents.len() as u16 + 2).to_be_bytes());
    }
    out.extend(contents);
}

fn pick<T: Copy>(random: &mut Random, from: &[T]) -> T {
    from[random.below(from.len() as u32) as usize]
}

/// Bytes without anything that looks like a marker.
fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    let mut last = 0;
    let bytes = (0..count).map(|index| {
        let mut byte = random.below(256) as u8;
        if random.one_in(12) {
            byte = 0xff;
        }
        if last == 0xff || index == count - 1 {
            byte &= 0x7f;
        }
        last = byte;
        byte
    });
    bytes.collect()
}

/// Writes bits, where the byte after one with 255 has only 7.
fn pack(bits: &BitWriter) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    while at < bits.len() {
        let size = if out.last() == Some(&0xff) { 7 } else { 8 };
        let byte = (at..at + size).fold(0, |byte, at| {
            let bit = bits
                .bytes
                .get(at / 8)
                .map_or(0, |byte| byte >> (7 - at % 8) & 1);
            byte << 1 | bit
        });
        out.push(byte);
        at += size;
    }
    out
}

/// A number, a limit that it is known not to be below, and whether it is known.
type Node = (u32, u32, bool);

/// The opposite of what the decoder has for trees.
struct Tree {
    /// The width of each row, and its nodes.
    rows: Vec<(usize, Vec<Node>)>,
}

impl Tree {
    fn new(width: usize, numbers: &[u32]) -> Tree {
        let mut rows = Vec::new();
        let (mut width, mut numbers) = (width, numbers.to_vec());
        loop {
            let nodes = numbers.iter().map(|&number| (number, 0, false));
            rows.push((width, nodes.collect()));
            if numbers.len() <= 1 {
                return Tree { rows };
            }
            let (next, height) = (width.div_ceil(2), numbers.len() / width);
            let mut smaller = vec![u32::MAX; next * height.div_ceil(2)];
            for (index, &number) in numbers.iter().enumerate() {
                let place = index / width / 2 * next + index % width / 2;
                smaller[place] = smaller[place].min(number);
            }
            (width, numbers) = (next, smaller);
        }
    }

    fn write(&mut self, bits: &mut BitWriter, index: usize, limit: u32) {
        let (x, y) = (index % self.rows[0].0, index / self.rows[0].0);
        let mut known = 0;
        for (row, (width, nodes)) in self.rows.iter_mut().enumerate().rev() {
            let node = &mut nodes[(y >> row) * *width + (x >> row)];
            node.1 = node.1.max(known);
            while node.1 < limit && !node.2 {
                node.2 = node.0 == node.1;
                bits.flag(node.2);
                node.1 += u32::from(!node.2);
            }
            known = node.1;
        }
    }
}

/// What a block will have.
struct Plan {
    first_layer: u32,
    skipped: u32,
    /// How many passes are left, and how many were there.
    passes: u32,
    done: u32,
    size_bits: u32,
    /// How many passes the last segment has.
    last: u32,
    segments: u32,
    /// For HTJ2K the data of the first pass, and that of the others.
    fast: Option<(Vec<u8>, Vec<u8>)>,
}

/// The blocks of a precinct in a band.
struct GroupPlan {
    layers: Tree,
    skipped: Tree,
    blocks: Vec<Plan>,
}

impl GroupPlan {
    fn new(
        random: &mut Random,
        group: &Group,
        bits: u32,
        layers: u32,
        style: Style,
        noise: u32,
    ) -> GroupPlan {
        let plans = group.blocks.iter().map(|block| {
            let skipped = bits.saturating_sub(1 + random.below(noise)).min(28);
            let planes = (bits - skipped).min(29 - skipped);
            let mut plan = Plan {
                first_layer: random.below(layers + 1),
                skipped,
                passes: 1 + random.below(3 * planes - 2),
                done: 0,
                size_bits: 3,
                last: 0,
                segments: 0,
                fast: None,
            };
            if style.is_fast() && !(style.is_mixed() && random.one_in(2)) {
                // Passes before the first one are for bits that are zero too.
                let passes = (plan.passes - 1) % 3 + 1;
                let size = (block.width, block.height);
                let all = skipped + (plan.passes - 1) / 3 + 1;
                let first = fast_block(random, size, all);
                let rest = match passes {
                    1 => 0,
                    _ => block.width * block.height / 6 + 9,
                };
                plan.fast = Some((first, bytes(random, rest)));
            }
            plan
        });
        let blocks: Vec<_> = plans.collect();
        let tree = |number: fn(&Plan) -> u32| {
            let numbers: Vec<_> = blocks.iter().map(number).collect();
            Tree::new(group.columns, &numbers)
        };
        GroupPlan {
            layers: tree(|block| block.first_layer),
            skipped: tree(|block| block.skipped),
            blocks,
        }
    }
}

impl Plan {
    /// How many passes have to come now. FFmpeg complains about blocks with nothing but passes for
    /// zeros.
    fn needed(&self, is_last: bool) -> u32 {
        match &self.fast {
            Some((first, _)) if is_last && !first.is_empty() => {
                (self.done + self.passes - 1) / 3 * 3 + 1 - self.done
            }
            _ => 0,
        }
    }

    /// Writes the sizes of parts with so many passes.
    fn sizes(
        &mut self,
        random: &mut Random,
        bits: &mut BitWriter,
        parts: &[(u32, usize)],
        can_grow: bool,
    ) {
        let needed = parts.iter().map(|&(passes, size)| {
            (usize::BITS - size.leading_zeros()).saturating_sub(passes.ilog2())
        });
        let mut needed = needed.max().unwrap_or(0).max(self.size_bits);
        if can_grow && random.one_in(8) && needed < 8 {
            needed += 1;
        }
        (self.size_bits..needed).for_each(|_| bits.flag(true));
        bits.flag(false);
        self.size_bits = needed;
        for &(passes, size) in parts {
            bits.put(size as u32, needed + passes.ilog2());
        }
    }

    /// Writes what a packet says about the block, and returns the data.
    fn write(
        &mut self,
        random: &mut Random,
        bits: &mut BitWriter,
        style: Style,
        is_last: bool,
    ) -> Vec<u8> {
        let mut passes = 1 + random.below(self.passes);
        if is_last && random.one_in(2) {
            passes = self.passes;
        }
        passes = passes.max(self.needed(is_last));
        self.passes -= passes;
        match passes {
            1 => bits.flag(false),
            2 => bits.put(2, 2),
            3..=5 => bits.put(12 | (passes - 3), 4),
            6..=36 => bits.put(15 << 5 | (passes - 6), 9),
            _ => bits.put(511 << 7 | (passes - 37), 16),
        }
        let (before, after) = (self.done, self.done + passes);
        self.done = after;
        if let Some((first, rest)) = self.fast.take() {
            let start = (after + self.passes - 1) / 3 * 3;
            if after <= start {
                self.fast = Some((first, rest));
                self.sizes(random, bits, &[(passes, 0)], false);
                return Vec::new();
            }
            let others = (after - 1) - start.max(before.max(1) - 1);
            let part = if self.passes == 0 {
                rest.len()
            } else {
                random.below(rest.len() as u32 + 1) as usize
            };
            let (part, left) = rest.split_at(part);
            let mut data = Vec::new();
            let mut parts = Vec::new();
            if before <= start {
                // The highest bit of the size says that it is the first pass.
                let count = passes - others;
                if style.is_mixed() {
                    let needed = (usize::BITS - first.len().leading_zeros() + 1)
                        .saturating_sub(count.ilog2())
                        .max(4);
                    (self.size_bits..needed).for_each(|_| bits.flag(true));
                    self.size_bits = self.size_bits.max(needed);
                }
                parts.push((count, first.len()));
                data.extend_from_slice(&first);
            }
            if others > 0 {
                parts.push((others, part.len()));
                data.extend_from_slice(part);
                self.fast = Some((Vec::new(), left.to_vec()));
            } else {
                self.fast = Some((Vec::new(), rest));
            }
            self.sizes(random, bits, &parts, !style.is_fast());
            return data;
        }
        let mut parts = Vec::new();
        let mut left = passes;
        while left > 0 {
            let most = |number: u32| match number {
                _ if style.has_single_passes() => 1,
                _ if !style.is_plain() => 1000,
                0 => 10,
                number => 1 + number % 2,
            };
            if self.segments == 0 || self.last == most(self.segments - 1) {
                self.segments += 1;
                self.last = 0;
            }
            let count = left.min(most(self.segments - 1) - self.last);
            self.last += count;
            left -= count;
            parts.push((count, 2 + random.below(20 * count) as usize));
        }
        if style.is_mixed() && before == 0 {
            // It must not look like the fast kind.
            parts[0].1 = 2 + random.below(6) as usize;
        }
        self.sizes(random, bits, &parts, !style.is_fast());
        let data = parts.iter().map(|&(_, size)| bytes(random, size));
        data.collect::<Vec<_>>().concat()
    }
}

/// The first pass of a block in HTJ2K, with random codes. `most` is how many bits there can be.
fn fast_block(random: &mut Random, (width, height): (usize, usize), most: u32) -> Vec<u8> {
    let columns = width.div_ceil(2);
    let (mut values, mut codes, mut runs) = (Vec::new(), Vec::new(), Vec::new());
    let add = |bits: &mut Vec<bool>, value: u32, count: u32| {
        bits.extend((0..count).map(|bit| value >> bit & 1 != 0));
    };
    let rare = pick(random, &[2, 2, 10]);
    let mut above = vec![(0u32, [0u32; 4]); columns + 2];
    for row in 0..height.div_ceil(2) {
        let table = if row == 0 { &FIRST_ROW } else { &OTHER_ROWS };
        let mut squares = vec![(0, [0; 4]); columns + 2];
        for column in (1..=columns).step_by(2) {
            let count = 2.min(columns + 1 - column);
            let mut found = [(0, 1); 2];
            for (at, found) in (column..).zip(&mut found[..count]) {
                let left: u32 = squares[at - 1].0;
                let [a, b, c] = [at - 1, at, at + 1].map(|at| above[at].0);
                let context = if row == 0 {
                    (left & 1 | left >> 1 & 1) + (left >> 2) * 2
                } else {
                    (b >> 1 & 1 | a >> 3)
                        + (left >> 3 | left >> 2 & 1) * 2
                        + (b >> 3 | c >> 1 & 1) * 4
                };
                if context == 0 {
                    runs.push(random.one_in(rare));
                    if !runs[runs.len() - 1] {
                        continue;
                    }
                }
                // Nothing is outside of the block.
                let mut inside = 15;
                if 2 * at > width {
                    inside &= 3;
                }
                if 2 * row + 1 == height {
                    inside &= 5;
                }
                let sizes = [
                    above[at - 1].1[3],
                    above[at].1[1],
                    above[at].1[3],
                    above[at + 1].1[1],
                ];
                let largest = sizes.into_iter().max().unwrap_or(0);
                *found = loop {
                    let index = random.below(128);
                    let code = u32::from(table[(context << 7 | index) as usize]);
                    let there = code >> 4 & 15;
                    let least = match there.count_ones() > 1 && row > 0 {
                        true => largest.saturating_sub(1).max(1),
                        false => 1,
                    };
                    // Each coefficient has at least a bit for its sign.
                    let room = if code & 1 != 0 { 3 } else { 0 };
                    let is_empty = least + code % 2 == 1 && code >> 8 & 15 != 0;
                    let is_inside = there & !inside == 0;
                    if least + room <= most.max(least) && !is_empty && is_inside {
                        squares[at].0 = there;
                        add(&mut codes, index, code >> 1 & 7);
                        break (code, least);
                    }
                };
            }
            let mut sizes = [0; 2];
            let has_size = found.map(|(code, _)| code & 1 != 0);
            let parts = found.map(|(_, least)| {
                let size = loop {
                    let room = pick(random, &[4, 80]);
                    let size = 1 + random.below(room);
                    if least + size <= most.max(least + 1) {
                        break size;
                    }
                };
                let (prefix, suffix, extension) = match size {
                    1 | 2 => (size, 0, 0),
                    3 | 4 => (3, size - 3, 0),
                    5..33 => (5, size - 5, 0),
                    _ => (5, 28 + (size - 33) % 4, (size - 33) / 4),
                };
                (size, prefix, suffix, extension)
            });
            let prefix = |bits: &mut Vec<bool>, prefix: u32| match prefix {
                1 => add(bits, 1, 1),
                2 => add(bits, 2, 2),
                3 => add(bits, 4, 3),
                _ => add(bits, 0, 3),
            };
            let suffix = |bits: &mut Vec<bool>, prefix: u32, suffix: u32| match prefix {
                3 => add(bits, suffix, 1),
                5 => add(bits, suffix, 5),
                _ => {}
            };
            let extension = |bits: &mut Vec<bool>, suffix: u32, extension: u32| {
                add(bits, extension, if suffix >= 28 { 4 } else { 0 });
            };
            if row == 0 && has_size == [true; 2] {
                let is_large = parts.iter().all(|part| part.0 > 2);
                runs.push(is_large);
                if is_large {
                    // Both have 2 less than usual.
                    let parts = parts.map(|part| (part.0 - 2).min(4));
                    let codes = &mut codes;
                    parts.iter().for_each(|&size| prefix(codes, size.min(3)));
                    (parts.iter()).for_each(|&size| suffix(codes, size.min(3), size.max(3) - 3));
                    sizes = parts.map(|size| size + 2);
                } else {
                    let first = parts[0];
                    prefix(&mut codes, first.1);
                    sizes[0] = first.0;
                    if first.1 > 2 {
                        sizes[1] = parts[1].0.min(2);
                        add(&mut codes, sizes[1] - 1, 1);
                        suffix(&mut codes, first.1, first.2);
                        extension(&mut codes, first.2, first.3);
                    } else {
                        let second = parts[1];
                        sizes[1] = second.0;
                        prefix(&mut codes, second.1);
                        suffix(&mut codes, second.1, second.2);
                        extension(&mut codes, second.2, second.3);
                    }
                }
            } else {
                let own = || (0..2).filter(|&at| has_size[at]);
                own().for_each(|at| prefix(&mut codes, parts[at].1));
                own().for_each(|at| suffix(&mut codes, parts[at].1, parts[at].2));
                own().for_each(|at| extension(&mut codes, parts[at].2, parts[at].3));
                own().for_each(|at| sizes[at] = parts[at].0);
            }
            for (at, size) in (column..).zip(sizes).take(count) {
                let (code, least) = found[at - column];
                for part in 0..4 {
                    if squares[at].0 >> part & 1 == 0 {
                        continue;
                    }
                    let count = least + size - (code >> (8 + part) & 1);
                    let value = (0..count).fold(0, |value, _| value << 1 | random.below(2));
                    add(&mut values, value, count);
                    let value = value | (code >> (12 + part) & 1) << count;
                    squares[at].1[part] = 32 - (value | 1).leading_zeros();
                }
            }
        }
        above = squares;
    }

    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    while at < values.len() {
        let size = if out.last() == Some(&0xff) { 7 } else { 8 };
        let bit = |bit: usize| u8::from(*values.get(at + bit).unwrap_or(&true)) << bit;
        out.push((0..size).map(bit).sum());
        at += size;
    }
    if out.last() == Some(&0xff) {
        out.pop();
    }

    let mut bits = BitWriter::default();
    let (mut state, mut zeros) = (0usize, 0);
    for is_set in runs {
        if is_set {
            bits.flag(false);
            bits.put(zeros, RUN_BITS[state]);
            state = state.saturating_sub(1);
            zeros = 0;
        } else {
            zeros += 1;
            if zeros == 1 << RUN_BITS[state] {
                bits.flag(true);
                state = (state + 1).min(12);
                zeros = 0;
            }
        }
    }
    if zeros > 0 {
        bits.flag(true);
    }
    let mut others = pack(&bits);

    // The codes go from the end to the start, behind 12 bits for the size.
    let mut bits = codes.iter().copied();
    let mut next = |count: u32| {
        (0..count)
            .map(|bit| u8::from(bits.next() == Some(true)) << bit)
            .sum::<u8>()
    };
    let mut codes_left = codes.len() as i32;
    let mut first = next(4) << 4 | 15;
    codes_left -= 4;
    let mut carry = None;
    if first & 0x7f == 0x7f {
        // Only three of these bits count, so the last one comes again.
        carry = Some(first >> 7);
        first = 0x7f;
    }
    let mut last = first;
    let mut backward = vec![first];
    while codes_left > 0 || carry.is_some() {
        let had = u32::from(carry.is_some());
        let low = carry.take().unwrap_or(0) | next(7 - had) << had;
        codes_left -= 7 - had as i32;
        let byte = match last > 0x8f && low == 0x7f {
            true => low,
            false => {
                codes_left -= 1;
                low | next(1) << 7
            }
        };
        backward.push(byte);
        last = byte;
    }
    backward.reverse();
    others.extend(backward);
    let size = others.len() + 1;
    let end = others.len() - 1;
    others[end] = others[end] & 0xf0 | (size & 15) as u8;
    others.push((size >> 4) as u8);
    out.extend(others);
    out
}

/// What a picture looks like, and how FFmpeg shows it.
struct Look {
    bits: Vec<u32>,
    scales: Vec<(u32, u32)>,
    /// What files have as the kind of the colors.
    space: u32,
    profile: u16,
}

impl Look {
    fn new(random: &mut Random) -> Look {
        let has_alpha = random.one_in(4);
        let deep = [9, 10, 11, 12, 14, 16];
        let most = match random.one_in(2) {
            true => 1 + random.below(8),
            false => pick(random, &deep),
        };
        let mut look = Look {
            bits: Vec::new(),
            scales: Vec::new(),
            space: 16,
            profile: 0,
        };
        match random.below(4) {
            0 => {
                look.space = 17;
                look.scales = vec![(1, 1)];
            }
            1 => look.scales = vec![(1, 1); 3],
            2 if !has_alpha && random.one_in(4) => {
                look.profile = 3 + random.below(2) as u16;
                look.scales = vec![(1, 1); 3];
                look.bits = vec![12; 3];
                return look;
            }
            _ => {
                look.space = 18;
                let all = [(2, 2), (2, 1), (1, 1), (1, 2), (4, 1), (4, 4)];
                let some = if most > 8 || has_alpha { 3 } else { 6 };
                let scale = pick(random, &all[..some]);
                look.scales = vec![(1, 1), scale, scale];
            }
        }
        if has_alpha {
            look.scales.push((1, 1));
        }
        let bits = look.scales.iter().map(|_| match random.one_in(4) {
            true => 1 + random.below(most),
            false => most,
        });
        look.bits = bits.collect();
        look.bits[0] = most;
        look
    }
}

/// The boxes that files have in front of the picture.
fn boxes(look: &Look, palette: &[u8]) -> Vec<u8> {
    fn one(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let size = (contents.len() as u32 + 8).to_be_bytes();
        [&size, &kind[..], contents].concat()
    }
    // Numbers stand for colors.
    let space = if palette.is_empty() { look.space } else { 16 };
    let mut inside = one(b"colr", &[1, 0, 0, 0, 0, 0, space as u8]);
    if !palette.is_empty() {
        let count = (palette.len() / 3) as u16;
        let head = [&count.to_be_bytes()[..], &[3, 7, 7, 7]].concat();
        inside.extend(one(b"pclr", &[&head, palette].concat()));
    }
    let start = one(b"jP  ", b"\r\n\x87\n");
    [start, one(b"jp2h", &inside), b"\0\0\0\0jp2c".to_vec()].concat()
}

/// What stays the same in all parts of a picture.
struct Picture {
    header: Header,
    style: u8,
    is_whole: bool,
    /// How many layers there are at most, and how many bits blocks have mostly.
    layers: u32,
    noise: u32,
    has_shifts: bool,
    /// There are markers around the headers of packets.
    has_markers: bool,
}

impl Picture {
    /// Segments about how components are stored.
    fn settings(&self, random: &mut Random, is_first: bool) -> Vec<(u8, Vec<u8>)> {
        let count = self.header.channels.len();
        let mut all = Vec::new();
        let coding = |random: &mut Random| {
            let (width, height) = (random.below(5) as u8, random.below(5) as u8);
            let steps = random.below(6) as u8;
            let style = self.style;
            let mut out = vec![steps, width, height, style, self.is_whole.into()];
            let has_precincts = random.one_in(2);
            if has_precincts {
                let size = |random: &mut Random| 2 + random.below(6) as u8;
                out.extend((0..=steps).map(|_| size(random) | size(random) << 4));
            }
            (u8::from(has_precincts), out)
        };
        let steps = |random: &mut Random| {
            let bits = self.header.channels[0].bits;
            let guard = 1 + random.below(3);
            let exponent = |random: &mut Random| bits + random.below(3);
            let kind = match self.is_whole {
                true => 0,
                false => random.below(3),
            };
            let mut out = vec![(guard << 5 | kind) as u8];
            for _ in 0..if kind == 1 { 1 } else { 16 } {
                let (exponent, part) = (exponent(random), random.below(2048));
                match kind {
                    0 => out.push((exponent << 3) as u8),
                    _ => out.extend((exponent << 11 | part).to_be_bytes()[2..].iter()),
                }
            }
            out
        };
        if is_first || random.one_in(4) {
            let (flags, rest) = coding(random);
            let flags = flags | if self.has_markers { 6 } else { 0 };
            // In FFmpeg, the order from component to component is not right for small ones.
            let is_simple = self.header.area.x0 == 0
                && self.header.area.y0 == 0
                && self.header.columns() == 1
                && self.header.tile(1).is_none()
                && self
                    .header
                    .channels
                    .iter()
                    .all(|channel| channel.scale == (1, 1));
            let order = random.below(if is_simple { 5 } else { 4 }) as u8;
            let layers = 1 + random.below(self.layers) as u8;
            let same = self.header.channels.iter();
            let same = count > 2 && same.take(3).all(|channel| channel.scale == (1, 1));
            let mixes = same && random.one_in(2);
            let head = [flags, order, 0, layers, mixes.into()];
            all.push((0x52, [&head[..], &rest].concat()));
        }
        if is_first || random.one_in(4) {
            all.push((0x5c, steps(random)));
        }
        for component in 0..count as u8 {
            if random.one_in(8) {
                let (flags, rest) = coding(random);
                all.push((0x53, [&[component, flags][..], &rest].concat()));
            }
            if random.one_in(8) {
                all.push((0x5d, [&[component][..], &steps(random)].concat()));
            }
        }
        if self.has_shifts && (is_first || random.one_in(4)) {
            // FFmpeg takes that of the first component for some things in all of them.
            let shift = 1 + random.below(8) as u8;
            all.extend((0..count as u8).map(|component| (0x5e, vec![component, 0, shift])));
        }
        if random.one_in(6) {
            let mut orders = Vec::new();
            for _ in 0..1 + random.below(3) {
                let kind = random.below(4) as u8;
                // FFmpeg does not know how far to go in the last order without any level.
                let first_level = if kind == 3 { 0 } else { random.below(3) as u8 };
                let first = random.below(count as u32) as u8;
                let last = first + 1 + random.below(count as u32 - u32::from(first)) as u8;
                let layers = 1 + random.below(self.layers) as u8;
                let last_level = first_level + 1 + random.below(4) as u8;
                orders.extend([first_level, first, 0, layers, last_level, last, kind]);
            }
            // At last everything that is not there yet.
            orders.extend([0, 0, 0, 255, 33, count as u8, random.below(4) as u8]);
            all.push((0x5f, orders));
        }
        all
    }

    /// The packets of a tile: for each one the header and the data.
    fn packets(
        &self,
        random: &mut Random,
        settings: &Settings,
        area: Area,
    ) -> Option<Vec<[Vec<u8>; 2]>> {
        let mut components = Vec::new();
        for (number, channel) in self.header.channels.iter().enumerate() {
            let layout = Layout {
                tile: area,
                scale: channel.scale,
                bits: channel.bits,
                coding: settings.codings[number].value.as_ref()?,
                quantization: settings.quantizations[number].value.as_ref()?,
                shift: settings.shifts[number],
            };
            let component = Component::new(&layout, &mut 100_000).unwrap();
            // FFmpeg has no tiles without samples of a component.
            if component.area.width() == 0 || component.area.height() == 0 {
                return None;
            }
            // There has to be a bit, and values that are not important must not become too large.
            let bands = component.levels.iter().flat_map(|level| &level.bands);
            if bands.map(|band| band.bits).min() < Some(component.shift.max(1)) {
                return None;
            }
            components.push(component);
        }
        let mut plans = HashMap::new();
        let mut out = Vec::new();
        for order in settings.orders() {
            // In FFmpeg, order 2 ends at the first level that has no packets at all.
            let has_packets = |level| {
                let order = Order {
                    first_level: level,
                    last_level: level + 1,
                    ..order
                };
                !groups(&components, area, &order).is_empty()
            };
            let mut levels = (order.first_level..order.last_level.min(33)).map(has_packets);
            if order.kind == 2 && levels.by_ref().any(|has| !has) && levels.any(|has| has) {
                return None;
            }
            for places in groups(&components, area, &order) {
                for layer in 0..order.layers {
                    for &place in &places {
                        let (number, level, index) = place;
                        let component = &components[number];
                        let style = component.coding.style;
                        let (next, plans) = plans.entry(place).or_insert_with(|| {
                            let level = &component.levels[level];
                            let groups = level.groups(&component.coding, index);
                            let groups = groups.iter().zip(&level.bands).map(|(group, band)| {
                                let bits = band.bits + component.shift;
                                let layers = settings.layers;
                                GroupPlan::new(random, group, bits, layers, style, self.noise)
                            });
                            (0, groups.collect::<Vec<_>>())
                        });
                        if layer < *next {
                            continue;
                        }
                        *next = layer + 1;
                        let is_last = layer + 1 == settings.layers;
                        out.push(write_packet(random, plans, layer, style, is_last));
                    }
                }
            }
        }
        Some(out)
    }
}

/// Writes a packet, and returns its header and its data.
fn write_packet(
    random: &mut Random,
    plans: &mut [GroupPlan],
    layer: u32,
    style: Style,
    is_last: bool,
) -> [Vec<u8>; 2] {
    let (mut bits, mut data) = (BitWriter::default(), Vec::new());
    let blocks = || plans.iter().flat_map(|group| &group.blocks);
    let has_new = blocks().any(|block| block.first_layer == layer);
    let has_old = blocks().any(|block| block.first_layer < layer && block.passes > 0);
    let must_go_on = blocks().any(|block| block.needed(is_last) > 0);
    if !has_new && !must_go_on && random.one_in(if has_old { 8 } else { 2 }) {
        return [vec![0], data];
    }
    bits.flag(true);
    for group in plans {
        for (index, block) in group.blocks.iter_mut().enumerate() {
            let is_new = block.first_layer == layer;
            if block.first_layer < layer {
                let is_there = block.needed(is_last) > 0 || block.passes > 0 && !random.one_in(4);
                bits.flag(is_there);
                if !is_there {
                    continue;
                }
            } else {
                group.layers.write(&mut bits, index, layer + 1);
                if !is_new {
                    continue;
                }
                group.skipped.write(&mut bits, index, block.skipped + 1);
            }
            data.extend(block.write(random, &mut bits, style, is_last));
        }
    }
    let mut header = pack(&bits);
    if header.last() == Some(&0xff) {
        header.push(0);
    }
    [header, data]
}

/// Writes a picture, or nothing if FFmpeg could not read it.
fn write_picture(random: &mut Random, look: &Look) -> Option<((usize, usize), Vec<u8>)> {
    let size = [1 + random.below(90), 1 + random.below(70)];
    // Otherwise small components could lack a column.
    let start = match random.one_in(2) {
        true => [0, 0],
        false => [4 * random.below(12), 4 * random.below(12)],
    };
    let end = [start[0] + size[0], start[1] + size[1]];
    let first = start.map(|start| start - random.below(start.min(9) + 1));
    let tile = [0, 1].map(|side| {
        let whole = end[side] - first[side];
        let least = start[side] - first[side] + 1;
        match random.one_in(2) {
            true => whole + random.below(50),
            false => (whole / (1 + random.below(3)) + random.below(5)).max(least),
        }
    });
    let mut contents = look.profile.to_be_bytes().to_vec();
    for pair in [end, start, tile, first] {
        contents.extend(pair.iter().flat_map(|side| side.to_be_bytes()));
    }
    contents.extend((look.bits.len() as u16).to_be_bytes());
    for (bits, scale) in look.bits.iter().zip(&look.scales) {
        let sign = u8::from(random.one_in(5)) << 7;
        contents.extend([sign | (bits - 1) as u8, scale.0 as u8, scale.1 as u8]);
    }

    let is_fast = random.one_in(3);
    let style = match (is_fast, random.one_in(2)) {
        (true, is_mixed) => 0x40 | u8::from(is_mixed) << 7 | pick(random, &[0, 8]),
        (false, true) => random.below(32) as u8,
        (false, false) => 0,
    };
    let header = Header::read(&contents).unwrap();
    let picture = Picture {
        header,
        style,
        is_whole: random.one_in(2),
        layers: 1 + random.below(5),
        noise: 1 + random.below(9),
        has_shifts: random.one_in(5),
        has_markers: random.one_in(2),
    };
    let mut out = vec![0xff, 0x4f];
    segment(&mut out, 0x51, &contents);
    if is_fast {
        // It can have everything that there is.
        let flags = u16::from(style >> 6) << 14 | 1 << 12 | 1 << 11 | 1 << 5;
        let flags = flags.to_be_bytes();
        segment(&mut out, 0x50, &[0, 2, 0, 0, flags[0], flags[1]]);
    }
    let mut settings = Settings::new(look.bits.len());
    for (marker, contents) in picture.settings(random, true) {
        settings.read(marker, &contents).unwrap();
        segment(&mut out, marker, &contents);
    }

    // 1 if all headers of packets come first, 2 if they come first in each tile.
    let place = pick(random, &[0, 0, 1, 2]);
    let (mut headers, mut tiles) = (Vec::new(), Vec::new());
    for (number, area) in (0..).map_while(|number| Some((number, picture.header.tile(number)?))) {
        let mut settings = settings.for_tile();
        let mut head = Vec::new();
        if random.one_in(3) {
            for (marker, contents) in picture.settings(random, false) {
                settings.read(marker, &contents).unwrap();
                segment(&mut head, marker, &contents);
            }
        }
        let count = if place == 0 { 1 + random.below(3) } else { 1 };
        let mut parts = vec![Vec::new(); count as usize];
        let mut own = Vec::new();
        let packets = picture.packets(random, &settings, area)?;
        for (index, [mut header, data]) in packets.iter().cloned().enumerate() {
            let part = &mut parts[index * count as usize / packets.len()];
            if picture.has_markers {
                part.extend([0xff, 0x91, 0, 4]);
                part.extend((index as u16).to_be_bytes());
                header.extend([0xff, 0x92]);
            }
            let to = if place == 0 { &mut *part } else { &mut own };
            to.extend(header);
            part.extend(data);
        }
        if place == 1 {
            headers.extend((own.len() as u32).to_be_bytes());
            headers.extend(&own);
        } else if place == 2 {
            for (index, part) in own.chunks(1 + random.below(3000) as usize).enumerate() {
                segment(&mut head, 0x61, &[&[index as u8], part].concat());
            }
        }
        for (index, part) in parts.into_iter().enumerate() {
            tiles.push((number, index, std::mem::take(&mut head), part));
        }
    }
    for (index, part) in headers.chunks(20000).enumerate() {
        segment(&mut out, 0x60, &[&[index as u8], part].concat());
    }
    if random.one_in(2) {
        // The parts of tiles can be mixed.
        tiles.sort_by_key(|tile| tile.1);
    }
    let count = tiles.len();
    for (at, (number, index, head, data)) in tiles.into_iter().enumerate() {
        let is_last = at == count - 1 && random.one_in(3);
        let size = match is_last {
            true => 0,
            false => 14 + head.len() + data.len(),
        };
        let mut start = (number as u16).to_be_bytes().to_vec();
        start.extend((size as u32).to_be_bytes());
        start.extend([index as u8, 0]);
        segment(&mut out, 0x90, &start);
        out.extend(head);
        segment(&mut out, 0x93, &[]);
        out.extend(data);
    }
    out.extend([0xff, 0xd9]);
    let size = picture.header.component(0);
    Some(((size.width(), size.height()), out))
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_jpeg2000_matches_ffmpeg() {
    for_each_seed("jpeg2000.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let look = Look::new(random);
        let (size, mut picture) = loop {
            if let Some(picture) = write_picture(random, &look) {
                break picture;
            }
        };
        let mut palette = Vec::new();
        if look.bits == [8] && random.one_in(2) {
            let count = 1 + random.below(256) as usize;
            palette = (0..3 * count).map(|_| random.below(256) as u8).collect();
        }
        let is_usual = look.space == 16 && look.bits.len() > 2 || look.bits.len() < 3;
        if !palette.is_empty() || !is_usual || random.one_in(3) {
            picture = [boxes(&look, &palette), picture].concat();
        }
        let file = avi(*b"MJ2C", size, &[], &[picture.clone()]);
        fs::write(path, &file).unwrap();
        let mut decoder = Decoder::with_threads(Codec::Jpeg2000, 1 + seed as usize % 2);
        decoder
            .decode(&picture, None)
            .unwrap_or_else(|error| panic!("seed {seed}: {error}"));
        let frame = decoder.next_frame().unwrap();

        // Without the first option FFmpeg would use whole numbers for everything.
        let options = ["-flags", "-bitexact", "-cpuflags", "0", "-c:v", "jpeg2000"];
        let mut expected = ffmpeg(path, &options);
        let bits = frame.bit_depth(0);
        let count = frame.plane_count();
        let is_rgb = frame.color().matrix == 0;
        // FFmpeg makes 16 bits of some.
        let mut shift = 0;
        if !palette.is_empty() {
            let (numbers, colors) = expected.split_at(size.0 * size.1);
            let planes = [1, 0, 2].map(|color| {
                let color = move |&number| colors[4 * usize::from(number) + color];
                numbers.iter().map(color)
            });
            expected = planes.into_iter().flatten().collect();
        } else if is_rgb || count < 3 {
            let places = if is_rgb {
                &[1, 2, 0, 3][..count]
            } else {
                &[0, 1][..count]
            };
            let bytes = if bits > 8 { 2 } else { 1 };
            let pixels = expected.chunks_exact(count * bytes);
            let planes = places.iter().map(|&place| {
                let pixels = pixels.clone();
                pixels.flat_map(move |pixel| &pixel[place * bytes..][..bytes])
            });
            expected = planes.flatten().copied().collect();
            if bits > 8 && count != 2 {
                shift = 16 - bits;
            }
        }
        if shift > 0 {
            for sample in expected.as_chunks_mut::<2>().0 {
                *sample = (u16::from_le_bytes(*sample) >> shift).to_le_bytes();
            }
        }
        (vec![frame], expected)
    });
}

/// Two fields in a packet are two frames.
#[test]
fn packets_can_have_two_pictures() {
    let random = &mut Random::new(7);
    let look = Look {
        bits: vec![8],
        scales: vec![(1, 1)],
        space: 17,
        profile: 0,
    };
    // The last tile must not go on to the end of the packet.
    let is_open = |picture: &[u8]| {
        let mut heads = picture.windows(10);
        heads.any(|head| head[..4] == [0xff, 0x90, 0, 10] && head[6..] == [0; 4])
    };
    let mut pictures = (0..100).filter_map(|_| write_picture(random, &look));
    let mut picture = || pictures.find(|(_, picture)| !is_open(picture)).unwrap().1;
    let pictures = [picture(), picture()];
    let frames = decode(Codec::Jpeg2000, &pictures.concat());
    let single = pictures.map(|picture| raw(&decode(Codec::Jpeg2000, &picture)[0]));
    assert_eq!([raw(&frames[0]), raw(&frames[1])], single);
}
