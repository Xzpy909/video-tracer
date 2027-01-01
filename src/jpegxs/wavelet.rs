//! Puts components back together from their bands. Each step takes a small picture and the details
//! that it lacks.

use crate::parallel::for_each;

/// Samples in rows. There can be more of them in a row than are used.
pub(super) struct Grid {
    pub samples: Vec<i32>,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Grid {
    pub fn row(&self, y: usize) -> &[i32] {
        &self.samples[y * self.stride..][..self.width]
    }
}

/// How many pairs of rows a thread takes at a time.
const PAIRS: usize = 32;

/// What to take from a sample of the small picture, with the details on both sides.
#[inline(always)]
fn even(low: i32, before: i32, after: i32) -> i32 {
    low.wrapping_sub(before.wrapping_add(after).wrapping_add(2) >> 2)
}

/// What to add to a detail, with the samples on both sides.
#[inline(always)]
fn odd(high: i32, before: i32, after: i32) -> i32 {
    high.wrapping_add(before.wrapping_add(after) >> 1)
}

/// Puts a row together. `room` is for the samples at even places.
fn merge_row(low: &[i32], high: &[i32], to: &mut [i32], room: &mut Vec<i32>) {
    let (Some(&first), Some(&last)) = (high.first(), high.last()) else {
        to.copy_from_slice(low);
        return;
    };
    room.clear();
    room.push(even(low[0], first, first));
    let pairs = high.iter().zip(&high[1..]);
    room.extend((low[1..].iter().zip(pairs)).map(|(&low, (&a, &b))| even(low, a, b)));
    if low.len() > high.len() {
        room.push(even(low[high.len()], last, last));
    }
    // Behind the last one comes the same again.
    room.push(room[room.len() - 1]);
    let pairs = room.iter().zip(&room[1..]);
    let (chunks, rest) = to.as_chunks_mut::<2>();
    for ((to, &high), (&a, &b)) in chunks.iter_mut().zip(high).zip(pairs) {
        *to = [a, odd(high, a, b)];
    }
    if let [rest] = rest {
        *rest = room[high.len()];
    }
}

/// A step that only makes rows longer.
pub(super) fn merge_across(threads: usize, low: &Grid, high: &Grid) -> Grid {
    let (width, height) = (low.width + high.width, low.height);
    let mut samples = vec![0; width * height];
    let parts = samples.chunks_mut(2 * PAIRS * width).enumerate().collect();
    for_each(threads, parts, |(part, rows): (usize, &mut [i32])| {
        let mut room = Vec::new();
        for (row, to) in rows.chunks_exact_mut(width).enumerate() {
            let y = part * 2 * PAIRS + row;
            merge_row(low.row(y), high.row(y), to, &mut room);
        }
    });
    Grid {
        samples,
        stride: width,
        width,
        height,
    }
}

/// A step in both directions. The details are those of rows, of columns and of both.
pub(super) fn merge(threads: usize, low: &Grid, details: [&Grid; 3]) -> Grid {
    let [across, down, both] = details;
    let (width, height) = (low.width + across.width, low.height + down.height);
    let mut samples = vec![0; width * height];
    let parts = samples.chunks_mut(2 * PAIRS * width).enumerate().collect();
    for_each(threads, parts, |(part, rows): (usize, &mut [i32])| {
        let mut room = Vec::new();
        let first = part * PAIRS;
        // Outside there is the next detail on the other side.
        let mut read_high = |y: usize, to: &mut [i32]| {
            let y = y.min(down.height - 1);
            merge_row(down.row(y), both.row(y), to, &mut room);
        };
        let mut low_room = Vec::new();
        let mut read_low = |y: usize, to: &mut [i32]| {
            merge_row(low.row(y), across.row(y), to, &mut low_room);
        };
        if down.height == 0 {
            return read_low(0, rows);
        }
        let take = |to: &mut [i32], before: &[i32], after: &[i32]| {
            for ((to, &a), &b) in to.iter_mut().zip(before).zip(after) {
                *to = even(*to, a, b);
            }
        };
        let (mut before, mut high) = (vec![0; width], vec![0; width]);
        read_high(first.saturating_sub(1), &mut before);
        read_high(first, &mut high);
        let mut row = vec![0; width];
        read_low(first, &mut row);
        take(&mut row, &before, &high);
        for (number, pair) in rows.chunks_mut(2 * width).enumerate() {
            let y = first + number;
            let (to, to_odd) = pair.split_at_mut(width);
            to.copy_from_slice(&row);
            if to_odd.is_empty() {
                return;
            }
            std::mem::swap(&mut before, &mut high);
            if y + 1 < low.height {
                read_high(y + 1, &mut high);
                read_low(y + 1, &mut row);
                take(&mut row, &before, &high);
            }
            let values = before.iter().zip(to.iter().zip(&row));
            for (to, (&high, (&a, &b))) in to_odd.iter_mut().zip(values) {
                *to = odd(high, a, b);
            }
        }
    });
    Grid {
        samples,
        stride: width,
        width,
        height,
    }
}
