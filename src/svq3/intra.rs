//! Prediction from the samples around a block.

use crate::error::{Error, Result};

/// A block in a plane.
pub struct Place<'a> {
    pub samples: &'a mut [u8],
    pub stride: usize,
    /// The number of samples before it.
    pub first: usize,
}

impl Place<'_> {
    fn above<const N: usize>(&self) -> [u8; N] {
        self.samples[self.first - self.stride..][..N]
            .try_into()
            .unwrap()
    }

    fn left<const N: usize>(&self) -> [u8; N] {
        std::array::from_fn(|y| self.samples[self.first - 1 + y * self.stride])
    }

    fn corner(&self) -> u8 {
        self.samples[self.first - self.stride - 1]
    }

    fn rows<const N: usize>(&mut self) -> impl Iterator<Item = &mut [u8; N]> {
        let rows = self.samples[self.first..].chunks_mut(self.stride).take(N);
        rows.map(|row| (&mut row[..N]).try_into().unwrap())
    }
}

/// Which samples there are.
#[derive(Clone, Copy)]
pub struct Around {
    pub above: bool,
    pub left: bool,
}

/// The mean of the samples that there are, up to `N` above and as many to the left.
fn mean(above: Option<&[u8]>, left: Option<&[u8]>) -> u8 {
    let samples = above.into_iter().chain(left).flatten();
    let (count, sum) = samples.fold((0, 0), |(count, sum), &sample| {
        (count + 1, sum + u32::from(sample))
    });
    match count {
        0 => 128,
        _ => ((sum + count / 2) / count) as u8,
    }
}

fn predict_mean<const N: usize>(place: &mut Place, around: Around) {
    let above = around.above.then(|| place.above::<N>());
    let left = around.left.then(|| place.left::<N>());
    let value = mean(
        above.as_ref().map(|above| &above[..]),
        left.as_ref().map(|left| &left[..]),
    );
    place.rows::<N>().for_each(|row| row.fill(value));
}

/// Predicts 4x4 samples. Only modes that fit to `around` are allowed.
pub fn predict_4(place: &mut Place, mode: i8, around: Around) {
    match mode {
        0 => {
            let above = place.above();
            place.rows::<4>().for_each(|row| *row = above);
        }
        1 => {
            let left = place.left::<4>();
            let rows = place.rows::<4>().zip(left);
            rows.for_each(|(row, sample)| row.fill(sample));
        }
        2 => predict_mean::<4>(place, around),
        3 => {
            let (above, left) = (place.above::<4>(), place.left::<4>());
            let means: [u8; 3] = std::array::from_fn(|i| {
                ((u16::from(above[i + 1]) + u16::from(left[i + 1])) >> 1) as u8
            });
            for (y, row) in place.rows::<4>().enumerate() {
                *row = std::array::from_fn(|x| means[(x + y).min(2)]);
            }
        }
        _ => {
            // From the bottom left over the corner to the right.
            let (above, left) = (place.above::<4>(), place.left::<4>());
            let line = [
                left[3],
                left[2],
                left[1],
                left[0],
                place.corner(),
                above[0],
                above[1],
                above[2],
                above[3],
            ]
            .map(u16::from);
            let smooth: [u8; 7] =
                std::array::from_fn(|i| ((line[i] + 2 * line[i + 1] + line[i + 2] + 2) >> 2) as u8);
            for (y, row) in place.rows::<4>().enumerate() {
                *row = std::array::from_fn(|x| smooth[3 + x - y]);
            }
        }
    }
}

/// Predicts 16x16 samples.
pub fn predict_16(place: &mut Place, mode: u32, around: Around) -> Result<()> {
    match mode {
        0 => predict_mean::<16>(place, around),
        1 if around.above => {
            let above = place.above();
            place.rows::<16>().for_each(|row| *row = above);
        }
        2 if around.left => {
            let left = place.left::<16>();
            let rows = place.rows::<16>().zip(left);
            rows.for_each(|(row, sample)| row.fill(sample));
        }
        3 if around.above && around.left => {
            let (above, left) = (place.above::<16>(), place.left::<16>());
            let corner = place.corner();
            let slope = |line: [u8; 16]| {
                let at = |i: usize| i32::from(if i == 0 { corner } else { line[i - 1] });
                let sum: i32 = (1..9).map(|k| k as i32 * (at(8 + k) - at(8 - k))).sum();
                5 * (sum / 4) / 16
            };
            // This format mixes up the two directions.
            let (down, right) = (slope(above), slope(left));
            let start = 16 * (i32::from(left[15]) + i32::from(above[15]) + 1) - 7 * (down + right);
            for (y, row) in (0..).zip(place.rows::<16>()) {
                for (x, sample) in (0..).zip(row) {
                    *sample = ((start + x * right + y * down) >> 5).clamp(0, 255) as u8;
                }
            }
        }
        _ => return Err(Error::Invalid("prediction from outside of the picture")),
    }
    Ok(())
}

/// Predicts 8x8 samples of Cb or Cr. Each quarter has its own mean.
pub fn predict_chroma(place: &mut Place, around: Around) {
    let above = around.above.then(|| place.above::<8>());
    let left = around.left.then(|| place.left::<8>());
    let value = |x: usize, y: usize| {
        let above = above.as_ref().map(|above| &above[4 * x..][..4]);
        let left = left.as_ref().map(|left| &left[4 * y..][..4]);
        // Those at the other corners only look at the side that they touch.
        match (x, y) {
            (1, 0) => mean(above.or(left), None),
            (0, 1) => mean(None, left.or(above)),
            _ => mean(above, left),
        }
    };
    let values = [[value(0, 0), value(1, 0)], [value(0, 1), value(1, 1)]];
    for (y, row) in place.rows::<8>().enumerate() {
        *row = std::array::from_fn(|x| values[y / 4][x / 4]);
    }
}
