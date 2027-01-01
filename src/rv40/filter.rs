//! Smooths the edges of blocks.

use super::Info;
use super::tables::*;
use crate::picture::{Picture, Plane};

/// Smooths the edges in a row of macroblocks. The row below has to be decoded already, but not
/// smoothed.
pub fn filter_row(
    picture: &mut Picture<u8>,
    infos: &mut [Info],
    (width, height): (usize, usize),
    row: usize,
    is_third: bool,
    is_small: bool,
) {
    for info in &mut infos[row * width..][..width] {
        if info.kind.is_intra() || info.kind.has_means() {
            info.edges = 0xffff;
            if !is_third {
                info.luma = 0xffff;
            }
        }
        if info.kind.is_intra() {
            info.chroma = 0xff;
        }
    }
    let mut filter = RowFilter {
        picture,
        infos,
        width,
        height,
        row,
    };
    match is_third {
        true => filter.filter_3(),
        false => (0..width).for_each(|x| filter.filter_4(x, is_small)),
    }
}

struct RowFilter<'a> {
    picture: &'a mut Picture<u8>,
    infos: &'a [Info],
    /// The size in macroblocks.
    width: usize,
    height: usize,
    row: usize,
}

/// A bit for each 4x4 block that is coded, or that has an edge, in macroblocks and next to them.
struct Blocks {
    /// How many blocks there are in a row and in a column.
    size: usize,
    this: u32,
    other: u32,
}

impl Blocks {
    fn has(&self, x: usize, y: usize) -> bool {
        self.this >> (y * self.size + x) & 1 == 1
    }

    fn other_has(&self, x: usize, y: usize) -> bool {
        self.other >> (y * self.size + x) & 1 == 1
    }
}

impl RowFilter<'_> {
    /// The filter of RealVideo 3: first all edges between columns, then those between rows.
    fn filter_3(&mut self) {
        for is_down in [false, true] {
            for x in 0..self.width {
                let index = self.row * self.width + x;
                let this = self.infos[index];
                let has_other = if is_down { self.row > 0 } else { x > 0 };
                let back = if is_down { self.width } else { 1 };
                let other = has_other.then(|| self.infos[index - back]);
                let limit = |info: Info| i32::from(FILTER_LIMITS_3[usize::from(info.quant)]);
                let limits = (limit(this), other.map_or(0, limit));
                let other = other.unwrap_or_default();
                for plane in 0..3 {
                    let coded = |info: Info| match plane {
                        0 => info.edges.into(),
                        _ => u32::from(info.chroma) >> (4 * (plane - 1)) & 15,
                    };
                    let size = if plane == 0 { 4 } else { 2 };
                    let blocks = Blocks {
                        size,
                        this: coded(this),
                        other: coded(other),
                    };
                    let plane = &mut self.picture.planes[plane];
                    let stride = plane.width;
                    let first = 4 * size * (self.row * stride + x);
                    for block in 0..size * size {
                        let (x, y) = (block % size, block / size);
                        let (along, across) = if is_down { (x, y) } else { (y, x) };
                        if across == 0 && !has_other {
                            continue;
                        }
                        let place = |across| {
                            if is_down {
                                (along, across)
                            } else {
                                (across, along)
                            }
                        };
                        let (before_x, before_y) =
                            place(if across == 0 { size } else { across } - 1);
                        let limit = if blocks.has(x, y) {
                            limits.0
                        } else if across == 0 && blocks.other_has(before_x, before_y) {
                            limits.1
                        } else if across > 0 && blocks.has(before_x, before_y) {
                            limits.0
                        } else {
                            0
                        };
                        if limit > 0 {
                            let at = first + 4 * (y * stride + x);
                            let steps = if is_down { (stride, 1) } else { (1, stride) };
                            smooth_3(&mut plane.samples, at, steps, limit);
                        }
                    }
                }
            }
        }
    }

    /// The filter of RealVideo 4, which goes from one macroblock to the next.
    fn filter_4(&mut self, x: usize, is_small: bool) {
        let (row, width) = (self.row, self.width);
        let index = row * width + x;
        let this = self.infos[index];
        let quant = usize::from(this.quant);
        let is_strong = |info: Info| info.kind.is_intra() || info.kind.has_means();
        let clip = |info: Info| i32::from(CLIPS[usize::from(is_strong(info))][quant]);
        let none = Info {
            kind: this.kind,
            ..Info::default()
        };
        let at = |exists: bool, index: usize| if exists { self.infos[index] } else { none };
        let has_below = row + 1 < self.height;
        let above = at(row > 0, index.wrapping_sub(width));
        let left = at(x > 0, index.wrapping_sub(1));
        let below = at(has_below, index + width);
        let strength = Strength {
            alpha: ALPHAS[quant].into(),
            beta: BETAS[quant].into(),
            beta_2: 0,
        };
        let sides = Sides {
            clips: [clip(this), clip(above), clip(left)],
            is_strong_above: is_strong(this) || is_strong(above),
            is_strong_left: is_strong(this) || is_strong(left),
            has_above: row > 0,
            has_left: x > 0,
            // The macroblock below does the edge itself if it is a strong one.
            has_below: has_below && !is_strong(this) && !is_strong(below),
        };

        let marked = u32::from(this.edges) | u32::from(below.edges) << 16;
        let luma = Edges {
            size: 4,
            marked,
            left: left.edges.into(),
            above: above.edges.into(),
            down: marked | u32::from(this.luma) << 4 | u32::from(above.luma) >> 12,
            right: marked | u32::from(this.luma) << 1 & 0xeeee | u32::from(left.luma) >> 3 & 0x1111,
        };
        let strength = Strength {
            beta_2: strength.beta * if is_small { 4 } else { 3 },
            ..strength
        };
        filter_edges(
            &mut self.picture.planes[0],
            (x, row),
            &luma,
            &sides,
            strength,
        );
        let strength = Strength {
            beta_2: 3 * strength.beta,
            ..strength
        };
        for plane in 0..2 {
            let coded = |info: Info| u32::from(info.chroma) >> (4 * plane) & 15;
            let marked = coded(this) | coded(below) << 4;
            let chroma = Edges {
                size: 2,
                marked,
                left: coded(left),
                above: coded(above),
                down: marked | coded(this) << 2 | coded(above) >> 2,
                right: marked | coded(this) << 1 & 0b1010 | coded(left) >> 1 & 0b0101,
            };
            let plane = &mut self.picture.planes[1 + plane];
            filter_edges(plane, (x, row), &chroma, &sides, strength);
        }
    }
}

/// What is known of a macroblock and those around it.
struct Sides {
    /// How much samples may change in this one, the one above and the one to the left.
    clips: [i32; 3],
    is_strong_above: bool,
    is_strong_left: bool,
    has_above: bool,
    has_left: bool,
    has_below: bool,
}

/// Bits for the 4x4 blocks of a macroblock, row by row. Those of the one below come after them.
struct Edges {
    /// How many blocks there are in a row.
    size: usize,
    /// The blocks that samples may change more in.
    marked: u32,
    /// The same for the macroblocks around.
    left: u32,
    above: u32,
    /// The blocks with an edge above that is filtered.
    down: u32,
    /// The same for the edge to the left.
    right: u32,
}

#[derive(Clone, Copy)]
struct Strength {
    alpha: i32,
    beta: i32,
    beta_2: i32,
}

fn filter_edges(
    plane: &mut Plane<u8>,
    (mb_x, mb_y): (usize, usize),
    edges: &Edges,
    sides: &Sides,
    strength: Strength,
) {
    let size = edges.size;
    let stride = plane.width;
    let first = 4 * size * (mb_y * stride + mb_x);
    let is_chroma = size == 2;
    let has = |bits: u32, block: usize| bits >> block & 1 == 1;
    let clip = |is_marked: bool, side: usize| if is_marked { sides.clips[side] } else { 0 };
    for block in 0..size * size {
        let (x, y) = (block % size, block / size);
        let at = first + 4 * (y * stride + x);
        let own = clip(has(edges.marked, block), 0);
        // Where the pattern starts that is added to strong edges.
        let (pattern_x, pattern_y) = match is_chroma {
            true => (8 * x, 8 * y),
            false if y == 0 => (4 * x, 4 * x),
            false => (4 * y + x, 4 * y + x),
        };
        let samples = &mut plane.samples;
        let mut filter = |at, is_down, pattern, limits, is_strong| {
            let steps = if is_down { (stride, 1) } else { (1, stride) };
            let edge = Edge {
                at,
                steps,
                pattern,
                limits,
                is_strong,
                is_chroma,
            };
            edge.filter(samples, strength);
        };
        let next = block + size;
        if has(edges.down, next) && (y + 1 < size || sides.has_below) {
            let below = clip(has(edges.marked, next), 0);
            filter(at + 4 * stride, true, pattern_x, (own, below), false);
        }
        let has_left = has(edges.right, block) && (x > 0 || sides.has_left);
        let is_strong = x == 0 && sides.is_strong_left;
        let left = match x {
            0 => clip(has(edges.left, block + size - 1), 2),
            _ => clip(has(edges.marked, block - 1), 0),
        };
        if has_left && !is_strong {
            filter(at, false, pattern_y, (left, own), false);
        }
        if y == 0 && has(edges.down, block) && sides.has_above && sides.is_strong_above {
            let above = clip(has(edges.above, block + size * (size - 1)), 1);
            filter(at, true, pattern_x, (above, own), true);
        }
        if has_left && is_strong {
            filter(at, false, pattern_y, (left, own), true);
        }
    }
}

/// Smooths four rows or columns of an edge in RealVideo 3.
fn smooth_3(samples: &mut [u8], at: usize, (across, along): (usize, usize), limit: i32) {
    for i in 0..4 {
        let at = at + i * along;
        let sample = |place: usize| i32::from(samples[place]);
        let (before, after) = (sample(at - across), sample(at));
        let outer = sample(at - 2 * across) - sample(at + across);
        let change = (outer - 4 * (before - after)) >> 3;
        let change = change.clamp(-limit, limit);
        samples[at - across] = (before + change).clamp(0, 255) as u8;
        samples[at] = (after - change).clamp(0, 255) as u8;
    }
}

/// Four samples on both sides of an edge in RealVideo 4.
struct Edge {
    /// The first sample after the edge.
    at: usize,
    /// The distances between samples across the edge and along it.
    steps: (usize, usize),
    pattern: usize,
    /// How much samples may change before and after the edge.
    limits: (i32, i32),
    is_strong: bool,
    is_chroma: bool,
}

impl Edge {
    fn filter(&self, samples: &mut [u8], strength: Strength) {
        let (across, along) = self.steps;
        // How much samples differ in all four lines together.
        let difference = |from: usize, to: usize| {
            let start = self.at - 4 * across;
            let sum: i32 = (0..4)
                .map(|i| {
                    let line = start + i * along;
                    i32::from(samples[line + to * across])
                        - i32::from(samples[line + from * across])
                })
                .sum();
            sum.abs()
        };
        let before = difference(3, 2) < 4 * strength.beta;
        let after = difference(4, 5) < 4 * strength.beta;
        if !before && !after {
            return;
        }
        let limit =
            i32::from(before) + i32::from(after) + ((self.limits.0 + self.limits.1) >> 1) + 1;
        let is_smooth = self.is_strong
            && before
            && after
            && difference(1, 2) < strength.beta_2
            && difference(6, 5) < strength.beta_2;
        for i in 0..4 {
            let at = self.at + i * along;
            if is_smooth {
                self.smooth(samples, at, i, strength.alpha, limit);
            } else {
                self.change(samples, at, (before, after), strength, limit);
            }
        }
    }

    fn change(
        &self,
        samples: &mut [u8],
        at: usize,
        (before, after): (bool, bool),
        strength: Strength,
        limit: i32,
    ) {
        let step = self.steps.0;
        let line: [i32; 6] = std::array::from_fn(|i| samples[at + i * step - 3 * step].into());
        let [p2, p1, p0, q0, q1, q2] = line;
        let both = before && after;
        let difference = q0 - p0;
        let size = (strength.alpha * difference.abs()) >> 7;
        if difference == 0 || size > if both { 2 } else { 3 } {
            return;
        }
        let shift = u32::from(!both);
        let (limit, limits) = (
            limit >> shift,
            (self.limits.0 >> shift, self.limits.1 >> shift),
        );
        let outer = if both { p1 - q1 } else { 0 };
        let change = ((4 * difference + outer + 4) >> 3).clamp(-limit, limit);
        samples[at - step] = (p0 + change).clamp(0, 255) as u8;
        samples[at] = (q0 - change).clamp(0, 255) as u8;
        if before && (p1 - p2).abs() <= strength.beta {
            let change = (p1 - p0 + p1 - p2 - change) >> 1;
            let change = change.clamp(-limits.0, limits.0);
            samples[at - 2 * step] = (p1 - change).clamp(0, 255) as u8;
        }
        if after && (q1 - q2).abs() <= strength.beta {
            let change = (q1 - q0 + q1 - q2 + change) >> 1;
            let change = change.clamp(-limits.1, limits.1);
            samples[at + step] = (q1 - change).clamp(0, 255) as u8;
        }
    }

    fn smooth(&self, samples: &mut [u8], at: usize, i: usize, alpha: i32, limit: i32) {
        let step = self.steps.0;
        let mut line: [i32; 8] = std::array::from_fn(|i| samples[at + i * step - 4 * step].into());
        let difference = (line[4] - line[3]).abs();
        if difference == 0 {
            return;
        }
        let size = (alpha * difference) >> 7;
        if size > 1 {
            return;
        }
        let round = [0, 1].map(|side| i32::from(DITHERS[side][self.pattern + i]));
        let limited = |value: i32, old: i32| match size {
            0 => value,
            _ => value.clamp(old - limit, old + limit),
        };
        let mean = |values: [i32; 5], round: i32| {
            let [a, b, c, d, e] = values;
            (25 * (a + e) + 26 * (b + c + d) + round) >> 7
        };
        let [_, p2, p1, p0, q0, q1, q2, _] = line;
        line[3] = limited(mean([p2, p1, p0, q0, q1], round[0]), p0);
        line[4] = limited(mean([p1, p0, q0, q1, q2], round[1]), q0);
        line[2] = limited(mean([line[0], p2, p1, line[3], q0], round[0]), p1);
        line[5] = limited(mean([p0, line[4], q1, q2, line[7]], round[1]), q1);
        if !self.is_chroma {
            let outer = |near: i32, next: i32, old: i32, far: i32| {
                (25 * near + 26 * next + 51 * old + 26 * far + 64) >> 7
            };
            line[1] = outer(line[3], line[2], p2, line[0]);
            line[6] = outer(line[4], line[5], q2, line[7]);
        }
        for (i, value) in line.into_iter().enumerate() {
            samples[at + i * step - 4 * step] = value.clamp(0, 255) as u8;
        }
    }
}
