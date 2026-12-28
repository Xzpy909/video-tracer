//! Prediction with the long filter of WMV2, which has places at quarters in each row.

use crate::motion::{self, Mode, Target};
use crate::picture::{Lines, Picture, View};

/// Where a macroblock comes from.
pub struct Source<'a> {
    pub reference: &'a Picture<u8>,
    /// The size of the video.
    pub size: [usize; 2],
    /// The place of the macroblock.
    pub column: usize,
    pub row: usize,
    /// In halves of a sample.
    pub vector: [i32; 2],
    /// Whether a quarter is added to the right.
    pub has_quarter: bool,
}

/// Four samples in a row, for the value between the two in the middle.
#[inline(always)]
fn between(samples: [u8; 4]) -> u8 {
    let [a, b, c, d] = samples.map(i32::from);
    ((9 * (b + c) - (a + d) + 8) >> 4).clamp(0, 255) as u8
}

fn mean(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
}

/// Blocks can be outside of the picture only as far as necessary. There is nothing between
/// samples there.
fn limit(place: i32, before: i32, end: i32) -> (i32, bool) {
    let limited = place.clamp(-before, end);
    (limited, limited > -before && limited < end)
}

/// A block of 16x16 samples, with one more before and two more behind it on each side.
const WIDTH: usize = 19;

impl Source<'_> {
    /// Predicts the luma samples of the macroblock.
    pub fn predict_luma(&self, target: &mut [u8], stride: usize) {
        let place = |axis: usize, number: usize| {
            let place = 16 * number as i32 + (self.vector[axis] >> 1);
            limit(place, 16, self.size[axis] as i32)
        };
        let (x, is_inside_x) = place(0, self.column);
        let (y, is_inside_y) = place(1, self.row);
        let half_x = is_inside_x && self.vector[0] & 1 != 0;
        let half_y = is_inside_y && self.vector[1] & 1 != 0;
        let quarter = is_inside_x && self.has_quarter;

        let mut room = [0; WIDTH * WIDTH];
        let view: View = self.reference.planes[0].view(Lines::All);
        let (source, source_stride) = view.block(x - 1, y - 1, WIDTH, WIDTH, &mut room);
        let line =
            |y: usize| -> &[u8; WIDTH] { source[y * source_stride..][..WIDTH].try_into().unwrap() };

        // First what is between the samples of each row, and then between the rows.
        let mut between_x = [[0; 16]; WIDTH];
        if half_x || quarter {
            for (y, row) in between_x.iter_mut().enumerate() {
                let line = line(y);
                *row = std::array::from_fn(|x| between([0, 1, 2, 3].map(|i| line[x + i])));
            }
        }
        // The quarters are the mean of this with whole samples: those on the left, or on
        // the right if there is a half too.
        let right = 1 + usize::from(half_x);
        for (y, row) in target.chunks_mut(stride).take(16).enumerate() {
            let near: [u8; 16] = match half_y {
                true => {
                    let lines = [0, 1, 2, 3].map(|i| line(y + i));
                    std::array::from_fn(|x| between(lines.map(|line| line[x + right])))
                }
                false => line(y + 1)[right..][..16].try_into().unwrap(),
            };
            let middle: [u8; 16] = match half_y {
                true => {
                    let lines = [0, 1, 2, 3].map(|i| &between_x[y + i]);
                    std::array::from_fn(|x| between(lines.map(|line| line[x])))
                }
                false => between_x[y + 1],
            };
            for (x, sample) in row[..16].iter_mut().enumerate() {
                *sample = match (half_x, quarter) {
                    (_, true) => mean(near[x], middle[x]),
                    (true, false) => middle[x],
                    (false, false) => near[x],
                };
            }
        }
    }

    /// Predicts Cb or Cr.
    pub fn predict_chroma(&self, plane: usize, target: &mut [u8], stride: usize, mode: Mode) {
        let place = |axis: usize, number: usize| {
            let vector = self.vector[axis];
            let place = 8 * number as i32 + (vector >> 2);
            let end = (self.size[axis] / 2) as i32;
            let limited = place.clamp(-8, end);
            2 * limited + i32::from(vector & 3 != 0 && limited < end)
        };
        let (x, y) = (place(0, self.column), place(1, self.row));
        let target = Target {
            samples: target,
            stride,
            width: 8,
            height: 8,
        };
        let view = self.reference.planes[plane].view(Lines::All);
        motion::predict(target, view, x, y, mode);
    }
}
