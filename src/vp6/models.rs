//! Probabilities that change from picture to picture.

use super::range::{RangeReader, Tree};
use super::tables::{
    AC_UPDATES, DC_CONTEXTS, DC_UPDATES, INTERLACED_ORDER, LONG_VECTOR_UPDATES, LONG_VECTORS,
    MODE_CHANGES, MODE_COUNTS, ORDER, ORDER_UPDATES, OTHER_MODE_COUNTS, RUN_UPDATES, RUNS,
    SHORT_VECTOR_UPDATES, SHORT_VECTORS, VECTOR_KIND_UPDATES,
};

/// The probabilities for a coefficient.
pub type Values = [u8; 11];

/// Those for a mode after each other one.
pub type ModeProbabilities = [[[u8; 10]; 10]; 3];

/// By how much a count changes, divided by 4.
pub const CHANGE_TREE: &Tree = &[[1, 2], [!2, !1], [3, !0], [4, !3], [5, !4], [!6, !5]];

/// How often each mode follows another one.
#[derive(Debug, Clone)]
pub struct ModeCounts([[[u8; 2]; 10]; 3]);

/// Everything that stays until the next key frame.
#[derive(Debug, Clone)]
pub struct Models {
    pub modes: ModeCounts,
    /// For the two parts of a vector: whether it is a long one, and its sign.
    pub is_long: [u8; 2],
    pub sign: [u8; 2],
    pub short_vectors: [[u8; 7]; 2],
    pub long_vectors: [[u8; 8]; 2],
    /// For luma and for chroma.
    pub dc: [Values; 2],
    /// The same, then for what came before (zero, one or more) and for the group.
    pub ac: [[[Values; 6]; 3]; 2],
    pub runs: [[u8; 14]; 2],
    order: [u8; 64],
    /// Where each coefficient of the stream is in the zigzag.
    pub places: [u8; 64],
}

impl ModeCounts {
    pub fn new() -> ModeCounts {
        ModeCounts(MODE_COUNTS)
    }

    /// Reads what changes.
    pub fn read(&mut self, range: &mut RangeReader) {
        for (counts, index) in self.0.iter_mut().zip(0..) {
            if range.read(174) {
                let choice = range.number(4) as usize;
                *counts = OTHER_MODE_COUNTS[choice][index];
            }
            if !range.read(254) {
                continue;
            }
            for count in counts.as_flattened_mut() {
                if range.read(205) {
                    let is_negative = range.flag();
                    let change = match range.tree(CHANGE_TREE, &MODE_CHANGES) as u8 {
                        0 => range.number(7) as u8,
                        change => change,
                    };
                    let change = change.wrapping_mul(4);
                    *count = match is_negative {
                        true => count.wrapping_sub(change),
                        false => count.wrapping_add(change),
                    };
                }
            }
        }
    }

    /// For each number of vectors nearby and for each last mode: first the probability of the
    /// same mode again, and then those for the nodes of the tree with all modes.
    pub fn probabilities(&self) -> ModeProbabilities {
        self.0.map(|counts| {
            std::array::from_fn(|last| {
                let [same, other] = counts[last].map(u32::from);
                let mut weights = counts.map(|count| 100 * u32::from(count[1]));
                // It would have been the same mode again.
                weights[last] = 0;
                let sum = |modes: &[usize]| modes.iter().map(|&mode| weights[mode]).sum::<u32>();
                let share = |first: &[usize], second: &[usize]| {
                    let first = sum(first);
                    (1 + 255 * first / (1 + first + sum(second))) as u8
                };
                [
                    (255 - 255 * same / (1 + same + other)) as u8,
                    share(&[0, 2, 3, 4], &[1, 7, 5, 6, 8, 9]),
                    share(&[0, 2], &[3, 4]),
                    share(&[1, 7], &[5, 6, 8, 9]),
                    share(&[0], &[2]),
                    share(&[3], &[4]),
                    share(&[1], &[7]),
                    share(&[5, 6], &[8, 9]),
                    share(&[5], &[6]),
                    share(&[8], &[9]),
                ]
            })
        })
    }
}

impl Models {
    /// What a key frame starts with.
    pub fn new(is_interlaced: bool) -> Models {
        let order = match is_interlaced {
            true => INTERLACED_ORDER,
            false => ORDER,
        };
        Models {
            modes: ModeCounts::new(),
            is_long: [0xa2, 0xa4],
            sign: [0x80; 2],
            short_vectors: SHORT_VECTORS,
            long_vectors: LONG_VECTORS,
            dc: [[0x80; 11]; 2],
            ac: [[[[0x80; 11]; 6]; 3]; 2],
            runs: RUNS,
            order,
            places: places(&order),
        }
    }

    /// Reads what changes for modes and vectors.
    pub fn read_vectors(&mut self, range: &mut RangeReader) {
        self.modes.read(range);
        for part in 0..2 {
            let [is_long, sign] = VECTOR_KIND_UPDATES[part];
            update(range, &mut self.is_long[part], is_long);
            update(range, &mut self.sign[part], sign);
        }
        for (models, updates) in self.short_vectors.iter_mut().zip(&SHORT_VECTOR_UPDATES) {
            update_all(range, models, updates);
        }
        for (models, updates) in self.long_vectors.iter_mut().zip(&LONG_VECTOR_UPDATES) {
            update_all(range, models, updates);
        }
    }

    /// Reads what changes for coefficients.
    pub fn read_coefficients(&mut self, range: &mut RangeReader, is_key: bool) {
        let mut last = LastValues::new(is_key);
        for (models, updates) in self.dc.iter_mut().zip(&DC_UPDATES) {
            last.update(range, models, updates);
        }
        if range.flag() {
            for (group, &stays) in self.order.iter_mut().zip(&ORDER_UPDATES).skip(1) {
                if range.read(stays) {
                    *group = range.number(4) as u8;
                }
            }
            self.places = places(&self.order);
        }
        for (models, updates) in self.runs.iter_mut().zip(&RUN_UPDATES) {
            update_all(range, models, updates);
        }
        for (before, updates) in AC_UPDATES.iter().enumerate() {
            for (plane, updates) in updates.iter().enumerate() {
                for (models, updates) in self.ac[plane][before].iter_mut().zip(updates) {
                    last.update(range, models, updates);
                }
            }
        }
    }

    /// The first probabilities of the first coefficient, for luma and chroma and for the number
    /// of blocks nearby that have one.
    pub fn dc_contexts(&self) -> [[[u8; 5]; 3]; 2] {
        self.dc.map(|models| {
            DC_CONTEXTS.map(|context| {
                std::array::from_fn(|node| {
                    let [factor, more] = context[node];
                    let value = ((i32::from(models[node]) * factor + 128) >> 8) + more;
                    value.clamp(1, 255) as u8
                })
            })
        })
    }
}

/// Reads what changes in the probabilities for coefficients. In key frames, those that don't
/// change are the same as the last one that did.
pub struct LastValues {
    last: Values,
    is_key: bool,
}

impl LastValues {
    pub fn new(is_key: bool) -> LastValues {
        LastValues {
            last: [0x80; 11],
            is_key,
        }
    }

    pub fn update(&mut self, range: &mut RangeReader, models: &mut Values, updates: &Values) {
        for ((model, last), &stays) in models.iter_mut().zip(&mut self.last).zip(updates) {
            if range.read(stays) {
                *last = range.probability();
                *model = *last;
            } else if self.is_key {
                *model = *last;
            }
        }
    }
}

pub fn update(range: &mut RangeReader, model: &mut u8, stays: u8) {
    if range.read(stays) {
        *model = range.probability();
    }
}

pub fn update_all(range: &mut RangeReader, models: &mut [u8], updates: &[u8]) {
    for (model, &stays) in models.iter_mut().zip(updates) {
        update(range, model, stays);
    }
}

/// Puts the groups one after the other.
fn places(order: &[u8; 64]) -> [u8; 64] {
    let mut places = std::array::from_fn(|place| place as u8);
    // The first one always comes first. The others keep their order in each group.
    places[1..].sort_by_key(|&place| order[usize::from(place)]);
    places
}
