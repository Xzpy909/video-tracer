//! Prediction from other pictures with the tools of the Main profile.

use crate::avs2::motion::Vector;
use crate::evc::motion::{self as baseline, interpolate, whole};
use crate::picture::{Picture, Plane, Sample};

/// Filters for 16ths of a sample.
#[rustfmt::skip]
const LUMA: [[i32; 8]; 16] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [0, 1, -3, 63, 4, -2, 1, 0],
    [-1, 2, -5, 62, 8, -3, 1, 0],
    [-1, 3, -8, 60, 13, -4, 1, 0],
    [-1, 4, -10, 58, 17, -5, 1, 0],
    [-1, 4, -11, 52, 26, -8, 3, -1],
    [-1, 3, -9, 47, 31, -10, 4, -1],
    [-1, 4, -11, 45, 34, -10, 4, -1],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [-1, 4, -10, 34, 45, -11, 4, -1],
    [-1, 4, -10, 31, 47, -9, 3, -1],
    [-1, 3, -8, 26, 52, -11, 4, -1],
    [0, 1, -5, 17, 58, -10, 4, -1],
    [0, 1, -4, 13, 60, -8, 3, -1],
    [0, 1, -3, 8, 62, -5, 2, -1],
    [0, 1, -2, 4, 63, -3, 1, 0],
];

/// Filters for 32nds of a sample.
#[rustfmt::skip]
const CHROMA: [[i32; 4]; 32] = [
    [0, 64, 0, 0], [-1, 63, 2, 0], [-2, 62, 4, 0], [-2, 60, 7, -1],
    [-2, 58, 10, -2], [-3, 57, 12, -2], [-4, 56, 14, -2], [-4, 55, 15, -2],
    [-4, 54, 16, -2], [-5, 53, 18, -2], [-6, 52, 20, -2], [-6, 49, 24, -3],
    [-6, 46, 28, -4], [-5, 44, 29, -4], [-4, 42, 30, -4], [-4, 39, 33, -4],
    [-4, 36, 36, -4], [-4, 33, 39, -4], [-4, 30, 42, -4], [-4, 29, 44, -5],
    [-4, 28, 46, -6], [-3, 24, 49, -6], [-2, 20, 52, -6], [-2, 18, 53, -5],
    [-2, 16, 54, -4], [-2, 15, 55, -4], [-2, 14, 56, -4], [-2, 12, 57, -3],
    [-2, 10, 58, -2], [-1, 7, 60, -2], [0, 4, 62, -2], [0, 2, 63, -1],
];

/// Lines between two samples in 32 steps.
const LINES: [[i32; 2]; 32] = {
    let mut lines = [[0; 2]; 32];
    let mut i = 0;
    while i < 32 {
        lines[i] = [64 - 2 * i as i32, 2 * i as i32];
        i += 1;
    }
    lines
};

/// The largest size of a block.
pub const MOST: usize = 128;

/// A predicted block for each plane.
pub type Prediction = [Vec<u16>; 3];

/// A block of luma samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Place {
    pub fn size(self) -> (usize, usize) {
        (self.width, self.height)
    }
}

/// What does not change within a picture.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    pub picture: (usize, usize),
    pub bits: u32,
    /// Whether the filters are those of the Main profile.
    pub has_long_filters: bool,
}

/// Room for samples between two filters.
pub type Room = Vec<i32>;

pub fn room() -> Room {
    vec![0; (MOST + 7) * (MOST + 7)]
}

/// Cuts off what goes further than 128 samples away from the picture.
pub fn limit(place: Place, vector: Vector, picture: (usize, usize)) -> Vector {
    let limit = |start: usize, distance: i16, size: usize, end: usize| {
        let (start, end) = (start as i32, end as i32);
        let most = 4 * (end + 128 - size as i32 - start);
        i32::from(distance).min(most).max(4 * (-128 - start)) as i16
    };
    Vector {
        x: limit(place.x, vector.x, place.width, picture.0),
        y: limit(place.y, vector.y, place.height, picture.1),
    }
}

/// Predicts a block of all planes. The vectors count quarters of samples.
pub fn predict<S: Sample>(
    targets: &mut Prediction,
    room: &mut Room,
    source: &Picture<S>,
    place: Place,
    vector: Vector,
    rules: &Rules,
) {
    let limited = limit(place, vector, rules.picture);
    let [x, y] = [(place.x, limited.x), (place.y, limited.y)]
        .map(|(start, vector)| 16 * start as i32 + 4 * i32::from(vector));
    // If a limit takes away the parts of samples, the other direction is still rounded as if
    // both had a filter.
    let parts = [vector.x, vector.y].map(|vector| 4 * i32::from(vector));
    for (number, plane) in source.planes.iter().enumerate() {
        let target = &mut targets[number];
        let reach = whole(plane);
        let stride = place.width >> usize::from(number > 0);
        fetch(
            target,
            stride,
            room,
            plane,
            number > 0,
            (x, y),
            parts,
            reach,
            place.size(),
            rules,
        );
    }
}

/// Predicts a block of one plane from a place in 16ths of a luma sample. `size` counts luma
/// samples too.
#[allow(clippy::too_many_arguments)]
fn fetch<S: Sample>(
    target: &mut [u16],
    stride: usize,
    room: &mut Room,
    plane: &Plane<S>,
    is_chroma: bool,
    (x, y): (i32, i32),
    parts: [i32; 2],
    reach: [(i32, i32); 2],
    (width, height): (usize, usize),
    rules: &Rules,
) {
    let places = [(x, parts[0]), (y, parts[1])];
    let bits = rules.bits;
    if is_chroma {
        let filter = |(at, part): (i32, i32)| {
            let table = |at: usize| match rules.has_long_filters {
                true => &CHROMA[at],
                false => &baseline::CHROMA[at / 4],
            };
            (part & 31 != 0).then(|| table(at as usize & 31))
        };
        let (at, size) = ((x >> 5, y >> 5), (width / 2, height / 2));
        let filters = places.map(filter);
        interpolate(target, stride, room, plane, at, reach, filters, size, bits);
    } else if rules.has_long_filters {
        let filters = places.map(|(at, part)| (part & 15 != 0).then(|| &LUMA[at as usize & 15]));
        let (at, size) = ((x >> 4, y >> 4), (width, height));
        interpolate(target, stride, room, plane, at, reach, filters, size, bits);
    } else {
        let filters = places
            .map(|(at, part)| (part & 15 != 0).then(|| &baseline::LUMA[(at as usize / 4) & 3]));
        let (at, size) = ((x >> 4, y >> 4), (width, height));
        interpolate(target, stride, room, plane, at, reach, filters, size, bits);
    }
}

/// The size of the parts of a block whose vectors are improved.
pub const PART: usize = 16;

/// Searches for better vectors near those of the stream, by how much both predictions have in
/// common, and predicts the block with them. `set` gets each part with its vectors.
pub fn predict_refined<S: Sample>(
    targets: &mut [Prediction; 2],
    room: &mut Room,
    sources: [&Picture<S>; 2],
    place: Place,
    vectors: [Vector; 2],
    rules: &Rules,
    mut set: impl FnMut(Place, [Vector; 2]),
) {
    /// How far the search can go.
    const FAR: usize = 2;
    let starts = vectors.map(|vector| limit(place, vector, rules.picture));
    let stride = place.width + 2 * FAR;
    let mut wide = [(); 2].map(|()| vec![0; stride * (place.height + 2 * FAR)]);
    for ((target, source), start) in wide.iter_mut().zip(sources).zip(starts) {
        let plane = &source.planes[0];
        let at = [(place.x, start.x), (place.y, start.y)]
            .map(|(place, start)| 4 * (place as i32 - FAR as i32) + i32::from(start));
        let filters = at.map(|at| (at & 3 != 0).then(|| &LINES[8 * (at as usize & 3)]));
        interpolate(
            target,
            stride,
            room,
            plane,
            (at[0] >> 2, at[1] >> 2),
            whole(plane),
            filters,
            (stride, place.height + 2 * FAR),
            rules.bits,
        );
    }
    let (width, height) = (place.width.min(PART), place.height.min(PART));
    for top in (0..place.height).step_by(height) {
        for left in (0..place.width).step_by(width) {
            let cost = |x: i32, y: i32| {
                let start = |sign: i32| {
                    let row = (top + FAR) as i32 + sign * y;
                    row as usize * stride + ((left + FAR) as i32 + sign * x) as usize
                };
                let rows = [0, 1].map(|i| wide[i][start(1 - 2 * i as i32)..].chunks(stride));
                let [first, second] = rows;
                let mut sum = 0;
                for (first, second) in first.zip(second).take(height) {
                    for (first, second) in first[..width].iter().zip(&second[..width]) {
                        sum += i32::from(first.abs_diff(*second));
                    }
                }
                sum
            };
            let change = search(cost, (width * height) as i32);
            let moves = [change, change.map(|value| -value)];
            let refined = [0, 1].map(|i| {
                let start = starts[i];
                [
                    4 * i32::from(start.x) + moves[i][0],
                    4 * i32::from(start.y) + moves[i][1],
                ]
            });
            let part = Place {
                x: place.x + left,
                y: place.y + top,
                width,
                height,
            };
            set(
                part,
                refined.map(|[x, y]| Vector {
                    x: (x >> 2) as i16,
                    y: (y >> 2) as i16,
                }),
            );
            for (i, source) in sources.iter().enumerate() {
                let quarters = Vector {
                    x: (refined[i][0] >> 2) as i16,
                    y: (refined[i][1] >> 2) as i16,
                };
                let limited = limit(part, quarters, rules.picture);
                let [x, y] = match limited == quarters {
                    true => refined[i],
                    false => [4 * i32::from(limited.x), 4 * i32::from(limited.y)],
                };
                let (x, y) = (16 * part.x as i32 + x, 16 * part.y as i32 + y);
                for (number, plane) in source.planes.iter().enumerate() {
                    let shift = usize::from(number > 0);
                    // Only samples that the vector from the stream needs are used.
                    let more = if shift > 0 { 1 } else { 3 };
                    let reach = |from: usize, vector: i16, size: usize, (_, last): (i32, i32)| {
                        let start = (4 * from as i32 + i32::from(vector)) >> (2 + shift);
                        let end = start + (size >> shift) as i32;
                        ((start - more).clamp(0, last), (end + more).clamp(0, last))
                    };
                    let [columns, rows] = whole(plane);
                    let reach = [
                        reach(part.x, starts[i].x, width, columns),
                        reach(part.y, starts[i].y, height, rows),
                    ];
                    let stride = place.width >> shift;
                    let at = (top >> shift) * stride + (left >> shift);
                    fetch(
                        &mut targets[i][number][at..],
                        stride,
                        room,
                        plane,
                        shift > 0,
                        (x, y),
                        [x, y],
                        reach,
                        (width, height),
                        rules,
                    );
                }
            }
        }
    }
}

/// Finds the change with the smallest cost, in 16ths of a sample.
fn search(cost: impl Fn(i32, i32) -> i32, small: i32) -> [i32; 2] {
    let mut at = [0, 0];
    let mut least = cost(0, 0);
    if least < small {
        return at;
    }
    for _ in 0..2 {
        if least == 0 {
            break;
        }
        let center = least;
        let mut best = [0, 0];
        let mut costs = [0; 4];
        let mut check = |x: i32, y: i32| {
            let cost = cost(at[0] + x, at[1] + y);
            if cost < least {
                least = cost;
                best = [x, y];
            }
            cost
        };
        for (cost, [x, y]) in costs.iter_mut().zip([[0, 1], [0, -1], [1, 0], [-1, 0]]) {
            *cost = check(x, y);
        }
        let [down, up, right, left] = costs;
        check(
            if right <= left { 1 } else { -1 },
            if down <= up { 1 } else { -1 },
        );
        if best == [0, 0] {
            // The lowest point of a curve through the costs.
            let part = |before: i32, after: i32| {
                let whole = before + after - 2 * center;
                if whole == 0 {
                    0
                } else if before == center {
                    -8
                } else if after == center {
                    8
                } else {
                    divide((before - after) << 4, whole)
                }
            };
            return [16 * at[0] + part(left, right), 16 * at[1] + part(up, down)];
        }
        at = [at[0] + best[0], at[1] + best[1]];
    }
    at.map(|at| 16 * at)
}

/// Divides numbers whose quotient is small, in three steps.
fn divide(value: i32, by: i32) -> i32 {
    let mut rest = i64::from(value.unsigned_abs());
    let mut result = 0;
    for shift in [3, 2, 1] {
        let by = i64::from(by) << shift;
        result *= 2;
        if rest >= by {
            rest -= by;
            result += 1;
        }
    }
    result * value.signum()
}

/// A motion that turns or zooms: the vector at the top left corner, and how it changes with each
/// column and row, all with 7 more bits.
#[derive(Debug, Clone, Copy)]
pub struct Turn {
    pub start: [i32; 2],
    pub across: [i32; 2],
    pub down: [i32; 2],
}

impl Turn {
    /// Takes the vectors of the corners at the top left, top right and maybe bottom left.
    pub fn new(corners: &[Vector; 3], has_third: bool, place: Place) -> Turn {
        let [first, second, third] = corners.map(|corner| [corner.x, corner.y].map(i32::from));
        let step = |corner: [i32; 2], size: usize| {
            [0, 1].map(|i| ((corner[i] - first[i]) << 7) >> size.ilog2())
        };
        let across = step(second, place.width);
        Turn {
            start: first.map(|value| value << 7),
            across,
            down: match has_third {
                true => step(third, place.height),
                false => [-across[1], across[0]],
            },
        }
    }

    /// The vector at a place in the block, with 7 more bits.
    pub fn at(&self, x: i32, y: i32) -> [i32; 2] {
        [0, 1].map(|i| self.start[i] + self.across[i] * x + self.down[i] * y)
    }

    /// How large the parts are that can have the same vector.
    fn parts(&self, place: Place) -> (usize, usize) {
        let size = |step: [i32; 2], most: usize| match step[0].abs().max(step[1].abs()) {
            0 => most,
            1 => 32,
            2 => 16,
            3 | 4 => 8,
            _ => 4,
        };
        (
            size(self.across, place.width),
            size(self.down, place.height),
        )
    }

    /// Whether few rows are needed for each row of the block.
    fn has_few_rows(&self) -> bool {
        self.down[1] >= -512 && (self.down[1].max(0) + self.across[1].abs()) * 5 <= 512
    }

    /// Whether few samples are needed for 4x4 samples.
    fn has_few_samples(&self) -> bool {
        let size = [0, 1].map(|i| {
            let whole = [512 * i32::from(i == 0), 512 * i32::from(i == 1)];
            let (across, down) = (
                5 * (self.across[i] + whole[0]),
                5 * (self.down[i] + whole[1]),
            );
            let corners = [0, across, down, across + down];
            let most = corners.into_iter().max().unwrap_or(0);
            let least = corners.into_iter().min().unwrap_or(0);
            i64::from((most - least + 511) >> 9) + 2
        });
        size[0] * size[1] <= SAMPLES
    }
}

/// How many more samples can be needed for 4x4 samples.
const SAMPLES: i64 = 72;

/// Rounds halves towards zero.
pub fn round(value: i32, shift: u32) -> i32 {
    (value + (1 << shift >> 1) - i32::from(value >= 0)) >> shift
}

/// How large the parts of a block are that have the same vector, and whether each sample can have
/// its own one. For that, the last flag says if its limits are wide.
fn divide_turned(
    turns: impl Iterator<Item = Turn> + Clone,
    place: Place,
) -> ((usize, usize), Option<bool>) {
    let parts = turns.clone().map(|turn| turn.parts(place));
    let (width, height) = parts.fold(place.size(), |a, b| (a.0.min(b.0), a.1.min(b.1)));
    let mut all = turns.clone();
    if (width < 8 || height < 8) && all.all(|turn| turn.has_few_rows()) {
        let is_free = turns.clone().all(|turn| turn.has_few_samples());
        return ((width, height), Some(is_free));
    }
    ((width.max(8), height.max(8)), None)
}

/// Gives the vectors of all 4x4 samples of a block that turns or zooms to `set`, with their
/// columns and rows.
pub fn turned_vectors(
    models: [Option<(&[Vector; 3], bool)>; 2],
    place: Place,
    mut set: impl FnMut(usize, usize, usize, Vector),
) {
    let turns =
        models.map(|model| model.map(|(corners, has_third)| Turn::new(corners, has_third, place)));
    let ((width, height), _) = divide_turned(turns.iter().flatten().copied(), place);
    for (list, model) in models.iter().enumerate() {
        let (Some((corners, has_third)), Some(turn)) = (model, turns[list]) else {
            continue;
        };
        for y in (0..place.height).step_by(height) {
            for x in (0..place.width).step_by(width) {
                let vector = match (x, y) {
                    (0, 0) => corners[0],
                    (x, 0) if x + width == place.width => corners[1],
                    (0, y) if y + height == place.height && *has_third => corners[2],
                    _ => {
                        let middle = turn.at((x + width / 2) as i32, (y + height / 2) as i32);
                        let [x, y] = middle.map(|value| {
                            (round(value, 5).clamp(-(1 << 17), (1 << 17) - 1) >> 2) as i16
                        });
                        Vector { x, y }
                    }
                };
                for row in y / 4..(y + height) / 4 {
                    (x / 4..(x + width) / 4).for_each(|column| set(list, column, row, vector));
                }
            }
        }
    }
}

/// Predicts a block that turns or zooms. Lists that are not used have no source.
pub fn predict_turned<S: Sample>(
    targets: &mut [Prediction; 2],
    room: &mut Room,
    sources: [Option<(&Picture<S>, Turn)>; 2],
    place: Place,
    rules: &Rules,
) {
    let turns = sources.iter().flatten().map(|(_, turn)| *turn);
    let ((width, height), is_free) = divide_turned(turns, place);
    for (targets, source) in targets.iter_mut().zip(sources) {
        let Some((source, turn)) = source else {
            continue;
        };
        if let Some(is_free) = is_free {
            let limits = smooth_limits(&turn, place, is_free, rules.picture);
            for (number, plane) in source.planes.iter().enumerate() {
                predict_smooth(
                    &mut targets[number],
                    plane,
                    number > 0,
                    &turn,
                    place,
                    limits,
                    rules.bits,
                );
            }
            continue;
        }
        for y in (0..place.height).step_by(height) {
            for x in (0..place.width).step_by(width) {
                let middle = turn.at((x + width / 2) as i32, (y + height / 2) as i32);
                let vector = middle.map(|value| round(value, 5).clamp(-(1 << 17), (1 << 17) - 1));
                let limit = |vector: i32, start: usize, size: usize, end: usize| {
                    let most = 16 * (end as i32 + 128 - start as i32 - size as i32);
                    vector.max(16 * (-128 - start as i32)).min(most)
                };
                let (picture_width, picture_height) = rules.picture;
                let at = (
                    limit(vector[0], place.x, place.width, picture_width)
                        + 16 * (place.x + x) as i32,
                    limit(vector[1], place.y, place.height, picture_height)
                        + 16 * (place.y + y) as i32,
                );
                for (number, plane) in source.planes.iter().enumerate() {
                    let shift = usize::from(number > 0);
                    let stride = place.width >> shift;
                    fetch(
                        &mut targets[number][(y >> shift) * stride + (x >> shift)..],
                        stride,
                        room,
                        plane,
                        shift > 0,
                        at,
                        vector,
                        whole(plane),
                        (width, height),
                        rules,
                    );
                }
            }
        }
    }
}

/// The smallest and largest vectors for each sample, in 32nds of a sample.
fn smooth_limits(
    turn: &Turn,
    place: Place,
    is_free: bool,
    picture: (usize, usize),
) -> [(i32, i32); 2] {
    let middle = turn.at(place.width as i32 / 2, place.height as i32 / 2);
    let sizes = [
        (place.x, place.width, picture.0),
        (place.y, place.height, picture.1),
    ];
    [0, 1].map(|i| {
        let (start, size, end) = sizes[i];
        let most = 32 * (end as i32 + 128 - start as i32 - size as i32 - 1);
        let least = 32 * (-128 - start as i32);
        let limits = if is_free {
            (least, most)
        } else {
            let middle = round(middle[i], 4);
            let spread = [128, 256, 544, 1120, 2272][size.ilog2() as usize - 3];
            let (low, high) = (middle - spread, middle + spread);
            if low < least {
                (least, most.min(least + 2 * spread))
            } else if high > most {
                (least.max(most - 2 * spread), most)
            } else {
                (low, high)
            }
        };
        let inside = |value: i32| value.clamp(-(1 << 17), (1 << 17) - 1);
        (inside(limits.0), inside(limits.1))
    })
}

/// Predicts a block where each sample has its own vector, and sharpens it then.
fn predict_smooth<S: Sample>(
    target: &mut [u16],
    plane: &Plane<S>,
    is_chroma: bool,
    turn: &Turn,
    place: Place,
    limits: [(i32, i32); 2],
    bits: u32,
) {
    let shift = u32::from(is_chroma);
    let (width, height) = (place.width >> shift, place.height >> shift);
    let limits = limits.map(|(least, most)| (least >> shift, most >> shift));
    let turn = Turn {
        start: turn.start.map(|value| value >> shift),
        ..*turn
    };
    let (first, second) = ((bits - 8).min(4), (20 - bits).max(8));
    let stride = width + 2;
    let mut samples = vec![0i32; stride * (height + 2)];
    let [last_column, last_row] = [plane.width as i32 - 1, plane.height as i32 - 1];
    for (row, y) in samples.chunks_exact_mut(stride).zip(-1..) {
        for (sample, x) in row.iter_mut().zip(-1..) {
            let vector = turn.at(x, y);
            let [x, y] = [(0, x, place.x), (1, y, place.y)].map(|(i, at, start)| {
                let vector = (vector[i] >> 4).max(limits[i].0).min(limits[i].1);
                vector + 32 * (at + (start >> shift) as i32)
            });
            let get = |x: i32, y: i32| {
                let (x, y) = (x.clamp(0, last_column), y.clamp(0, last_row));
                i32::from(plane.samples[y as usize * plane.width + x as usize].to_word())
            };
            let [across, down] = [LINES[x as usize & 31], LINES[y as usize & 31]];
            let (x, y) = (x >> 5, y >> 5);
            let line = |y: i32| (across[0] * get(x, y) + across[1] * get(x + 1, y)) >> first;
            let sum = down[0] * line(y) + down[1] * line(y + 1);
            *sample = (sum + (1 << (second - 1))) >> second;
        }
    }
    let first = (bits + 5).saturating_sub(16);
    let second = 6 - first;
    let mut lines = vec![0i32; width * (height + 2)];
    for (line, row) in lines
        .chunks_exact_mut(width)
        .zip(samples.chunks_exact(stride))
    {
        for (value, window) in line.iter_mut().zip(row.windows(3)) {
            let sum = 10 * window[1] - window[0] - window[2];
            *value = (sum + (1 << first >> 1)) >> first;
        }
    }
    for (y, row) in target.chunks_exact_mut(width).take(height).enumerate() {
        for (x, sample) in row.iter_mut().enumerate() {
            let get = |y: usize| lines[y * width + x];
            let sum = 10 * get(y + 1) - get(y) - get(y + 2);
            let value = (sum + (1 << second >> 1)) >> second;
            *sample = value.clamp(0, (1 << bits) - 1) as u16;
        }
    }
}
