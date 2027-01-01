//! Prediction from the samples around a block.

use std::array;

use crate::picture::Plane;

/// How far each mode goes to the side for 32 samples.
const ANGLES: [usize; 9] = [0, 2, 5, 9, 13, 17, 21, 26, 32];

/// The other way around: how far to go on the other side for one sample, times 256.
const INVERSE_ANGLES: [usize; 9] = [0, 4096, 1638, 910, 630, 482, 390, 315, 256];

/// The samples above and to the left. The first one of each is the one in the corner. After those
/// next to the block there are as many more.
pub struct Around {
    above: [u8; 129],
    left: [u8; 129],
    has_above: bool,
    has_left: bool,
}

/// Where a block is.
#[derive(Clone, Copy)]
pub struct Place {
    pub x: usize,
    pub y: usize,
    pub size: usize,
}

impl Place {
    /// Whether the samples to the right of those above are known. `width` is that of the plane.
    /// `scale` is 2 in the planes that have half the size.
    fn has_right(self, width: usize, scale: usize) -> bool {
        let [x, y] = [self.x, self.y].map(|at| at * scale % 64 / (self.size * scale));
        self.y > 0 && self.x + 2 * self.size <= width && ones(x) & y == 0
    }

    fn has_below(self, height: usize, scale: usize) -> bool {
        let [x, y] = [self.x, self.y].map(|at| (63 - at * scale % 64) / (self.size * scale));
        self.x > 0 && self.y + 2 * self.size <= height && ones(x) & y != 0
    }
}

/// Keeps only the ones at the end.
fn ones(number: usize) -> usize {
    (1 << number.trailing_ones()) - 1
}

impl Around {
    pub fn new(plane: &Plane<u8>, place: Place, scale: usize) -> Around {
        let Place { x, y, size } = place;
        let mut around = Around {
            above: [128; 129],
            left: [128; 129],
            has_above: y > 0,
            has_left: x > 0,
        };
        let stride = plane.width;
        let start = y * stride + x;
        if y > 0 {
            let above = &plane.samples[start - stride..];
            around.above[1..=size].copy_from_slice(&above[..size]);
            let more = size + 1..=2 * size;
            match place.has_right(plane.width, scale) {
                true => around.above[more].copy_from_slice(&above[size..2 * size]),
                false => around.above[more].fill(above[size - 1]),
            }
        }
        if x > 0 {
            let has_below = place.has_below(plane.height, scale);
            let count = if has_below { 2 * size } else { size };
            let rows = plane.samples[start - 1..].iter().step_by(stride);
            for (sample, &left) in around.left[1..=count].iter_mut().zip(rows) {
                *sample = left;
            }
            if !has_below {
                let last = around.left[size];
                around.left[size + 1..=2 * size].fill(last);
            }
        }
        if x > 0 && y > 0 {
            let corner = plane.samples[start - stride - 1];
            around.above[0] = corner;
            around.left[0] = corner;
        }
        around
    }
}

/// Samples along one side. There are 32 before the one next to the first of the block.
type Side = [u8; 96];

/// Smooths `count` samples, but not the first and last one.
fn smooth(side: &mut Side, samples: &[u8], count: usize) {
    let output = &mut side[32..][..count];
    output.copy_from_slice(&samples[..count]);
    for (output, samples) in output[1..].iter_mut().zip(samples[..count].windows(3)) {
        let [a, b, c] = array::from_fn(|i| u16::from(samples[i]));
        *output = ((a + 2 * b + c + 2) >> 2) as u8;
    }
}

/// Goes from one sample to another in 32 steps.
fn ramp(side: &mut [u8], first: u8, last: u8) {
    let (first, last) = (i32::from(first), i32::from(last));
    for (step, sample) in (0..).zip(side) {
        *sample = (((32 - step) * first + step * last + 16) >> 5) as u8;
    }
}

/// Prepares the samples for modes that only need one side and go away from the corner.
fn away(around: &[u8; 129], size: usize, more: usize) -> Side {
    let mut side = [0; 96];
    if size <= 16 {
        smooth(&mut side, &around[1..], size + more);
    } else {
        ramp(&mut side[32..64], around[1], around[33]);
        ramp(&mut side[64..][..more], around[32], around[64]);
    }
    side
}

/// Prepares those for modes that go past the corner, so they need the other side too.
fn across(around: [&[u8; 129]; 2], size: usize, more: usize, inverse: usize) -> Side {
    let [mut side, other] = around.map(|around| {
        let mut side = [0; 96];
        if size <= 16 {
            side[31..][..=size].copy_from_slice(&around[..=size]);
        } else {
            side[31] = around[0];
            ramp(&mut side[32..64], around[0], around[32]);
        }
        side
    });
    for step in 1..more {
        side[31 - step] = other[31 + ((128 + step * inverse) >> 8)];
    }
    side
}

/// Gives the samples of row `line` of the block, which moves along the side by `angle` / 32 in
/// each row.
fn line(side: &Side, line: usize, angle: i32, output: &mut [u8]) {
    let sum = (line as i32 + 1) * angle;
    let start = ((sum >> 5) + 32) as usize;
    let part = (sum & 31) as u16;
    if part == 0 {
        output.copy_from_slice(&side[start..][..output.len()]);
        return;
    }
    for (output, pair) in output.iter_mut().zip(side[start..].windows(2)) {
        let [a, b] = [pair[0], pair[1]].map(u16::from);
        *output = (((32 - part) * a + part * b + 16) >> 5) as u8;
    }
}

/// Predicts a block with one of 35 modes. Blocks of luma get smooth edges in some of them.
pub fn predict(
    plane: &mut Plane<u8>,
    place: Place,
    around: &Around,
    mode: usize,
    has_smooth_edges: bool,
) {
    let size = place.size;
    let stride = plane.width;
    let samples = &mut plane.samples[place.y * stride + place.x..];
    let rows = samples.chunks_mut(stride).take(size);
    let rows = rows.map(|row| &mut row[..size]);
    let Around { above, left, .. } = around;
    let more = |angle: usize| (size * angle).div_ceil(32);
    // Modes up to 17 look to the left.
    let (side, angle) = match mode {
        0 => return slope(rows, around, size),
        1 => return mean(rows, around, size, has_smooth_edges),
        2..=10 => {
            let angle = ANGLES[10 - mode];
            (away(left, size, more(angle)), angle as i32)
        }
        11..=17 => {
            let angle = ANGLES[mode - 10];
            let inverse = INVERSE_ANGLES[mode - 10];
            let side = across([left, above], size, more(angle), inverse);
            (side, -(angle as i32))
        }
        18..=25 => {
            let angle = ANGLES[26 - mode];
            let inverse = INVERSE_ANGLES[26 - mode];
            let side = across([above, left], size, more(angle), inverse);
            (side, -(angle as i32))
        }
        _ => {
            let angle = ANGLES[mode - 26];
            (away(above, size, more(angle)), angle as i32)
        }
    };
    let edge = |sample: u8, other: u8, corner: u8| {
        let change = (i16::from(other) - i16::from(corner)) >> 1;
        (i16::from(sample) + change).clamp(0, 255) as u8
    };
    if mode >= 18 {
        for (y, row) in rows.enumerate() {
            line(&side, y, angle, row);
            if mode == 26 && has_smooth_edges {
                row[0] = edge(row[0], left[y + 1], left[0]);
            }
        }
        return;
    }
    let mut columns = [[0; 32]; 32];
    for (x, column) in columns[..size].iter_mut().enumerate() {
        line(&side, x, angle, &mut column[..size]);
    }
    for (y, row) in rows.enumerate() {
        for (sample, column) in row.iter_mut().zip(&columns) {
            *sample = column[y];
        }
        if mode == 10 && y == 0 && has_smooth_edges {
            for (sample, &other) in row.iter_mut().zip(&above[1..]) {
                *sample = edge(*sample, other, above[0]);
            }
        }
    }
}

/// Goes from the samples around the block to those after the next corners.
fn slope<'a>(rows: impl Iterator<Item = &'a mut [u8]>, around: &Around, size: usize) {
    let Around { above, left, .. } = around;
    let below = i32::from(left[size + 1]);
    let right = i32::from(above[size + 1]);
    let whole = size as i32;
    let shift = size.ilog2() + 1;
    for ((down, row), &left) in (1..).zip(rows).zip(&left[1..]) {
        let left = i32::from(left);
        for ((along, sample), &above) in (1..).zip(row).zip(&above[1..]) {
            let above = i32::from(above);
            let sum =
                (whole - along) * left + along * right + (whole - down) * above + down * below;
            *sample = ((sum + whole) >> shift) as u8;
        }
    }
}

fn mean<'a>(
    rows: impl Iterator<Item = &'a mut [u8]>,
    around: &Around,
    size: usize,
    has_smooth_edges: bool,
) {
    let sum = |samples: &[u8]| samples[1..=size].iter().map(|&s| usize::from(s)).sum();
    let (above, left): (usize, usize) = (sum(&around.above), sum(&around.left));
    let mean = match (around.has_above, around.has_left) {
        (false, false) => 128,
        (true, true) => (above + left + size) / (2 * size),
        (true, false) => (above + size / 2) / size,
        (false, true) => (left + size / 2) / size,
    };
    let has_smooth_edges = has_smooth_edges && around.has_above && around.has_left;
    let edge = |other: u8| ((usize::from(other) + 3 * mean + 2) >> 2) as u8;
    for (y, row) in rows.enumerate() {
        row.fill(mean as u8);
        if !has_smooth_edges {
            continue;
        }
        if y > 0 {
            row[0] = edge(around.left[y + 1]);
            continue;
        }
        for (sample, &other) in row.iter_mut().zip(&around.above[1..]) {
            *sample = edge(other);
        }
        let corner = usize::from(around.above[1]) + usize::from(around.left[1]);
        row[0] = ((corner + 2 * mean + 2) >> 2) as u8;
    }
}
