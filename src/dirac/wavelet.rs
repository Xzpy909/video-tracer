//! Puts the samples of a plane back together from its bands. Each step takes a small picture and
//! the details that it lacks, and gives one that is twice as large in both directions.

use super::residue::Bands;

/// How many rows or columns go through a step at the same time.
const LANES: usize = 16;

/// A change of every second sample by those around it: with these factors for the next one on
/// both sides, the one after it and so on.
struct Step {
    /// The odd samples change, and not the even ones.
    is_odd: bool,
    factors: &'static [i32],
    shift: u32,
}

const fn even(factors: &'static [i32], shift: u32) -> Step {
    Step {
        is_odd: false,
        factors,
        shift,
    }
}

const fn odd(factors: &'static [i32], shift: u32) -> Step {
    Step {
        is_odd: true,
        factors,
        shift,
    }
}

/// The steps of each filter, and how many bits to drop in the end. The fourth and fifth are
/// different, because each sample only depends on the other one of a pair.
const FILTERS: [(&[Step], u32); 7] = [
    (&[even(&[-1], 2), odd(&[9, -1], 4)], 1),
    (&[even(&[-1], 2), odd(&[1], 1)], 1),
    (&[even(&[-9, 1], 5), odd(&[9, -1], 4)], 1),
    (&[], 0),
    (&[], 1),
    (
        &[odd(&[81, -25, 10, -2], 8), even(&[-161, 46, -21, 8], 8)],
        0,
    ),
    (
        &[
            even(&[-1817], 12),
            odd(&[-113], 7),
            even(&[217], 12),
            odd(&[6497], 12),
        ],
        1,
    ),
];

/// How many filters there are.
pub(super) const COUNT: usize = FILTERS.len();

type Lanes = [i32; LANES];

impl Step {
    #[inline(always)]
    fn apply<const N: usize>(&self, line: &mut [Lanes], factors: [i32; N]) {
        let pairs = (line.len() / 2) as isize;
        // What is subtracted is rounded before its sign changes.
        let is_minus = factors[0] < 0;
        let factors = factors.map(|factor| if is_minus { -factor } else { factor });
        let round = 1i32 << (self.shift - 1);
        let parity = usize::from(self.is_odd);
        let other = |pair: isize| 2 * pair.clamp(0, pairs - 1) as usize + 1 - parity;
        for pair in 0..pairs {
            let mut sum = [round; LANES];
            for (distance, factor) in factors.into_iter().enumerate() {
                let distance = distance as isize;
                let left = &line[other(pair + parity as isize - 1 - distance)];
                let right = &line[other(pair + parity as isize + distance)];
                for ((sum, left), right) in sum.iter_mut().zip(left).zip(right) {
                    let both = left.wrapping_add(*right);
                    *sum = sum.wrapping_add(factor.wrapping_mul(both));
                }
            }
            for (sample, sum) in line[2 * pair as usize + parity].iter_mut().zip(sum) {
                let change = sum >> self.shift;
                *sample = match is_minus {
                    true => sample.wrapping_sub(change),
                    false => sample.wrapping_add(change),
                };
            }
        }
    }
}

/// Turns rows or columns back in place. The samples of the small picture are at even places.
#[inline]
fn restore_line(line: &mut [Lanes], filter: usize) {
    let (steps, _) = FILTERS[filter];
    if steps.is_empty() {
        for [low, high] in line.as_chunks_mut::<2>().0 {
            for (low, high) in low.iter_mut().zip(high) {
                *low = low.wrapping_sub(high.wrapping_add(1) >> 1);
                *high = high.wrapping_add(*low);
            }
        }
    }
    for step in steps {
        match *step.factors {
            [a] => step.apply(line, [a]),
            [a, b] => step.apply(line, [a, b]),
            [a, b, c, d] => step.apply(line, [a, b, c, d]),
            _ => unreachable!(),
        }
    }
}

/// Goes from the smallest picture to the whole one.
pub(super) fn restore(bands: &mut Bands, filter: usize) {
    let stride = bands.width;
    let mut line = vec![[0; LANES]; stride.max(bands.height)];
    let (_, shift) = FILTERS[filter];
    let round = shift as i32;
    for level in (0..bands.depth).rev() {
        let (width, height) = (stride >> level, bands.height >> level);
        for x in (0..width).step_by(LANES) {
            let count = LANES.min(width - x);
            let rows = bands.samples.chunks_exact(stride).take(height);
            let (low, high) = (rows.clone().take(height / 2), rows.skip(height / 2));
            for (pair, (low, high)) in line.as_chunks_mut::<2>().0.iter_mut().zip(low.zip(high)) {
                pair[0][..count].copy_from_slice(&low[x..][..count]);
                pair[1][..count].copy_from_slice(&high[x..][..count]);
            }
            restore_line(&mut line[..height], filter);
            for (row, lanes) in bands.samples.chunks_exact_mut(stride).zip(&line[..height]) {
                row[x..][..count].copy_from_slice(&lanes[..count]);
            }
        }
        for rows in bands.samples[..height * stride].chunks_mut(LANES * stride) {
            for (lane, row) in rows.chunks_exact(stride).enumerate() {
                let (low, high) = row[..width].split_at(width / 2);
                let pairs = line.as_chunks_mut::<2>().0.iter_mut();
                for (pair, (low, high)) in pairs.zip(low.iter().zip(high)) {
                    (pair[0][lane], pair[1][lane]) = (*low, *high);
                }
            }
            restore_line(&mut line[..width], filter);
            for (lane, row) in rows.chunks_exact_mut(stride).enumerate() {
                for (sample, lanes) in row[..width].iter_mut().zip(&line) {
                    *sample = lanes[lane].wrapping_add(round) >> shift;
                }
            }
        }
    }
}
