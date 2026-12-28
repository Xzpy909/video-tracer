//! Prediction from other pictures with vectors in steps of half a sample, as
//! MPEG-1, MPEG-2 and MPEG-4 have it.

use crate::picture::View;

/// Where a predicted block goes.
pub(crate) struct Target<'a> {
    pub samples: &'a mut [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

/// How to combine samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Replace what is there.
    Put,
    /// Replace what is there, and round halves down between samples.
    PutDown,
    /// Take the mean with what is there.
    Average,
    /// The same, but round halves down between samples of the other picture.
    AverageDown,
}

const PUT: u8 = 0;
const PUT_DOWN: u8 = 1;
const AVERAGE: u8 = 2;
const AVERAGE_DOWN: u8 = 3;

/// Predicts a block of up to 16x16 samples. `x` and `y` are its place in the
/// reference picture, in halves of a sample.
#[inline]
pub(crate) fn predict(target: Target, source: View, x: i32, y: i32, mode: Mode) {
    match mode {
        Mode::Put => with_mode::<PUT>(target, source, x, y),
        Mode::PutDown => with_mode::<PUT_DOWN>(target, source, x, y),
        Mode::Average => with_mode::<AVERAGE>(target, source, x, y),
        Mode::AverageDown => with_mode::<AVERAGE_DOWN>(target, source, x, y),
    }
}

#[inline]
fn with_mode<const MODE: u8>(target: Target, source: View, x: i32, y: i32) {
    match target.width {
        16 => with_width::<MODE, 16>(target, source, x, y),
        8 => with_width::<MODE, 8>(target, source, x, y),
        width => unreachable!("no block is {width} samples wide"),
    }
}

fn with_width<const MODE: u8, const W: usize>(target: Target, source: View, x: i32, y: i32) {
    let (half_x, half_y) = ((x & 1) as usize, (y & 1) as usize);
    let mut room = [0; 17 * 17];
    let (width, height) = (W + half_x, target.height + half_y);
    let (source, stride) = source.block(x >> 1, y >> 1, width, height, &mut room);
    let rows = target.samples.chunks_mut(target.stride);
    let rows = rows.take(target.height).enumerate();
    let row_at =
        |y: usize, x: usize| -> &[u8; W] { source[y * stride + x..][..W].try_into().unwrap() };
    let down = u16::from(matches!(MODE, PUT_DOWN | AVERAGE_DOWN));
    for (y, row) in rows {
        let row: &mut [u8; W] = (&mut row[..W]).try_into().unwrap();
        let a = row_at(y, 0);
        match (half_x, half_y) {
            (0, 0) => write::<MODE, W>(row, |i| a[i]),
            (1, 1) => {
                let (b, c, d) = (row_at(y, 1), row_at(y + 1, 0), row_at(y + 1, 1));
                write::<MODE, W>(row, |i| {
                    let sum = [a[i], b[i], c[i], d[i]].map(u16::from).iter().sum::<u16>();
                    ((sum + 2 - down) >> 2) as u8
                });
            }
            _ => {
                let b = row_at(y + half_y, half_x);
                write::<MODE, W>(row, |i| {
                    ((u16::from(a[i]) + u16::from(b[i]) + 1 - down) >> 1) as u8
                });
            }
        }
    }
}

#[inline(always)]
fn write<const MODE: u8, const W: usize>(row: &mut [u8; W], sample: impl Fn(usize) -> u8) {
    for (i, target) in row.iter_mut().enumerate() {
        *target = match MODE {
            AVERAGE | AVERAGE_DOWN => ((u16::from(*target) + u16::from(sample(i)) + 1) >> 1) as u8,
            _ => sample(i),
        };
    }
}
