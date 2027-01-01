//! Puts a picture together from a smaller version of it and the details that are missing
//! there.

use crate::error::{Error, Result};

/// A small version of a plane, or details of it.
#[derive(Debug, Clone, Default)]
pub struct Band {
    pub samples: Vec<i16>,
    /// The distance between rows.
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Band {
    pub fn new(width: usize, height: usize, stride: usize) -> Band {
        Band {
            samples: vec![0; stride * height],
            stride,
            width,
            height,
        }
    }

    pub fn row(&self, y: usize) -> &[i16] {
        &self.samples[y * self.stride..][..self.width]
    }

    /// Makes everything larger by this many bits.
    pub fn scale(&mut self, shift: u32) {
        for sample in &mut self.samples {
            *sample <<= shift;
        }
    }
}

/// Two samples out of the differences from neighbors and a detail. What is added and halved
/// is cut off at 16 bits, as the encoder does.
#[inline(always)]
fn pair(first: i32, second: i32, detail: i16) -> (i16, i16) {
    let detail = i32::from(detail);
    (
        ((first + detail) >> 1) as i16,
        ((second - detail) >> 1) as i16,
    )
}

/// Samples somewhere between others.
#[inline(always)]
fn inner(before: i16, low: i16, after: i16, detail: i16) -> (i16, i16) {
    let (before, low, after) = (i32::from(before), i32::from(low), i32::from(after));
    let slope = |difference: i32| i32::from(((difference + 4) >> 3) as i16) + low;
    pair(slope(before - after), slope(after - before), detail)
}

/// The sample next to the edge and the one after it, from the three closest to the edge.
#[inline(always)]
fn outer(a: i16, b: i16, c: i16) -> (i32, i32) {
    let (a, b, c) = (i32::from(a), i32::from(b), i32::from(c));
    let first = ((11 * a - 4 * b + c + 4) >> 3) as i16;
    let second = ((5 * a + 4 * b - c + 4) >> 3) as i16;
    (first.into(), second.into())
}

/// Makes a row twice as wide. There have to be at least three samples.
pub fn widen(low: &[i16], details: &[i16], mut put: impl FnMut(usize, i16)) {
    let last = low.len() - 1;
    let details = &details[..=last];
    let mut put_pair = |x: usize, (first, second): (i16, i16)| {
        put(2 * x, first);
        put(2 * x + 1, second);
    };
    let (first, second) = outer(low[0], low[1], low[2]);
    put_pair(0, pair(first, second, details[0]));
    for (x, (low, &detail)) in low.windows(3).zip(&details[1..]).enumerate() {
        put_pair(x + 1, inner(low[0], low[1], low[2], detail));
    }
    let (second, first) = outer(low[last], low[last - 1], low[last - 2]);
    put_pair(last, pair(first, second, details[last]));
}

fn widen_all(low: &Band, details: &Band) -> Band {
    let mut output = Band::new(2 * details.width, details.height, 2 * details.width);
    for (y, row) in output
        .samples
        .chunks_exact_mut(2 * details.width)
        .enumerate()
    {
        widen(&low.row(y)[..details.width], details.row(y), |x, sample| {
            row[x] = sample;
        });
    }
    output
}

/// Makes a picture twice as high.
pub fn heighten(low: &Band, details: &Band) -> Band {
    let (width, height) = (details.width, details.height);
    let low = |y: usize| &low.row(y)[..width];
    let mut output = Band::new(width, 2 * height, width);
    let last = height - 1;
    for (y, rows) in output.samples.chunks_exact_mut(2 * width).enumerate() {
        let (first, second) = rows.split_at_mut(width);
        let details = details.row(y);
        // The three closest rows at the edge, or those around this one.
        let (a, b, c) = match y {
            0 => (low(0), low(1), low(2)),
            _ if y == last => (low(y), low(y - 1), low(y - 2)),
            _ => (low(y - 1), low(y), low(y + 1)),
        };
        for x in 0..width {
            (first[x], second[x]) = if y == 0 {
                let (first, second) = outer(a[x], b[x], c[x]);
                pair(first, second, details[x])
            } else if y == last {
                let (second, first) = outer(a[x], b[x], c[x]);
                pair(first, second, details[x])
            } else {
                inner(a[x], b[x], c[x], details[x])
            };
        }
    }
    output
}

/// The details of a level: to the right, below, and both.
pub type Details<'a> = [&'a Band; 3];

/// Checks that bands belong together, as all others here rely on it.
pub fn check(low: &Band, details: Details) -> Result<()> {
    let (width, height) = (details[0].width, details[0].height);
    let is_same = details
        .iter()
        .all(|band| (band.width, band.height) == (width, height));
    match is_same && width >= 3 && height >= 3 && low.width >= width && low.height >= height {
        true => Ok(()),
        false => Err(Error::Invalid("the size of a band")),
    }
}

/// Both halves of the rows of a picture, in the full height.
pub fn halves(low: &Band, [right, below, both]: Details) -> Result<(Band, Band)> {
    check(low, [right, below, both])?;
    Ok((heighten(low, below), heighten(right, both)))
}

/// The same for interlaced video: both halves of the columns, in the full width. The second one
/// has the difference between the fields.
pub fn fields(low: &Band, [right, below, both]: Details) -> Result<(Band, Band)> {
    check(low, [right, below, both])?;
    Ok((widen_all(low, right), widen_all(below, both)))
}

/// A picture that is twice as large in both directions.
pub fn enlarge(low: &Band, details: Details) -> Result<Band> {
    let (left, right) = halves(low, details)?;
    Ok(widen_all(&left, &right))
}

/// Splits the sum and the difference of two samples. Halves are rounded towards 0.
#[inline(always)]
pub fn split(sum: i16, difference: i16) -> (i16, i16) {
    let (sum, difference) = (i32::from(sum), i32::from(difference));
    (
        ((sum - difference) / 2) as i16,
        ((sum + difference) / 2) as i16,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slopes_go_on() {
        // Without details, a slope stays one, also at both edges.
        let low: Vec<i16> = (0..5).map(|x| 100 + 32 * x).collect();
        let mut row = [0; 10];
        widen(&low, &[0; 5], |x, sample| row[x] = sample);
        assert_eq!(row, [46, 54, 62, 70, 78, 86, 94, 102, 110, 118]);
        let band = Band {
            samples: low,
            stride: 1,
            width: 1,
            height: 5,
        };
        assert_eq!(heighten(&band, &Band::new(1, 5, 1)).samples, row);
    }

    #[test]
    fn details_are_added_and_subtracted() {
        let mut row = [0; 6];
        widen(&[40; 3], &[6, 0, -2], |x, sample| row[x] = sample);
        assert_eq!(row, [23, 17, 20, 20, 19, 21]);
        assert_eq!(split(-5, 2), (-3, -1));
    }
}
