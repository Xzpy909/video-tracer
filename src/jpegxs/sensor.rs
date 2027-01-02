//! Pictures with the samples of a sensor. They have four components, one for each place of its
//! pattern, and the prediction between them is called Star-Tetrix.

use super::wavelet::Grid;
use super::{Reader, finish};
use crate::error::{Error, Result};
use crate::parallel::for_each;
use crate::picture::{ChromaFormat, Picture, Sample};
use crate::sensor::SensorPattern::{self, Bggr, Gbrg, Grbg, Rggb};

use super::header::Header;

/// The column and the row of red, the two greens and blue in each pattern.
const PLACES: [(SensorPattern, [(usize, usize); 4]); 4] = [
    (Rggb, [(0, 0), (1, 0), (0, 1), (1, 1)]),
    (Bggr, [(1, 1), (1, 0), (0, 1), (0, 0)]),
    (Grbg, [(1, 0), (0, 0), (1, 1), (0, 1)]),
    (Gbrg, [(0, 1), (0, 0), (1, 1), (1, 0)]),
];

fn places(pattern: SensorPattern) -> [(usize, usize); 4] {
    let mut all = PLACES.into_iter();
    all.find(|&(other, _)| other == pattern).unwrap().1
}

/// Reads where the components lie. Most places stand for no pattern.
pub(super) fn read_pattern(data: &mut Reader) -> Result<Option<SensorPattern>> {
    let mut places = [(0, 0); 4];
    for place in &mut places {
        *place = (data.number(2)?, data.number(2)?);
    }
    let mut all = PLACES.into_iter();
    let found =
        all.find(|(_, other)| other.map(|(x, y)| (x as u32 * 0x8000, y as u32 * 0x8000)) == places);
    Ok(found.map(|(pattern, _)| pattern))
}

/// How the components were predicted.
#[derive(Debug, Clone, Copy)]
pub(super) struct Prediction {
    /// Only samples of the same two rows are used.
    is_in_line: bool,
    /// The weights of the two colors, as powers of two.
    weights: [u32; 2],
}

impl Prediction {
    pub fn read(data: &mut Reader) -> Result<Prediction> {
        let (rows, weights) = (data.number(1)?, data.number(1)?);
        let weights = [weights >> 4, weights & 15];
        if !matches!(rows, 0 | 3) || weights.iter().any(|&weight| weight > 3) {
            return Err(Error::Invalid("the prediction between the components"));
        }
        Ok(Prediction {
            is_in_line: rows == 3,
            weights,
        })
    }

    /// Brings red, the two greens and blue back, in this order.
    pub fn undo(
        self,
        threads: usize,
        pattern: SensorPattern,
        grids: Vec<Grid>,
    ) -> Result<Vec<Grid>> {
        const ERROR: Error = Error::Invalid("the components of a sensor");
        let size = |grid: &Grid| (grid.width, grid.height);
        let [mut green_2, mut blue, mut red, mut green_1] = grids.try_into().map_err(|_| ERROR)?;
        if [&blue, &red, &green_1].map(size) != [size(&green_2); 3] {
            return Err(ERROR);
        }
        // The first green and red are in the first row here, whatever the pattern is.
        let is_first_green = matches!(pattern, Grbg | Gbrg);
        let step = |is_right, is_down| Step {
            threads,
            is_right,
            is_down,
            is_in_line: self.is_in_line,
        };
        let (place_1, place_2) = (step(!is_first_green, false), step(is_first_green, true));
        place_2.change(&mut green_2, Near::Corners(&green_1), |value, a, b| {
            value.wrapping_sub(a.wrapping_add(b) >> 3)
        });
        place_1.change(&mut green_1, Near::Corners(&green_2), |value, a, b| {
            value.wrapping_add(a.wrapping_add(b) >> 2)
        });
        let [for_red, for_blue] = self.weights;
        let change = |value: i32, red: i32, blue: i32| {
            value.wrapping_sub((blue << for_blue).wrapping_add(red << for_red) >> 3)
        };
        place_2.change(
            &mut green_2,
            Near::Sides(&blue, &red),
            |value, blue, red| change(value, red, blue),
        );
        place_1.change(&mut green_1, Near::Sides(&red, &blue), change);
        let add = |value: i32, a: i32, b: i32| value.wrapping_add(a.wrapping_add(b) >> 2);
        step(!is_first_green, true).change(&mut blue, Near::Sides(&green_2, &green_1), add);
        step(is_first_green, false).change(&mut red, Near::Sides(&green_1, &green_2), add);
        Ok(vec![red, green_1, green_2, blue])
    }
}

/// The samples of other components next to those that change.
enum Near<'a> {
    Corners(&'a Grid),
    /// Those on the left and right, and those above and below.
    Sides(&'a Grid, &'a Grid),
}

/// Changes a component, which has this place among the four.
struct Step {
    threads: usize,
    is_right: bool,
    is_down: bool,
    is_in_line: bool,
}

impl Step {
    /// `change` gets the old value and two sums of two samples.
    fn change(&self, to: &mut Grid, near: Near, change: impl Fn(i32, i32, i32) -> i32 + Sync) {
        let (width, height, stride) = (to.width, to.height, to.stride);
        // One of two samples is in the same four, and the other one in those next to them. At the
        // edges the first one counts twice.
        let other = |at: usize, is_after: bool, end: usize| match is_after {
            true => (at + 1).min(end - 1),
            false => at.saturating_sub(1),
        };
        let rows = to.samples.chunks_mut(stride).take(height).enumerate();
        for_each(
            self.threads,
            rows.collect(),
            |(y, row): (usize, &mut [i32])| {
                let other_y = match self.is_in_line {
                    true => y,
                    false => other(y, self.is_down, height),
                };
                let (beside, above, below, is_corner) = match near {
                    Near::Corners(grid) => {
                        (grid.row(y), grid.row(other_y), grid.row(other_y), true)
                    }
                    Near::Sides(beside, above) => {
                        (beside.row(y), above.row(y), above.row(other_y), false)
                    }
                };
                for (x, value) in row[..width].iter_mut().enumerate() {
                    let other_x = other(x, self.is_right, width);
                    let corner = if is_corner { other_x } else { x };
                    let first = beside[x].wrapping_add(beside[other_x]);
                    let second = above[x].wrapping_add(below[corner]);
                    *value = change(*value, first, second);
                }
            },
        );
    }
}

/// Puts the samples of four components to their places on the sensor.
pub(super) fn mosaic<S: Sample + Send>(
    header: &Header,
    pattern: SensorPattern,
    grids: &[Grid],
    bits: u32,
    threads: usize,
) -> Result<Picture<S>> {
    let size = (2 * header.width, 2 * header.height);
    let mut picture = Picture::tight(size.0, size.1, ChromaFormat::Gray, 1, S::from_word(0))?;
    let plane = &mut picture.planes[0];
    let rows = plane.samples.chunks_exact_mut(plane.width).enumerate();
    let places = places(pattern);
    for_each(threads, rows.collect(), |(y, row): (usize, &mut [S])| {
        let mut room = vec![S::from_word(0); header.width];
        for (component, &(right, down)) in places.iter().enumerate() {
            if down != y % 2 {
                continue;
            }
            finish(
                header,
                component,
                bits,
                grids[component].row(y / 2),
                &mut room,
            );
            for (to, &sample) in row[right..].iter_mut().step_by(2).zip(&room) {
                *to = sample;
            }
        }
    });
    Ok(picture)
}
