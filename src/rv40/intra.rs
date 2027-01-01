//! Prediction from the samples around a block.

/// The modes that 16x16 blocks have too: the mean, from above and from the left.
const MEAN: i8 = 0;
const ABOVE: i8 = 1;
const LEFT: i8 = 2;

/// Which samples there are.
#[derive(Debug, Clone, Copy)]
pub struct Around {
    pub above: bool,
    pub left: bool,
    /// Above, but to the right of the block.
    pub right: bool,
    /// To the left, but below the block.
    pub below: bool,
}

/// A block in a plane.
pub struct Place<'a> {
    pub samples: &'a mut [u8],
    pub stride: usize,
    /// The number of samples before it.
    pub first: usize,
}

impl Place<'_> {
    fn above<const N: usize>(&self) -> [u8; N] {
        let start = self.first - self.stride;
        self.samples[start..][..N].try_into().unwrap()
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

/// The mode that takes the place of another if not all samples are there.
fn possible(mode: i8, above: bool, left: bool) -> i8 {
    match mode {
        ABOVE if !above => LEFT,
        LEFT if !left => ABOVE,
        mode => mode,
    }
}

/// Predicts from only one side or from nothing. The other modes are for the caller.
fn predict_simple<const N: usize>(place: &mut Place, mode: i8, (above, left): (bool, bool)) {
    let above = above.then(|| place.above::<N>());
    let left = left.then(|| place.left::<N>());
    match (possible(mode, above.is_some(), left.is_some()), above, left) {
        (ABOVE, Some(above), _) => place.rows::<N>().for_each(|row| *row = above),
        (LEFT, _, Some(left)) => {
            let rows = place.rows::<N>().zip(left);
            rows.for_each(|(row, sample)| row.fill(sample));
        }
        (_, above, left) => {
            let samples = above.iter().chain(&left).flatten();
            let (count, sum) = samples.fold((0, 0), |(count, sum), &sample| {
                (count + 1, sum + u32::from(sample))
            });
            let mean = match count {
                0 => 128,
                _ => ((sum + count / 2) / count) as u8,
            };
            place.rows::<N>().for_each(|row| row.fill(mean));
        }
    }
}

/// Predicts 4x4 samples.
pub fn predict_4(place: &mut Place, mode: i8, around: Around) {
    if mode <= LEFT || !around.above && !around.left {
        return predict_simple::<4>(place, mode, (around.above, around.left));
    }
    // Streams should not use the other modes without samples on both sides.
    let (mut above, mut left, mut corner) = ([128; 8], [128; 8], 128);
    if around.above {
        above[..4].copy_from_slice(&place.above::<4>());
        match around.right {
            true => above = place.above(),
            false => above = std::array::from_fn(|i| above[i.min(3)]),
        }
    }
    if around.left {
        left[..4].copy_from_slice(&place.left::<4>());
        match around.below {
            true => left = place.left(),
            false => left = std::array::from_fn(|i| left[i.min(3)]),
        }
    }
    if around.above && around.left {
        corner = place.corner();
    }
    let (t, l) = (above.map(u16::from), left.map(u16::from));
    let three = |a: u16, b: u16, c: u16| a + 2 * b + c;
    let rows: [[u16; 4]; 4] = match mode {
        3 | 5 | 8 => {
            // From the left up to the corner and then to the right.
            let c = corner.into();
            let mut line = [l[3], l[2], l[1], l[0], c, t[0], t[1], t[2], t[3]];
            if mode == 8 {
                line.reverse();
            }
            let two = |i: usize| (line[i] + line[i + 1] + 1) >> 1;
            let smooth = |i: usize| (three(line[i - 1], line[i], line[i + 1]) + 2) >> 2;
            let steep = |x: usize, y: usize| match (x, y) {
                (0, 2) => smooth(3),
                (0, 3) => smooth(2),
                _ if y.is_multiple_of(2) => two(4 + x - y / 2),
                _ => smooth(4 + x - y / 2),
            };
            std::array::from_fn(|y| {
                std::array::from_fn(|x| match mode {
                    3 => smooth(4 + x - y),
                    5 => steep(x, y),
                    _ => steep(y, x),
                })
            })
        }
        4 => {
            let value = |i: usize| match i {
                6 => (t[6] + t[7] + l[6] + l[7] + 2) >> 2,
                _ => (three(t[i], t[i + 1], t[i + 2]) + three(l[i], l[i + 1], l[i + 2]) + 4) >> 3,
            };
            std::array::from_fn(|y| std::array::from_fn(|x| value(x + y)))
        }
        6 => std::array::from_fn(|y| {
            std::array::from_fn(|x| {
                let i = x + y / 2;
                match (x, y) {
                    (0, 0) => (2 * (t[0] + t[1]) + three(l[1], l[2], l[3]) + 4) >> 3,
                    (0, 1) => (three(t[0], t[1], t[2]) + three(l[2], l[3], l[4]) + 4) >> 3,
                    (_, 0 | 2) => (t[i] + t[i + 1] + 1) >> 1,
                    _ => (three(t[i], t[i + 1], t[i + 2]) + 2) >> 2,
                }
            })
        }),
        _ => {
            let values = [
                (three(t[1], t[2], t[3]) + 2 * (l[0] + l[1]) + 4) >> 3,
                (three(t[2], t[3], t[4]) + three(l[0], l[1], l[2]) + 4) >> 3,
                (three(t[3], t[4], t[5]) + 2 * (l[1] + l[2]) + 4) >> 3,
                (three(t[4], t[5], t[6]) + three(l[1], l[2], l[3]) + 4) >> 3,
                (three(t[5], t[6], t[7]) + 2 * (l[2] + l[3]) + 4) >> 3,
                (t[6] + 3 * t[7] + l[2] + 3 * l[3] + 4) >> 3,
                (t[6] + t[7] + l[3] + l[4] + 2) >> 2,
                (three(l[3], l[4], l[5]) + 2) >> 2,
                (l[4] + l[5] + 1) >> 1,
                (three(l[4], l[5], l[6]) + 2) >> 2,
            ];
            std::array::from_fn(|y| std::array::from_fn(|x| values[x + 2 * y]))
        }
    };
    for (row, values) in place.rows::<4>().zip(rows) {
        *row = values.map(|value| value as u8);
    }
}

/// Predicts 16x16 samples of luma.
pub fn predict_16(place: &mut Place, mode: i8, above: bool, left: bool) {
    if mode <= LEFT || !above || !left {
        // Without a slope, it is from the side that is there.
        let mode = match (mode, above) {
            (0..=LEFT, _) => mode,
            (_, true) => ABOVE,
            (_, false) => LEFT,
        };
        let mode = if above || left { mode } else { MEAN };
        return predict_simple::<16>(place, mode, (above, left));
    }
    let (above, left) = (place.above::<16>(), place.left::<16>());
    let corner = place.corner();
    let slope = |line: [u8; 16]| {
        let at = |i: usize| i32::from(if i == 0 { corner } else { line[i - 1] });
        let sum: i32 = (1..9).map(|k| k as i32 * (at(8 + k) - at(8 - k))).sum();
        (sum + (sum >> 2)) >> 4
    };
    let (right, down) = (slope(above), slope(left));
    let start = 16 * (i32::from(left[15]) + i32::from(above[15]) + 1) - 7 * (right + down);
    for (y, row) in (0..).zip(place.rows::<16>()) {
        for (x, sample) in (0..).zip(row) {
            *sample = ((start + x * right + y * down) >> 5).clamp(0, 255) as u8;
        }
    }
}

/// Predicts 8x8 samples of Cb or Cr with the mode of a 16x16 block.
pub fn predict_8(place: &mut Place, mode: i8, above: bool, left: bool) {
    let mode = if mode > LEFT || !above && !left {
        MEAN
    } else {
        mode
    };
    predict_simple::<8>(place, mode, (above, left));
}
