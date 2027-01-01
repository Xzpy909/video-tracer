//! Puts the samples of a tile back together from its bands. Each step takes a small picture and
//! the details that it lacks, and gives one that is twice as large in both directions.

use super::tile::Area;

/// How many rows or columns go through a step at the same time.
const LANES: usize = 16;

/// What to turn back, which depends on the kind of the samples.
pub(super) trait Sample: Copy + Default {
    /// Turns a row or column back in place. The samples of the small picture are at even places of
    /// the whole picture, and the first one here is at an odd place if `is_odd`.
    fn restore(line: &mut [[Self; LANES]], is_odd: bool);
}

/// Changes every second sample with the two next to it. At the edges, both are the same.
fn step<S: Copy>(line: &mut [[S; LANES]], first: usize, change: impl Fn(S, S, S) -> S) {
    let last = line.len() - 1;
    for at in (first..=last).step_by(2) {
        let left = line[if at == 0 { 1 } else { at - 1 }];
        let right = line[if at == last { at - 1 } else { at + 1 }];
        for ((sample, left), right) in line[at].iter_mut().zip(left).zip(right) {
            *sample = change(*sample, left, right);
        }
    }
}

/// The one without losses, which is called 5/3.
impl Sample for i32 {
    #[inline]
    fn restore(line: &mut [[i32; LANES]], is_odd: bool) {
        let even = usize::from(is_odd);
        if line.len() == 1 {
            line[0] = line[0].map(|sample| sample >> even);
            return;
        }
        step(line, even, |sample, left, right| {
            sample.wrapping_sub(left.wrapping_add(right).wrapping_add(2) >> 2)
        });
        step(line, 1 - even, |sample, left, right| {
            sample.wrapping_add(left.wrapping_add(right) >> 1)
        });
    }
}

/// What a sample of the small picture gets in each direction. [`scale`] has it already.
const LOW: f32 = 1.230_174_1;
/// The same for a sample with details.
const HIGH: f32 = 0.812_893_1;

/// The other one, which is called 9/7.
impl Sample for f32 {
    #[inline]
    fn restore(line: &mut [[f32; LANES]], is_odd: bool) {
        let even = usize::from(is_odd);
        if line.len() == 1 {
            let scale = if is_odd { LOW / 2.0 } else { HIGH };
            line[0] = line[0].map(|sample| sample * scale);
            return;
        }
        let change = |factor: f32| move |sample, left, right| sample + factor * (left + right);
        step(line, even, change(-0.443_506_87));
        step(line, 1 - even, change(-0.882_911_1));
        step(line, even, change(0.052_980_118));
        step(line, 1 - even, change(1.586_134_3));
    }
}

/// What to multiply the samples of a band with before [`restore`]. `steps` is how many steps the
/// band goes through, and for the smallest picture one more.
pub(super) fn scale(size: f32, orientation: usize, steps: i32) -> f32 {
    let (size, power) = match orientation {
        0 => (size, 2 * steps - 2),
        3 => (size * (HIGH * HIGH * 4.0), 2 * steps - 2),
        _ => (size * (HIGH * 2.0), 2 * steps - 1),
    };
    (f64::from(size) * f64::from(LOW).powi(power)) as f32
}

/// Goes from the smallest picture to the whole one. `areas` has the pictures, and the details are
/// to the right of each of them and below.
pub(super) fn restore<S: Sample>(samples: &mut [S], areas: &[Area]) {
    let Some(&whole) = areas.last() else {
        return;
    };
    let stride = whole.width();
    let mut line = vec![[S::default(); LANES]; stride.max(whole.height())];
    for area in &areas[1..] {
        let (width, height) = (area.width(), area.height());
        if width == 0 || height == 0 {
            continue;
        }
        let is_odd = area.x0 % 2 == 1;
        for y in (0..height).step_by(LANES) {
            let count = LANES.min(height - y);
            let rows = &mut samples[y * stride..];
            for lane in 0..count {
                let row = &rows[lane * stride..][..width];
                interleave(row.iter(), &mut line[..width], is_odd, |to, &from| {
                    to[lane] = from;
                });
            }
            S::restore(&mut line[..width], is_odd);
            for lane in 0..count {
                let row = &mut rows[lane * stride..][..width];
                for (sample, lanes) in row.iter_mut().zip(&line) {
                    *sample = lanes[lane];
                }
            }
        }
        let is_odd = area.y0 % 2 == 1;
        for x in (0..width).step_by(LANES) {
            let count = LANES.min(width - x);
            let rows = samples.chunks_exact(stride).take(height);
            interleave(rows, &mut line[..height], is_odd, |to, row| {
                to[..count].copy_from_slice(&row[x..][..count]);
            });
            S::restore(&mut line[..height], is_odd);
            for (row, lanes) in samples.chunks_exact_mut(stride).zip(&line[..height]) {
                row[x..][..count].copy_from_slice(&lanes[..count]);
            }
        }
    }
}

/// Puts the small picture at the even places, and the details that come behind it between them.
fn interleave<T, L>(
    mut from: impl Iterator<Item = T>,
    to: &mut [L],
    is_odd: bool,
    copy: impl Fn(&mut L, T),
) {
    let first = usize::from(is_odd);
    for start in [first, 1 - first] {
        let places = to.iter_mut().skip(start).step_by(2);
        places.zip(&mut from).for_each(|(to, from)| copy(to, from));
    }
}
