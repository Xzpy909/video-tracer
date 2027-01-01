//! Puts planes together from their wavelets.

/// The two kinds of wavelets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Long,
    Short,
}

/// A step changes every other value by the sum of its neighbors.
trait Step: Fn(i32, i32) -> i32 + Copy {}
impl<F: Fn(i32, i32) -> i32 + Copy> Step for F {}

/// Both neighbors of a value. At the edges there is only one, which counts twice.
fn neighbors(at: usize, count: usize) -> (usize, usize) {
    let before = at.checked_sub(1).unwrap_or(1.min(count - 1));
    let after = if at + 1 < count { at + 1 } else { before };
    (before, after)
}

/// Some of the rows of a plane.
struct Rows<'a> {
    samples: &'a mut [i16],
    /// How far the rows are apart.
    stride: usize,
    width: usize,
    height: usize,
}

impl Rows<'_> {
    /// Changes the rows with an even number, or those with an odd one.
    fn lift(&mut self, first: usize, kept: &mut Vec<i16>, step: impl Step) {
        for y in (first..self.height).step_by(2) {
            let (above, below) = neighbors(y, self.height);
            let range = |y: usize| y * self.stride..y * self.stride + self.width;
            kept.clear();
            kept.extend_from_slice(&self.samples[range(y)]);
            let others = (self.samples[range(above)].iter()).zip(&self.samples[range(below)]);
            for (value, (&above, &below)) in kept.iter_mut().zip(others) {
                *value = step((*value).into(), i32::from(above) + i32::from(below)) as i16;
            }
            self.samples[range(y)].copy_from_slice(kept);
        }
    }

    /// Puts each row together, whose low values are in the first half.
    fn lift_columns(&mut self, kind: Kind) {
        let width = self.width;
        let mut kept = vec![0; width];
        for row in self.samples.chunks_mut(self.stride).take(self.height) {
            let row = &mut row[..width];
            let (low, high) = row.split_at(width.div_ceil(2));
            for (pair, &low) in kept.chunks_mut(2).zip(low) {
                pair[0] = low;
            }
            for (pair, &high) in kept.as_chunks_mut::<2>().0.iter_mut().zip(high) {
                pair[1] = high;
            }
            match kind {
                Kind::Long => {
                    lift(&mut kept, 0, |value, sum| value - ((3 * sum + 4) >> 3));
                    lift(&mut kept, 1, |value, sum| value - sum);
                    lift(&mut kept, 0, |value, sum| {
                        value + ((sum + 4 * value + 8) >> 4)
                    });
                    lift(&mut kept, 1, |value, sum| value + ((3 * sum) >> 1));
                }
                Kind::Short => {
                    lift(&mut kept, 0, |value, sum| value - ((sum + 2) >> 2));
                    lift(&mut kept, 1, |value, sum| value + ((sum + 1) >> 1));
                }
            }
            row.copy_from_slice(&kept);
        }
    }
}

/// Changes every other value of a row.
#[inline(always)]
fn lift(row: &mut [i16], first: usize, step: impl Step) {
    for at in (first..row.len()).step_by(2) {
        let (before, after) = neighbors(at, row.len());
        let sum = i32::from(row[before]) + i32::from(row[after]);
        row[at] = step(row[at].into(), sum) as i16;
    }
}

/// Undoes the wavelets of a plane. Of each level, the rows are between those of the next one.
pub fn compose(samples: &mut [i16], (width, height): (usize, usize), kind: Kind, levels: usize) {
    let mut kept = Vec::new();
    for level in (0..levels).rev() {
        let mut rows = Rows {
            samples: &mut *samples,
            stride: width << level,
            width: width >> level,
            height: height >> level,
        };
        match kind {
            Kind::Long => {
                rows.lift(0, &mut kept, |value, sum| value - ((3 * sum + 4) >> 3));
                rows.lift(1, &mut kept, |value, sum| value - sum);
                rows.lift(0, &mut kept, |value, sum| {
                    value + ((sum + 4 * value + 8) >> 4)
                });
                rows.lift(1, &mut kept, |value, sum| value + ((3 * sum) >> 1));
            }
            Kind::Short => {
                rows.lift(0, &mut kept, |value, sum| value - ((sum + 2) >> 2));
                rows.lift(1, &mut kept, |value, sum| value + (sum >> 1));
            }
        }
        rows.lift_columns(kind);
    }
}
