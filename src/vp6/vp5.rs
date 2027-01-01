//! What is different in VP5. It has only whole and half samples, and all data is in one part.

use crate::error::{Error, Result};
use crate::scan::ZIGZAG;

use super::coefficients::{ABOVE, Block, Ends, LARGE_TREE, LEFT, read_large};
use super::header::Settings;
use super::models::{LastValues, ModeCounts, Values, update_all};
use super::modes::{ModeReader, Prediction, SHORT_TREE, Vector};
use super::range::RangeReader;
use super::tables5::{AC_CONTEXTS, AC_UPDATES, DC_CONTEXTS, DC_UPDATES, GROUPS, VECTOR_UPDATES};

/// The start of a picture.
pub struct Header<'a> {
    pub is_key: bool,
    pub quality: usize,
    /// Everything after it.
    pub range: RangeReader<'a>,
}

impl<'a> Header<'a> {
    /// Changes `settings`, which can only be missing before a key frame.
    pub fn read(data: &'a [u8], settings: &mut Option<Settings>) -> Result<Header<'a>> {
        if data.is_empty() {
            return Err(Error::UnexpectedEnd);
        }
        let mut range = RangeReader::new(data);
        let is_key = !range.flag();
        range.flag();
        let quality = range.number(6) as usize;
        if is_key {
            range.number(8);
            if range.number(5) > 5 {
                return Err(Error::Invalid("the version"));
            }
            range.number(2);
            let is_interlaced = range.flag();
            let [rows, columns] = [0; 2].map(|_| range.number(8) as usize);
            // The size to show it at, and how to stretch it.
            let shown = [0; 2].map(|_| range.number(8) as usize);
            range.number(2);
            if rows == 0 || columns == 0 {
                return Err(Error::Invalid("the picture has no size"));
            }
            if !(1..=rows).contains(&shown[0]) || !(1..=columns).contains(&shown[1]) {
                return Err(Error::Invalid("the size to show"));
            }
            *settings = Some(Settings::vp5(is_interlaced, columns, rows));
        } else if settings.is_none() {
            return Err(Error::Missing("the key frame"));
        }
        Ok(Header {
            is_key,
            quality,
            range,
        })
    }
}

/// Everything that stays until the next key frame.
#[derive(Debug, Clone)]
pub struct Models {
    pub modes: ModeCounts,
    /// For both parts of a vector: whether it is not 0, its sign, the two lowest bits and the
    /// tree for the rest.
    pub vectors: [[u8; 11]; 2],
    /// For luma and for chroma.
    pub dc: [Values; 2],
    /// The same, then for what came before (zero, one or more) and for the group.
    pub ac: [[[Values; 6]; 3]; 2],
}

impl Models {
    /// What a key frame starts with.
    pub fn new() -> Models {
        let mut vector = [0x80; 11];
        vector[2] = 0x55;
        Models {
            modes: ModeCounts::new(),
            vectors: [vector; 2],
            dc: [[0x80; 11]; 2],
            ac: [[[[0x80; 11]; 6]; 3]; 2],
        }
    }

    /// Reads what changes in a picture.
    pub fn read(&mut self, range: &mut RangeReader, is_key: bool) {
        if !is_key {
            self.modes.read(range);
            for part in [0..4, 4..11] {
                for (models, updates) in self.vectors.iter_mut().zip(&VECTOR_UPDATES) {
                    update_all(range, &mut models[part.clone()], &updates[part.clone()]);
                }
            }
        }
        let mut last = LastValues::new(is_key);
        for (models, updates) in self.dc.iter_mut().zip(&DC_UPDATES) {
            last.update(range, models, updates);
        }
        for (before, updates) in AC_UPDATES.iter().enumerate() {
            for (plane, updates) in updates.iter().enumerate() {
                for (models, updates) in self.ac[plane][before].iter_mut().zip(updates) {
                    last.update(range, models, updates);
                }
            }
        }
    }

    pub fn read_vector(&self, range: &mut RangeReader) -> Vector {
        self.vectors.each_ref().map(|models| {
            if !range.read(models[0]) {
                return 0;
            }
            let is_negative = range.read(models[1]);
            let low = [0, 1].map(|bit| i16::from(range.read(models[2 + bit])) << bit);
            let size = low[0] | low[1] | (range.tree(SHORT_TREE, &models[4..]) as i16) << 2;
            if is_negative { -size } else { size }
        })
    }
}

/// The first five probabilities, which depend on what is nearby.
type Nodes = [u8; 5];

fn mix(values: &Values, context: impl Fn(usize) -> [i32; 2]) -> Nodes {
    std::array::from_fn(|node| {
        let [factor, more] = context(node);
        let value = ((i32::from(values[node]) * factor + 128) >> 8) + more;
        value.clamp(1, 254) as u8
    })
}

/// What each coefficient of the last block was: 0 to 4 for its size, and 5 if it was after the
/// end.
struct Last {
    sizes: [u8; 64],
    /// How many there were.
    count: usize,
}

impl Last {
    const START: Last = Last {
        sizes: [0; 64],
        count: 24,
    };
}

/// Reads the macroblocks of a picture.
pub struct Reader<'a> {
    pub range: RangeReader<'a>,
    models: &'a Models,
    modes: Option<ModeReader>,
    dc: [Vec<Nodes>; 2],
    ac: [[[[Nodes; 6]; 3]; 3]; 2],
    factor: i16,
    ends: Ends,
    /// The blocks to the left: those of luma in both rows, and then those of chroma.
    left: [Last; 4],
    /// The size of the first coefficient in the blocks above.
    above: Vec<[u8; 4]>,
}

impl<'a> Reader<'a> {
    /// `range` is at the start of the macroblocks.
    pub fn new(
        range: RangeReader<'a>,
        settings: &Settings,
        models: &'a Models,
        modes: Option<ModeReader>,
        factor: i16,
    ) -> Reader<'a> {
        let dc = models.dc.each_ref().map(|values| {
            let contexts = (0..36).map(|context| mix(values, |node| DC_CONTEXTS[node][context]));
            contexts.collect()
        });
        let ac = models.ac.each_ref().map(|models| {
            std::array::from_fn(|before| {
                std::array::from_fn(|group| {
                    let contexts = &AC_CONTEXTS[before][group];
                    std::array::from_fn(|context| {
                        mix(&models[before][group], |node| contexts[node][context])
                    })
                })
            })
        });
        Reader {
            range,
            models,
            modes,
            dc,
            ac,
            factor,
            ends: Ends::default(),
            left: [Last::START; 4],
            above: vec![[0; 4]; settings.columns],
        }
    }

    pub fn prediction(&mut self) -> Prediction {
        let Some(modes) = &mut self.modes else {
            return Prediction::INTRA;
        };
        let models = self.models;
        let mut prediction = modes.read(&mut self.range, |range, _| models.read_vector(range));
        // They are in halves of samples of luma.
        for vector in &mut prediction.vectors {
            *vector = vector.map(|part| 2 * part);
        }
        prediction
    }

    pub fn coefficients(&mut self, column: usize, blocks: &mut [Block; 6]) -> Result<()> {
        if column == 0 {
            self.left = [Last::START; 4];
        }
        self.ends.check(&self.range)?;
        for (index, block) in blocks.iter_mut().enumerate() {
            self.read_block(index, column, block);
        }
        Ok(())
    }

    fn read_block(&mut self, number: usize, column: usize, block: &mut Block) {
        let plane = usize::from(number >= 4);
        let range = &mut self.range;
        let last = &mut self.left[LEFT[number]];
        let above = &mut self.above[column][ABOVE[number]];
        let models = &self.models.ac[plane];
        let mut values = &self.models.dc[plane];
        let mut nodes = &self.dc[plane][usize::from(6 * last.sizes[0] + *above)];
        let mut index = 0;
        // What came before: 0 for a zero, 1 for a one, and 2 for more.
        let mut before = 1;
        loop {
            if range.read(nodes[0]) {
                let (size, value) = read_value(range, nodes, values);
                last.sizes[index] = size;
                before = if size == 1 { 1 } else { 2 };
                block.values[usize::from(ZIGZAG[index])] = match index {
                    0 => value,
                    _ => value.wrapping_mul(self.factor),
                };
            } else {
                // After zeros there is always something else.
                if before > 0 && !range.read(nodes[1]) {
                    break;
                }
                before = 0;
                last.sizes[index] = 0;
            }
            index += 1;
            if index == 64 {
                break;
            }
            let group = usize::from(GROUPS[index]);
            values = &models[before][group];
            nodes = match self.ac[plane][before].get(group) {
                Some(contexts) => &contexts[usize::from(last.sizes[index])],
                None => values.first_chunk().unwrap(),
            };
        }
        let count = last.count.min(24);
        last.count = index;
        if index < count {
            last.sizes[index..=count].fill(5);
        }
        *above = last.sizes[0];
        block.count = index.min(63);
    }
}

/// Reads a coefficient that is not 0, and how large it is, from 1 to 4.
#[inline(always)]
fn read_value(range: &mut RangeReader, nodes: &Nodes, values: &Values) -> (u8, i16) {
    let (size, value, is_negative) = if !range.read(nodes[2]) {
        (1, 1, range.flag())
    } else if range.read(nodes[3]) {
        let token = range.tree(LARGE_TREE, &values[6..]);
        // The sign is in the middle here.
        let is_negative = range.flag();
        (4, read_large(range, token), is_negative)
    } else if range.read(nodes[4]) {
        let value = 3 + i16::from(range.read(values[5]));
        (3, value, range.flag())
    } else {
        (2, 2, range.flag())
    };
    (size, if is_negative { -value } else { value })
}
