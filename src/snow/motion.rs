//! Predicts blocks from older pictures.

use crate::picture::Plane;

/// How samples between others are made.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter {
    /// The weights from the middle to the outside, the same for both sides.
    pub weights: [i8; 4],
    /// Whether places on a diagonal between samples take only two of the four around them.
    pub is_diagonal: bool,
}

/// The most samples of a side.
pub const MOST: usize = 16;
/// How many samples are needed before a block, and how many in all.
const BEFORE: usize = 3;
const ALL: usize = MOST + 7;

/// Samples of a predicted block.
pub type Block = [[u8; MOST]; MOST];

/// A place between samples, as a number of half samples to the right and down.
type Place = (usize, usize);

/// Which two places are mixed for some 16ths of a sample, and how much the first one counts out of
/// 8. There is nothing for places that need all four around them.
fn pair(x: usize, y: usize) -> Option<(Place, Place, i32)> {
    let (right, down) = (x / 8, y / 8);
    let (x, y) = (x % 8, y % 8);
    // In the very middle, both diagonals are possible.
    let is_falling = match x == y {
        true => x != 4 || right != down,
        false => false,
    };
    Some(match (x, y) {
        (_, 0) => ((right, down), (right + 1, down), 8 - x as i32),
        (0, _) => ((right, down), (right, down + 1), 8 - y as i32),
        _ if is_falling => ((right, down), (right + 1, down + 1), 8 - x as i32),
        _ if x + y == 8 => ((right + 1, down), (right, down + 1), x as i32),
        _ => return None,
    })
}

/// The samples around a block.
struct Source {
    samples: [[u8; ALL]; ALL],
    width: usize,
    height: usize,
    weights: [i32; 4],
}

impl Source {
    /// Takes the samples from a place on, which can be outside of the plane.
    fn new(plane: &Plane<u8>, (x, y): (i32, i32), width: usize, height: usize) -> Source {
        let mut samples = [[0; ALL]; ALL];
        let clamp = |at: i32, size: usize| at.clamp(0, size as i32 - 1) as usize;
        let (x, y) = (x - BEFORE as i32, y - BEFORE as i32);
        let count = width + 7;
        let is_inside = x >= 0 && x as usize + count <= plane.width;
        for (row, y) in samples[..height + 7].iter_mut().zip(y..) {
            let from = clamp(y, plane.height) * plane.width;
            let from = &plane.samples[from..from + plane.width];
            if is_inside {
                row[..count].copy_from_slice(&from[x as usize..][..count]);
            } else {
                for (sample, x) in row[..count].iter_mut().zip(x..) {
                    *sample = from[clamp(x, plane.width)];
                }
            }
        }
        Source {
            samples,
            width,
            height,
            weights: [0; 4],
        }
    }

    /// Mixes eight values.
    #[inline(always)]
    fn mix(&self, value: impl Fn(usize) -> i32) -> i32 {
        let sum = |index: usize| self.weights[index] * (value(3 - index) + value(4 + index));
        sum(0) + sum(1) + sum(2) + sum(3)
    }

    /// The samples at a place.
    fn read(&self, (x, y): Place) -> Block {
        let mut block = [[0; MOST]; MOST];
        let (left, top) = (x / 2, y / 2);
        let rows = block[..self.height].iter_mut().enumerate();
        let clamp = |value: i32| value.clamp(0, 255) as u8;
        match (x % 2, y % 2) {
            (0, 0) => {
                for (y, row) in rows {
                    let from = &self.samples[top + y + BEFORE][left + BEFORE..];
                    row[..self.width].copy_from_slice(&from[..self.width]);
                }
            }
            (1, 0) => {
                for (y, row) in rows {
                    let from = &self.samples[top + y + BEFORE][left..];
                    for (sample, from) in row[..self.width].iter_mut().zip(from.windows(8)) {
                        *sample = clamp((self.mix(|at| from[at].into()) + 32) >> 6);
                    }
                }
            }
            (0, _) => {
                for (y, row) in rows {
                    let from: [_; 8] =
                        std::array::from_fn(|at| &self.samples[top + y + at][left + BEFORE..]);
                    for (x, sample) in row[..self.width].iter_mut().enumerate() {
                        *sample = clamp((self.mix(|at| from[at][x].into()) + 32) >> 6);
                    }
                }
            }
            _ => {
                let mut middle = [[0i16; MOST]; ALL];
                for (middle, from) in middle.iter_mut().zip(&self.samples[..self.height + 7]) {
                    let middle = middle[..self.width].iter_mut();
                    for (value, from) in middle.zip(from[left..].windows(8)) {
                        *value = self.mix(|at| from[at].into()) as i16;
                    }
                }
                for (y, row) in rows {
                    let from: [_; 8] = std::array::from_fn(|at| &middle[top + y + at]);
                    for (x, sample) in row[..self.width].iter_mut().enumerate() {
                        *sample = clamp((self.mix(|at| from[at][x].into()) + 2048) >> 12);
                    }
                }
            }
        }
        block
    }
}

/// Predicts a block. The place is in 16ths of a sample.
pub fn predict(
    plane: &Plane<u8>,
    filter: &Filter,
    (x, y): (i32, i32),
    (width, height): (usize, usize),
) -> Block {
    let (part_x, part_y) = ((x & 15) as usize, (y & 15) as usize);
    let mut source = Source::new(plane, (x >> 4, y >> 4), width, height);
    source.weights = filter.weights.map(i32::from);
    if (part_x, part_y) == (0, 0) {
        return source.read((0, 0));
    }
    let pair = pair(part_x, part_y).filter(|_| filter.is_diagonal || part_x * part_y == 0);
    if let Some((first, second, weight)) = pair {
        let mut block = source.read(first);
        if weight < 8 {
            let other = source.read(second);
            for (row, other) in block[..height].iter_mut().zip(&other) {
                for (sample, &other) in row.iter_mut().zip(other) {
                    let sum = weight * i32::from(*sample) + (8 - weight) * i32::from(other);
                    *sample = ((sum + 4) >> 3) as u8;
                }
            }
        }
        return block;
    }
    let (right, down) = (part_x / 8, part_y / 8);
    let (part_x, part_y) = ((part_x % 8) as i32, (part_y % 8) as i32);
    let mut block = source.read((right, down));
    let others = [(1, 0), (0, 1), (1, 1)].map(|(x, y)| source.read((right + x, down + y)));
    for (y, row) in block[..height].iter_mut().enumerate() {
        for (x, sample) in row[..width].iter_mut().enumerate() {
            let [b, c, d] = others.each_ref().map(|other| i32::from(other[y][x]));
            let above = (8 - part_x) * i32::from(*sample) + part_x * b;
            let below = (8 - part_x) * c + part_x * d;
            *sample = (((8 - part_y) * above + part_y * below + 32) >> 6) as u8;
        }
    }
    block
}
