//! Prediction from the samples around a block.

use crate::error::{Error, Result};

/// The samples above a block, or to the left of it. The first one is the corner, and the last
/// ones are repeated.
pub type Edge = [u8; 18];

/// How a block is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Vertical,
    Horizontal,
    /// The mean of the next two, which are the samples at the edge, but smoothed.
    Both,
    Left,
    Top,
    DownLeft,
    DownRight,
    Gray,
    Plane,
}

const WRONG: Error = Error::Invalid("a block is predicted from samples that do not exist");

impl Mode {
    /// The mode of a luma block.
    pub fn for_luma(number: i8, has_left: bool, has_top: bool) -> Result<Mode> {
        let mode = match number {
            0 => Mode::Vertical,
            1 => Mode::Horizontal,
            2 => Mode::Both,
            3 => Mode::DownLeft,
            _ => Mode::DownRight,
        };
        mode.with(has_left, has_top)
    }

    /// The mode for Cb and Cr.
    pub fn for_chroma(number: u32, has_left: bool, has_top: bool) -> Result<Mode> {
        let mode = match number {
            0 => Mode::Both,
            1 => Mode::Horizontal,
            2 => Mode::Vertical,
            3 => Mode::Plane,
            _ => return Err(Error::Invalid("the prediction mode of a block")),
        };
        mode.with(has_left, has_top)
    }

    fn with(self, has_left: bool, has_top: bool) -> Result<Mode> {
        match (self, has_left, has_top) {
            (_, true, true) | (Mode::Vertical, _, true) | (Mode::Horizontal, true, _) => Ok(self),
            (Mode::Both, true, false) => Ok(Mode::Left),
            (Mode::Both, false, true) => Ok(Mode::Top),
            (Mode::Both, false, false) => Ok(Mode::Gray),
            _ => Err(WRONG),
        }
    }
}

/// Predicts a block of 8x8 samples.
pub fn predict(samples: &mut [u8], stride: usize, mode: Mode, top: &Edge, left: &Edge) {
    let smooth = |edge: &Edge, at: usize| {
        let [a, b, c] = [edge[at - 1], edge[at], edge[at + 1]].map(u32::from);
        (a + 2 * b + c + 2) >> 2
    };
    let mut fill = |sample: &dyn Fn(usize, usize) -> u32| {
        for (y, row) in samples.chunks_mut(stride).take(8).enumerate() {
            for (x, target) in row[..8].iter_mut().enumerate() {
                *target = sample(x, y) as u8;
            }
        }
    };
    match mode {
        Mode::Vertical => fill(&|x, _| top[x + 1].into()),
        Mode::Horizontal => fill(&|_, y| left[y + 1].into()),
        Mode::Both => fill(&|x, y| (smooth(top, x + 1) + smooth(left, y + 1)) >> 1),
        Mode::Left => fill(&|_, y| smooth(left, y + 1)),
        Mode::Top => fill(&|x, _| smooth(top, x + 1)),
        Mode::DownLeft => fill(&|x, y| (smooth(top, x + y + 2) + smooth(left, x + y + 2)) >> 1),
        Mode::DownRight => {
            let corner = [left[1], top[0], top[0], top[1]].map(u32::from);
            let corner = (corner.iter().sum::<u32>() + 2) >> 2;
            fill(&|x, y| match x.cmp(&y) {
                std::cmp::Ordering::Equal => corner,
                std::cmp::Ordering::Greater => smooth(top, x - y),
                std::cmp::Ordering::Less => smooth(left, y - x),
            });
        }
        Mode::Gray => fill(&|_, _| 128),
        Mode::Plane => {
            let slope = |edge: &Edge| {
                let pairs = (1..5).map(|i| (i, edge[4 + i as usize], edge[4 - i as usize]));
                let sum: i32 = pairs
                    .map(|(i, a, b)| i * (i32::from(a) - i32::from(b)))
                    .sum();
                (17 * sum + 16) >> 5
            };
            let (right, down) = (slope(top), slope(left));
            let middle = (i32::from(top[8]) + i32::from(left[8])) << 4;
            fill(&|x, y| {
                let sum = middle + (x as i32 - 3) * right + (y as i32 - 3) * down;
                ((sum + 16) >> 5).clamp(0, 255) as u32
            });
        }
    }
}
