//! How macroblocks are predicted.

use super::models::{ModeCounts, ModeProbabilities, Models};
use super::range::{RangeReader, Tree};
use super::tables::NEIGHBORS;

/// What a block is predicted from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reference {
    /// There is no such block.
    #[default]
    Missing,
    /// Nothing.
    None,
    /// The last picture.
    Last,
    /// The last key frame, or a later picture that took its place.
    Golden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Intra,
    /// The same place in another picture.
    Still,
    /// With a vector of its own.
    New,
    /// With the nearest vector around it.
    Nearest,
    /// With the next one.
    Near,
    /// With a vector for each block of luma.
    Four,
}

/// All modes in the order of their numbers.
pub const MODES: [(Kind, Reference); 10] = [
    (Kind::Still, Reference::Last),
    (Kind::Intra, Reference::None),
    (Kind::New, Reference::Last),
    (Kind::Nearest, Reference::Last),
    (Kind::Near, Reference::Last),
    (Kind::Still, Reference::Golden),
    (Kind::New, Reference::Golden),
    (Kind::Four, Reference::Last),
    (Kind::Nearest, Reference::Golden),
    (Kind::Near, Reference::Golden),
];

pub const MODE_TREE: &Tree = &[
    [1, 2],
    [3, 4],
    [5, 6],
    [!0, !2],
    [!3, !4],
    [!1, !7],
    [7, 8],
    [!5, !6],
    [!8, !9],
];

/// The size of one part of a short vector.
pub const SHORT_TREE: &Tree = &[
    [1, 4],
    [2, 3],
    [!0, !1],
    [!2, !3],
    [5, 6],
    [!4, !5],
    [!6, !7],
];

/// In quarters of samples of luma, across and down.
pub type Vector = [i16; 2];

#[derive(Debug, Clone, Copy)]
pub struct Prediction {
    pub reference: Reference,
    /// For each block. Those for chroma are in eighths of its samples.
    pub vectors: [Vector; 6],
}

impl Prediction {
    pub const INTRA: Prediction = Prediction {
        reference: Reference::None,
        vectors: [[0; 2]; 6],
    };
}

/// Vectors around a macroblock with the same reference.
pub struct Nearby {
    pub vectors: [Vector; 2],
    pub count: usize,
    /// Whether the first one is right above or to the left.
    pub is_next: bool,
}

/// Reads the predictions of a picture.
pub struct ModeReader {
    columns: usize,
    pub probabilities: ModeProbabilities,
    pub last_mode: usize,
    /// All macroblocks up to this one.
    pub before: Vec<(Reference, Vector)>,
}

impl ModeReader {
    pub fn new(counts: &ModeCounts, columns: usize, rows: usize) -> ModeReader {
        ModeReader {
            columns,
            probabilities: counts.probabilities(),
            last_mode: 0,
            before: Vec::with_capacity(columns * rows),
        }
    }

    pub fn nearby(&self, reference: Reference) -> Nearby {
        let index = self.before.len();
        let (x, y) = ((index % self.columns) as i32, (index / self.columns) as i32);
        let mut nearby = Nearby {
            vectors: [[0; 2]; 2],
            count: 0,
            is_next: false,
        };
        for (number, [left, up]) in NEIGHBORS.iter().enumerate() {
            let (x, y) = (x + left, y + up);
            if x < 0 || x >= self.columns as i32 || y < 0 {
                continue;
            }
            let (other, vector) = self.before[y as usize * self.columns + x as usize];
            if other != reference || vector == [0; 2] || vector == nearby.vectors[0] {
                continue;
            }
            nearby.vectors[nearby.count] = vector;
            nearby.count += 1;
            if nearby.count == 2 {
                break;
            }
            nearby.is_next = number < 2;
        }
        nearby
    }

    /// Reads the next macroblock. `read_vector` is for vectors of its own.
    pub fn read(
        &mut self,
        range: &mut RangeReader,
        read_vector: impl Fn(&mut RangeReader, &Nearby) -> Vector,
    ) -> Prediction {
        let mut nearby = self.nearby(Reference::Last);
        // The order is two, none and one.
        let probabilities = &self.probabilities[(nearby.count + 1) % 3][self.last_mode];
        if !range.read(probabilities[0]) {
            self.last_mode = range.tree(MODE_TREE, &probabilities[1..]);
        }
        let (kind, reference) = MODES[self.last_mode];
        if reference == Reference::Golden {
            nearby = self.nearby(reference);
        }
        let vectors = match kind {
            Kind::Intra | Kind::Still => [[0; 2]; 6],
            Kind::New => [read_vector(range, &nearby); 6],
            Kind::Nearest => [nearby.vectors[0]; 6],
            Kind::Near => [nearby.vectors[1]; 6],
            Kind::Four => {
                let kinds = [0; 4].map(|_| range.number(2));
                let vectors = kinds.map(|kind| match kind {
                    0 => [0; 2],
                    1 => read_vector(range, &nearby),
                    kind => nearby.vectors[kind as usize - 2],
                });
                let mean = [0, 1].map(|part| {
                    let sum: i32 = vectors.iter().map(|vector| i32::from(vector[part])).sum();
                    // Halves are rounded away from zero.
                    ((sum + 2 - i32::from(sum <= 0)) >> 2) as i16
                });
                let [a, b, c, d] = vectors;
                [a, b, c, d, mean, mean]
            }
        };
        self.before.push((reference, vectors[3]));
        Prediction { reference, vectors }
    }
}

/// Reads a vector as the difference to the one next to it.
pub fn read_vector(range: &mut RangeReader, models: &Models, nearby: &Nearby) -> Vector {
    let mut vector = match nearby.is_next {
        true => nearby.vectors[0],
        false => [0; 2],
    };
    for (part, value) in vector.iter_mut().enumerate() {
        let mut size = 0;
        if range.read(models.is_long[part]) {
            let bits = &models.long_vectors[part];
            for bit in [0, 1, 2, 7, 6, 5, 4] {
                size |= i16::from(range.read(bits[bit])) << bit;
            }
            // Less than 8 would have been a short one.
            if size < 16 || range.read(bits[3]) {
                size |= 8;
            }
        } else {
            size = range.tree(SHORT_TREE, &models.short_vectors[part]) as i16;
        }
        if size > 0 && range.read(models.sign[part]) {
            size = -size;
        }
        *value = value.wrapping_add(size);
    }
    vector
}
