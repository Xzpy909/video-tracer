//! Prediction from other pictures.

use super::filter::Lines as Plane;
use super::headers::Structure;
use crate::motion::{self, Mode};
use crate::picture::{Lines, Picture, View};

/// A vector in quarters of a sample, x first.
pub(super) type Vector = [i16; 2];

/// A picture to predict from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Source<'a> {
    pub picture: &'a Picture<u8>,
    pub is_interlaced: bool,
}

/// Predicts the blocks of a picture.
#[derive(Debug, Clone, Copy)]
pub(super) struct Predictor<'a> {
    /// The pictures before and after it. For fields there is one for each parity,
    /// otherwise both are the same.
    pub sources: [[Option<Source<'a>>; 2]; 2],
    pub structure: Structure,
    /// 1 for the bottom field.
    pub parity: usize,
    /// Samples beyond this size are not used.
    pub width: usize,
    pub height: usize,
    pub is_advanced: bool,
    pub bicubic: bool,
    pub rounds_down: bool,
    pub fast_chroma: bool,
}

/// Which picture a vector points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    /// 0 for the picture before, 1 for the one after.
    pub direction: usize,
    /// For fields, whether it is the one with the other parity.
    pub is_opposite: bool,
}

/// Where to predict a macroblock.
#[derive(Debug, Clone, Copy)]
pub(super) struct Position {
    pub column: usize,
    /// The row in the picture or field.
    pub row: usize,
    /// The first row of the slice.
    pub first_row: usize,
}

impl Position {
    /// The place in the samples of the slice.
    fn start(&self, stride: usize, size: usize) -> usize {
        ((self.row - self.first_row) * stride + self.column) * size
    }
}

/// The vector for chroma, which has half as many samples.
pub(super) fn halve(vector: Vector) -> Vector {
    vector.map(|value| (value + i16::from(value & 3 == 3)) >> 1)
}

/// Leaves only whole and half samples.
fn round_to_half(value: i32, away_from_zero: bool) -> i32 {
    match away_from_zero {
        false => value - (value & 1) * value.signum(),
        true => value + (value & 1) * value.signum(),
    }
}

/// A block of samples in another picture: which rows of it, a place in whole
/// samples, and the rest in quarters.
#[derive(Clone, Copy)]
struct Place {
    parity: Option<usize>,
    x: i32,
    y: i32,
    rest: [usize; 2],
}

impl Predictor<'_> {
    fn view(&self, target: Target, plane: usize, parity: Option<usize>) -> Option<View<'_>> {
        let field = match self.structure {
            Structure::Fields => self.parity ^ usize::from(target.is_opposite),
            _ => 0,
        };
        let source = self.sources[target.direction][field]?;
        let mut height = if plane == 0 {
            self.height
        } else {
            self.height / 2
        };
        let lines = match (parity, source.is_interlaced) {
            (None, true) => Lines::Interleaved,
            (None, false) => Lines::All,
            (Some(parity), true) => {
                height /= 2;
                Lines::Field(parity)
            }
            (Some(parity), false) => Lines::FieldInFrame(parity),
        };
        let width = if plane == 0 {
            self.width
        } else {
            self.width / 2
        };
        Some(
            source.picture.planes[plane]
                .view(lines)
                .limit(width, height),
        )
    }

    /// Keeps blocks near the picture.
    fn limit(&self, x: i32, y: i32, is_chroma: bool) -> (i32, i32) {
        let half = u32::from(is_chroma);
        let (width, height) = ((self.width >> half) as i32, (self.height >> half) as i32);
        if !self.is_advanced {
            let size = 16 >> half;
            return (x.clamp(-size, width), y.clamp(-size, height));
        }
        let (left, top, below) = if is_chroma { (8, 8, 0) } else { (17, 18, 1) };
        let y = match self.structure {
            Structure::Interlaced => y.clamp((y & 1) - top, height + (y & 1)),
            _ => y.clamp(-top, height + below),
        };
        (x.clamp(-left, width), y)
    }

    /// The parity of a field that has the other parity than this one lies half a row
    /// higher or lower.
    fn field_offset(&self, target: Target) -> i32 {
        match target.is_opposite {
            true => 4 * self.parity as i32 - 2,
            false => 0,
        }
    }

    fn field_of(&self, target: Target) -> Option<usize> {
        let is_field = self.structure == Structure::Fields;
        is_field.then_some(self.parity ^ usize::from(target.is_opposite))
    }

    /// Predicts a whole macroblock with one vector.
    pub fn macroblock(
        &self,
        planes: &mut [Plane; 3],
        at: Position,
        target: Target,
        vector: Vector,
        is_average: bool,
    ) {
        let offset = self.field_offset(target);
        let parity = self.field_of(target);
        let [x, y] = vector.map(i32::from);
        let y = y + offset;
        let (left, top) = (16 * at.column as i32, 16 * at.row as i32);
        let (block_x, block_y) = self.limit(left + (x >> 2), top + (y >> 2), false);
        let place = Place {
            parity,
            x: block_x,
            y: block_y,
            rest: [x, y].map(|value| (value & 3) as usize),
        };
        let start = at.start(planes[0].stride, 16);
        self.luma::<16>(&mut planes[0], start, target, place, is_average);

        let [x, y] = halve(vector).map(i32::from);
        // Both have the same rule, but the reference decoder rounds the second one
        // to the other side.
        let is_fast = self.fast_chroma && (self.structure != Structure::Interlaced || is_average);
        let round = |value| match is_fast {
            true => round_to_half(value, is_average),
            false => value,
        };
        self.chroma(
            planes,
            at,
            target,
            [round(x), round(y + offset)],
            is_average,
        );
    }

    /// Predicts chroma for a macroblock with a vector for each block. `vector` is
    /// for luma.
    pub fn chroma_of_four(
        &self,
        planes: &mut [Plane; 3],
        at: Position,
        target: Target,
        vector: Vector,
    ) {
        let mut vector = halve(vector).map(i32::from);
        if self.fast_chroma {
            vector = vector.map(|value| round_to_half(value, false));
        }
        vector[1] += self.field_offset(target);
        self.chroma(planes, at, target, vector, false);
    }

    fn chroma(
        &self,
        planes: &mut [Plane; 3],
        at: Position,
        target: Target,
        [x, y]: [i32; 2],
        is_average: bool,
    ) {
        let (left, top) = (8 * at.column as i32, 8 * at.row as i32);
        let (block_x, block_y) = self.limit(left + (x >> 2), top + (y >> 2), true);
        let place = Place {
            parity: self.field_of(target),
            x: block_x,
            y: block_y,
            rest: [x, y].map(|value| (value & 3) as usize),
        };
        for (index, plane) in planes.iter_mut().enumerate().skip(1) {
            if let Some(view) = self.view(target, index, place.parity) {
                let samples = &mut plane.samples[at.start(plane.stride, 8)..];
                self.bilinear::<8>(samples, plane.stride, view, place, is_average);
            }
        }
    }

    /// Predicts one luma block. In interlaced frames, `is_field` tells whether it is
    /// one of two that have the rows of one field each.
    #[expect(clippy::too_many_arguments)]
    pub fn luma_block(
        &self,
        planes: &mut [Plane; 3],
        at: Position,
        block: usize,
        target: Target,
        vector: Vector,
        is_field: bool,
        is_average: bool,
    ) {
        let [mut x, mut y] = vector.map(i32::from);
        y += self.field_offset(target);
        let (left, top) = (16 * at.column as i32, 16 * at.row as i32);
        if self.structure == Structure::Interlaced {
            let near = |value: i32, first: i32, last: i32| value - value.clamp(first, last);
            x -= 4 * near(left + (x >> 2), -17, self.width as i32);
            y -= 8 * near(top / 2 + (y >> 3), -18, self.height as i32 / 2 + 1);
        }
        let (block_x, is_lower) = (8 * (block & 1), block >= 2);
        let block_y = match (is_field, is_lower) {
            (_, false) => 0,
            (true, true) => 1,
            (false, true) => 8,
        };
        let (block_left, block_top) = self.limit(
            left + block_x as i32 + (x >> 2),
            top + block_y as i32 + (y >> 2),
            false,
        );
        let mut place = Place {
            parity: self.field_of(target),
            x: block_left,
            y: block_top,
            rest: [x, y].map(|value| (value & 3) as usize),
        };
        if is_field {
            place.parity = Some((block_top & 1) as usize);
            place.y >>= 1;
        }
        let stride = planes[0].stride;
        let start = at.start(stride, 16) + block_y * stride + block_x;
        let mut plane = Plane {
            samples: planes[0].samples,
            stride: stride << u32::from(is_field),
        };
        self.luma::<8>(&mut plane, start, target, place, is_average);
    }

    /// Predicts chroma in interlaced frames with more than one vector, with a quarter
    /// of a block for each.
    pub fn chroma_quarters(
        &self,
        planes: &mut [Plane; 3],
        at: Position,
        vectors: [(usize, Vector); 4],
        is_field: bool,
        is_average: bool,
    ) {
        /// Quarters of rows in a field, for each sixteenth of two rows of luma.
        const FIELD_ROUNDING: [i32; 16] = [0, 0, 1, 2, 4, 4, 5, 6, 2, 2, 3, 8, 6, 6, 7, 12];
        for (block, (direction, vector)) in vectors.into_iter().enumerate() {
            let target = Target {
                direction,
                is_opposite: false,
            };
            let [x, mut y] = halve(vector).map(i32::from);
            if is_field {
                let whole = i32::from(vector[1]);
                y = (whole >> 4) * 8 + FIELD_ROUNDING[(whole & 15) as usize];
            }
            let (block_x, distance) = (4 * (block & 1), if is_field { 1 } else { 4 });
            let block_y = if block >= 2 { distance } else { 0 };
            let (left, top) = self.limit(
                (8 * at.column + block_x) as i32 + (x >> 2),
                (8 * at.row + block_y) as i32 + (y >> 2),
                true,
            );
            let mut place = Place {
                parity: None,
                x: left,
                y: top,
                rest: [x, y].map(|value| (value & 3) as usize),
            };
            if is_field {
                place.parity = Some((top & 1) as usize);
                place.y >>= 1;
            }
            for (index, plane) in planes.iter_mut().enumerate().skip(1) {
                if let Some(view) = self.view(target, index, place.parity) {
                    let start = at.start(plane.stride, 8) + block_y * plane.stride + block_x;
                    let stride = plane.stride << u32::from(is_field);
                    let samples = &mut plane.samples[start..];
                    self.bilinear::<4>(samples, stride, view, place, is_average);
                }
            }
        }
    }

    fn luma<const N: usize>(
        &self,
        plane: &mut Plane,
        start: usize,
        target: Target,
        place: Place,
        is_average: bool,
    ) {
        let Some(view) = self.view(target, 0, place.parity) else {
            return;
        };
        let (samples, stride) = (&mut plane.samples[start..], plane.stride);
        let [rest_x, rest_y] = place.rest;
        if self.bicubic && (rest_x, rest_y) != (0, 0) {
            return match is_average {
                false => bicubic::<N, false>(samples, stride, view, place, self.rounds_down),
                true => bicubic::<N, true>(samples, stride, view, place, self.rounds_down),
            };
        }
        let mode = match (is_average, self.rounds_down) {
            (false, false) => Mode::Put,
            (false, true) => Mode::PutDown,
            (true, false) => Mode::Average,
            (true, true) => Mode::AverageDown,
        };
        let target = motion::Target {
            samples,
            stride,
            width: N,
            height: N,
        };
        let (x, y) = (2 * place.x, 2 * place.y);
        let (half_x, half_y) = ((rest_x >> 1) as i32, (rest_y >> 1) as i32);
        motion::predict(target, view, x + half_x, y + half_y, mode);
    }

    /// Takes the mean of four samples, with a weight for how near each is.
    fn bilinear<const N: usize>(
        &self,
        samples: &mut [u8],
        stride: usize,
        view: View,
        place: Place,
        is_average: bool,
    ) {
        let mut room = [0; 81];
        let (source, source_stride) = view.block(place.x, place.y, N + 1, N + 1, &mut room);
        let [x, y] = place.rest.map(|rest| rest as u16);
        let weights = [(4 - x) * (4 - y), x * (4 - y), (4 - x) * y, x * y];
        let bias = 8 - u16::from(self.rounds_down);
        for (row, target) in samples.chunks_mut(stride).take(N).enumerate() {
            let above = &source[row * source_stride..][..N + 1];
            let below = &source[(row + 1) * source_stride..][..N + 1];
            for (x, sample) in target[..N].iter_mut().enumerate() {
                let near = [above[x], above[x + 1], below[x], below[x + 1]];
                let products = near
                    .iter()
                    .zip(weights)
                    .map(|(&near, weight)| u16::from(near) * weight);
                let mean = (products.sum::<u16>() + bias) >> 4;
                *sample = match is_average {
                    true => (u16::from(*sample) + mean).div_ceil(2) as u8,
                    false => mean as u8,
                };
            }
        }
    }
}

/// Weights for four samples in a row, and the power of two that they add up to. The
/// place is after the second one.
const TAPS: [([i32; 4], u32); 4] = [
    ([0, 1, 0, 0], 0),
    ([-4, 53, 18, -3], 6),
    ([-1, 9, 9, -1], 4),
    ([-3, 18, 53, -4], 6),
];

#[inline(always)]
fn weigh<T: Copy + Into<i32>>(samples: [T; 4], weights: [i32; 4]) -> i32 {
    let [a, b, c, d] = samples.map(Into::into);
    a * weights[0] + b * weights[1] + c * weights[2] + d * weights[3]
}

/// Predicts between samples from four of them in each direction.
fn bicubic<const N: usize, const AVERAGE: bool>(
    samples: &mut [u8],
    stride: usize,
    view: View,
    place: Place,
    rounds_down: bool,
) {
    let mut room = [0; 19 * 19];
    let (x, y) = (place.x - 1, place.y - 1);
    let (source, source_stride) = view.block(x, y, N + 3, N + 3, &mut room);
    let row = |y: usize| &source[y * source_stride..][..N + 3];
    let write = |sample: &mut u8, value: i32| {
        let value = value.clamp(0, 255);
        *sample = match AVERAGE {
            true => ((i32::from(*sample) + value + 1) >> 1) as u8,
            false => value as u8,
        };
    };
    let [(across, across_shift), (down, down_shift)] = place.rest.map(|rest| TAPS[rest]);
    let less = i32::from(rounds_down);
    let targets = samples.chunks_mut(stride).take(N).enumerate();
    if down_shift == 0 {
        let bias = (1 << (across_shift - 1)) - less;
        for (y, target) in targets {
            let row = row(y + 1);
            for (x, sample) in target[..N].iter_mut().enumerate() {
                let near = [row[x], row[x + 1], row[x + 2], row[x + 3]];
                write(sample, (weigh(near, across) + bias) >> across_shift);
            }
        }
        return;
    }
    let near = |y: usize| [row(y), row(y + 1), row(y + 2), row(y + 3)];
    if across_shift == 0 {
        let bias = (1 << (down_shift - 1)) - 1 + less;
        for (y, target) in targets {
            let rows = near(y);
            for (x, sample) in target[..N].iter_mut().enumerate() {
                let near = rows.map(|row| row[x + 1]);
                write(sample, (weigh(near, down) + bias) >> down_shift);
            }
        }
        return;
    }
    // Together both shifts are 7 bits less than the weights add up to.
    let shift = across_shift + down_shift - 7;
    let bias = (1 << (shift - 1)) - 1 + less;
    for (y, target) in targets {
        let rows = near(y);
        let mut between = [0i16; 19];
        for (x, value) in between[..N + 3].iter_mut().enumerate() {
            *value = ((weigh(rows.map(|row| row[x]), down) + bias) >> shift) as i16;
        }
        for (x, sample) in target[..N].iter_mut().enumerate() {
            let near = [between[x], between[x + 1], between[x + 2], between[x + 3]];
            write(sample, (weigh(near, across) + 64 - less) >> 7);
        }
    }
}
