//! How macroblocks are predicted.

use crate::error::{Error, Result};
use crate::vp6::modes::SHORT_TREE;
use crate::vp6::range::{RangeReader, Tree};

use super::header::{Feature, Probabilities};
use super::tables::{KINDS, NEIGHBORS, SMALL_MODES};

/// In quarters of a sample of luma, across and down.
pub type Vector = [i16; 2];

/// What a picture is predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reference {
    /// The last picture.
    Last,
    /// The last key frame, or a later picture that took its place.
    Golden,
}

/// The modes of whole planes of a macroblock, in the order of their numbers in the trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Mean,
    Left,
    Above,
    /// From the sides, by how much they differ from the corner.
    Gradient,
}

const MODES: [Mode; 4] = [Mode::Mean, Mode::Left, Mode::Above, Mode::Gradient];

/// The mode for a macroblock whose 4x4 blocks have their own.
const SMALL: usize = 4;

/// The modes of 4x4 blocks that whole macroblocks count as.
const SMALL_MEAN: u8 = 2;
const SMALL_GRADIENT: u8 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prediction {
    /// From the same picture.
    Intra { luma: Mode, chroma: Mode },
    /// The same with a mode for each 4x4 block of luma.
    Small { luma: [u8; 16], chroma: Mode },
    Inter {
        reference: Reference,
        /// For each 4x4 block.
        vectors: [Vector; 16],
        /// Whether these can be different ones for the 4x4 blocks.
        is_split: bool,
    },
}

impl Prediction {
    /// The vectors that count for the macroblocks around.
    fn vectors(&self) -> [Vector; 16] {
        match self {
            Prediction::Inter { vectors, .. } => *vectors,
            _ => [[0; 2]; 16],
        }
    }
}

const KEY_MODE_TREE: &Tree = &[[!4, 1], [2, 3], [!0, !2], [!1, !3]];
const MODE_TREE: &Tree = &[[!0, 1], [2, 3], [!2, !1], [!3, !4]];
const CHROMA_TREE: &Tree = &[[!0, 1], [!2, 2], [!1, !3]];
const SMALL_TREE: &Tree = &[
    [!2, 1],
    [!9, 2],
    [!0, 3],
    [4, 6],
    [!1, 5],
    [!4, !5],
    [!3, 7],
    [!7, 8],
    [!6, !8],
];

const KEY_MODE: [u8; 4] = [145, 156, 163, 128];
const KEY_CHROMA: [u8; 3] = [142, 114, 183];
const SMALL_MODE: [u8; 9] = [120, 90, 79, 133, 87, 85, 80, 111, 151];

/// The parts that a macroblock can have: 4x4 blocks, 8x8 blocks, and two halves.
const PART_TREE: &Tree = &[[!0, 1], [!1, 2], [!2, !3]];
const PARTS: [u8; 3] = [110, 111, 150];

/// Where the vector of a part comes from: the left, above, nowhere, or a new one.
const PART_VECTOR_TREE: &Tree = &[[!0, 1], [!1, 2], [!2, !3]];
const PART_VECTORS: [u8; 3] = [180, 162, 25];

const FEATURE_TREE: &Tree = &[[1, 2], [!0, !1], [!2, !3]];

/// Reads the predictions of a picture.
pub struct ModeReader<'a> {
    pub is_key: bool,
    /// Some streams look a bit too far at the edges of the picture.
    pub profile: u8,
    pub columns: usize,
    pub probabilities: &'a Probabilities,
    pub features: &'a [Option<Feature>; 4],
    /// All macroblocks up to this one.
    pub before: Vec<Prediction>,
    /// The modes of the 4x4 blocks above, and of those to the left.
    above: Vec<[u8; 4]>,
    left: [u8; 4],
}

impl<'a> ModeReader<'a> {
    pub fn new(
        (is_key, profile): (bool, u8),
        columns: usize,
        probabilities: &'a Probabilities,
        features: &'a [Option<Feature>; 4],
    ) -> ModeReader<'a> {
        ModeReader {
            is_key,
            profile,
            columns,
            probabilities,
            features,
            before: Vec::new(),
            above: vec![[SMALL_MEAN; 4]; columns],
            left: [SMALL_MEAN; 4],
        }
    }

    /// Reads the next macroblock.
    pub fn read(&mut self, range: &mut RangeReader) -> Result<()> {
        for feature in self.features.iter().flatten() {
            if range.read(feature.is_there) {
                range.tree(FEATURE_TREE, &feature.index);
                return Err(Error::Unsupported("macroblocks with special features"));
            }
        }
        let column = self.before.len() % self.columns;
        if column == 0 {
            self.left = [SMALL_MEAN; 4];
        }
        let prediction = if self.is_key {
            let mode = range.tree(KEY_MODE_TREE, &KEY_MODE);
            self.read_intra(range, mode, column)
        } else if !range.read(self.probabilities.is_inter) {
            let mode = range.tree(MODE_TREE, &self.probabilities.modes);
            self.read_intra(range, mode, column)
        } else {
            let reference = match range.read(self.probabilities.is_golden) {
                true => Reference::Golden,
                false => Reference::Last,
            };
            let (vectors, is_split) = self.read_vectors(range);
            Prediction::Inter {
                reference,
                vectors,
                is_split,
            }
        };
        self.before.push(prediction);
        Ok(())
    }

    fn read_intra(&mut self, range: &mut RangeReader, mode: usize, column: usize) -> Prediction {
        let above = &mut self.above[column];
        let mut luma = [0; 16];
        if mode == SMALL {
            for (index, mode) in luma.iter_mut().enumerate() {
                let (x, y) = (index % 4, index / 4);
                let probabilities = match self.is_key {
                    true => &SMALL_MODES[usize::from(above[x])][usize::from(self.left[y])],
                    false => &SMALL_MODE,
                };
                *mode = range.tree(SMALL_TREE, probabilities) as u8;
                above[x] = *mode;
                self.left[y] = *mode;
            }
        } else {
            let same = match MODES[mode] {
                Mode::Mean => SMALL_MEAN,
                _ => SMALL_GRADIENT,
            };
            *above = [same; 4];
            self.left = [same; 4];
        }
        let probabilities = match self.is_key {
            true => &KEY_CHROMA,
            false => &self.probabilities.chroma_modes,
        };
        let chroma = MODES[range.tree(CHROMA_TREE, probabilities)];
        match MODES.get(mode) {
            Some(&luma) => Prediction::Intra { luma, chroma },
            None => Prediction::Small { luma, chroma },
        }
    }

    /// Looks at the vectors nearby. Returns the two that count most, and how much no vector
    /// and these two count.
    pub fn nearby(&self) -> ([Vector; 2], [u8; 3]) {
        let mut found = [[0; 2]; 2];
        let mut counts = [0; 3];
        let index = self.before.len() as i32;
        let columns = self.columns as i32;
        // The first decoder had another column to the right, and did not see that this way, some
        // places are on the other side of the picture.
        let width = columns + 1;
        let (x, y) = (index % columns, index / columns);
        for (right, down, block, count) in NEIGHBORS {
            let place = (y + down) * width + x + right;
            let is_there = place >= i32::from(self.profile == 0) && place % width != width - 1;
            // With a single column, this can be the macroblock itself.
            let other = is_there
                .then(|| {
                    self.before
                        .get((place / width * columns + place % width) as usize)
                })
                .flatten();
            let vector = other.map_or([0; 2], |other| other.vectors()[block]);
            let kind = if vector == [0; 2] {
                0
            } else if let Some(kind) = (0..2).find(|&i| found[i] == vector || found[i] == [0; 2]) {
                found[kind] = vector;
                kind + 1
            } else {
                continue;
            };
            counts[kind] += count;
        }
        (found, counts)
    }

    /// Reads the vectors for the 4x4 blocks, and whether they can be different ones.
    fn read_vectors(&self, range: &mut RangeReader) -> ([Vector; 16], bool) {
        let (found, counts) = self.nearby();
        let probability = |count: usize, node: usize| KINDS[usize::from(counts[count])][node];
        if !range.read(probability(0, 0)) {
            return ([[0; 2]; 16], false);
        }
        if !range.read(probability(1, 1)) {
            return ([found[0]; 16], false);
        }
        if !range.read(probability(2, 2)) {
            return ([found[1]; 16], false);
        }
        let base = base(found, counts);
        if !range.read(probability(2, 3)) {
            return ([self.read_vector(range, base); 16], false);
        }
        let parts = range.tree(PART_TREE, &PARTS);
        let mut vectors = [[0; 2]; 16];
        let index = self.before.len();
        let left = match index % self.columns {
            0 => [[0; 2]; 16],
            _ => self.before[index - 1].vectors(),
        };
        let above = match index.checked_sub(self.columns) {
            Some(above) => self.before[above].vectors(),
            None => [[0; 2]; 16],
        };
        for part in 0..16 {
            let blocks = blocks(parts, part);
            let Some(&first) = blocks.first() else {
                break;
            };
            let left = if first % 4 == 0 {
                left[first + 3]
            } else {
                vectors[first - 1]
            };
            let above = if first < 4 {
                above[first + 12]
            } else {
                vectors[first - 4]
            };
            let vector = match range.tree(PART_VECTOR_TREE, &PART_VECTORS) {
                0 => left,
                1 => above,
                2 => [0; 2],
                _ => self.read_vector(range, base),
            };
            blocks.iter().for_each(|&block| vectors[block] = vector);
        }
        (vectors, true)
    }

    fn read_vector(&self, range: &mut RangeReader, base: Vector) -> Vector {
        let [down, across] = self.probabilities.vectors.each_ref().map(|models| {
            let mut size = 0;
            if range.read(models[0]) {
                let bits = &models[9..];
                for bit in [0, 1, 2, 7, 6, 5, 4] {
                    size |= i16::from(range.read(bits[bit])) << bit;
                }
                // Less than 8 would have been a short one.
                if size < 16 || range.read(bits[3]) {
                    size |= 8;
                }
            } else {
                size = range.tree(SHORT_TREE, &models[2..]) as i16;
            }
            if size > 0 && range.read(models[1]) {
                -size
            } else {
                size
            }
        });
        [base[0].wrapping_add(across), base[1].wrapping_add(down)]
    }
}

/// The vector that new ones are added to.
pub fn base(found: [Vector; 2], [none, first, second]: [u8; 3]) -> Vector {
    let (vector, count) = match first > second {
        true => (found[0], first),
        false => (found[1], second),
    };
    if none > count { [0; 2] } else { vector }
}

/// The 4x4 blocks of a part, if there are so many parts.
pub fn blocks(parts: usize, part: usize) -> Vec<usize> {
    let part_of = |block: usize| {
        let (x, y) = (block % 4, block / 4);
        match parts {
            0 => block,
            1 => y / 2 * 2 + x / 2,
            2 => y / 2,
            _ => x / 2,
        }
    };
    (0..16).filter(|&block| part_of(block) == part).collect()
}
