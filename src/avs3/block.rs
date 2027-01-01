//! Reads the blocks of AVS3 and puts them together. The filters come later, for the whole
//! picture.

use super::arithmetic::{Arithmetic, Contexts};
use super::intra::{self, RAW};
use super::motion::{self, Place};
use super::residue::{self, Matrices, Quantizer};
use super::transform::{self, Block, Plan, Second};
use super::vectors::{
    AFFINE_STEPS, Affine, Colocated, Finder, INTRA, MISSING, Map, Motion, Precise, Unit, add,
};
use super::{PictureKind, Sequence, vectors};
use crate::avs2::arithmetic::Coder;
use crate::avs2::block::chroma_quantizer;
use crate::avs2::filter::{NO_FILTERS, Tree};
use crate::avs2::intra::{ACROSS, Around, DC, DOWN, Neighbours, SMOOTH};
use crate::avs2::motion::{NOTHING, Vector};
use crate::avs2::offsets;
use crate::error::{Error, Result};
use crate::picture::{Picture, Sample};
use std::sync::Arc;

/// The edges of 4x4 samples that are filtered. Bits for an upper edge follow those for the left
/// one.
pub const LUMA_EDGE: u8 = 1;
pub const ANY_EDGE: u8 = 3;
pub const TOP_SHIFT: u32 = 2;
/// The block is predicted from its neighbours, or it has coefficients.
const IS_BUSY: u8 = 16;

/// A picture while it is put together.
pub struct Canvas<S> {
    pub picture: Picture<S>,
    pub map: Map,
    /// For each unit which of its edges are filtered.
    pub marks: Vec<u8>,
    pub trees: Vec<Tree>,
    /// For each of the largest blocks.
    pub quantizers: Vec<u8>,
    pub patches: Vec<u8>,
    pub is_done: Vec<bool>,
}

impl<S: Sample> Canvas<S> {
    pub fn new(picture: Picture<S>, tree_size: u32) -> Canvas<S> {
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let trees = width.div_ceil(1 << tree_size) * height.div_ceil(1 << tree_size);
        Canvas {
            picture,
            map: Map::new(width / 4, height / 4),
            marks: vec![0; (width / 4) * (height / 4)],
            trees: vec![NO_FILTERS; trees],
            quantizers: vec![0; trees],
            patches: vec![u8::MAX; trees],
            is_done: vec![false; trees],
        }
    }

    /// Takes one of the largest blocks from another picture, if there is one, and forgets what
    /// is known about it.
    pub fn replace(&mut self, tree: usize, level: u32, source: Option<&Picture<S>>) {
        let columns = self.map.columns * 4;
        let trees = columns.div_ceil(1 << level);
        let (x, y) = ((tree % trees) << level, (tree / trees) << level);
        for row in y / 4..((y + (1 << level)) / 4).min(self.map.rows) {
            let units = row * self.map.columns;
            let range = units + x / 4..units + ((x + (1 << level)) / 4).min(self.map.columns);
            self.map.motion[range.clone()].fill(INTRA);
            self.marks[range].fill(0);
        }
        self.trees[tree] = NO_FILTERS;
        let Some(source) = source else { return };
        let planes = self.picture.planes.iter_mut().zip(&source.planes);
        for (number, (plane, source)) in planes.enumerate() {
            let shift = usize::from(number > 0);
            let (x, y, size) = (x >> shift, y >> shift, 1usize << level >> shift);
            let stride = plane.width;
            let end = (x + size).min(stride);
            let rows = plane.samples.chunks_mut(stride);
            let rows = rows.zip(source.samples.chunks(stride));
            for (row, source) in rows.skip(y).take(size) {
                row[x..end].copy_from_slice(&source[x..end]);
            }
        }
    }
}

/// A picture that others are predicted from.
#[derive(Debug)]
pub struct Reference<S> {
    pub picture: Arc<Picture<S>>,
    pub motion: Vec<Motion>,
    /// How far its own references of the first list are away.
    pub distances: Vec<i32>,
    /// The place in time.
    pub time: i64,
}

/// What all patches of a picture have in common.
pub struct Scene<'a, S> {
    pub sequence: &'a Sequence,
    pub kind: PictureKind,
    pub references: &'a [Vec<Arc<Reference<S>>>; 2],
    pub distances: &'a [Vec<i32>; 2],
    /// What is added to the quantizer for Cb and Cr.
    pub chroma_quantizers: [i32; 2],
    pub matrices: Option<&'a Matrices>,
    /// Whether the edges of blocks are filtered.
    pub has_edges: bool,
    /// For which planes the adaptive loop filter is used.
    pub is_filtered: [bool; 3],
    /// Whether the parts of turning blocks always have 8x8 samples.
    pub has_large_parts: bool,
}

/// Memory for one block.
pub struct Room {
    block: Block,
    prediction: [i32; 64 * 64],
    targets: [Vec<u16>; 2],
    motion: motion::Room,
    vectors: [Vec<Precise>; 2],
}

impl Room {
    pub fn new() -> Box<Room> {
        Box::new(Room {
            block: [0; 64 * 64],
            prediction: [0; 64 * 64],
            targets: [vec![0; 128 * 128], vec![0; 128 * 128]],
            motion: motion::Room::new(),
            vectors: [Vec::new(), Vec::new()],
        })
    }
}

/// Which planes a block is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Planes {
    All,
    Luma,
    Chroma,
}

/// A block, in samples of luma.
#[derive(Debug, Clone, Copy)]
struct Area {
    x: usize,
    y: usize,
    /// The logarithms of the width and the height.
    levels: (u32, u32),
}

impl Area {
    fn width(&self) -> usize {
        1 << self.levels.0
    }

    fn height(&self) -> usize {
        1 << self.levels.1
    }

    /// The logarithm of the number of samples.
    fn level(&self) -> u32 {
        self.levels.0 + self.levels.1
    }

    fn is_large(&self) -> bool {
        self.levels.0 > 6 || self.levels.1 > 6
    }

    /// A part of it. The place is in quarters of the size, and the size is made smaller by
    /// these shifts.
    fn part(&self, place: (usize, usize), smaller: (u32, u32)) -> Area {
        Area {
            x: self.x + place.0 * self.width() / 4,
            y: self.y + place.1 * self.height() / 4,
            levels: (self.levels.0 - smaller.0, self.levels.1 - smaller.1),
        }
    }
}

/// How a block is divided into smaller ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Split {
    Quarters,
    /// Two blocks side by side.
    Columns,
    /// Two blocks on top of each other.
    Rows,
    /// Two in the middle on top of each other, and a narrow one on each side.
    SideColumns,
    SideRows,
}

impl Split {
    fn parts(self, area: Area) -> Vec<Area> {
        let part = |x: usize, y: usize, width: u32, height: u32| area.part((x, y), (width, height));
        match self {
            Split::Quarters => vec![
                part(0, 0, 1, 1),
                part(2, 0, 1, 1),
                part(0, 2, 1, 1),
                part(2, 2, 1, 1),
            ],
            Split::Columns => vec![part(0, 0, 1, 0), part(2, 0, 1, 0)],
            Split::Rows => vec![part(0, 0, 0, 1), part(0, 2, 0, 1)],
            Split::SideColumns => vec![
                part(0, 0, 2, 0),
                part(1, 0, 1, 1),
                part(1, 2, 1, 1),
                part(3, 0, 2, 0),
            ],
            Split::SideRows => vec![
                part(0, 0, 0, 2),
                part(0, 1, 1, 1),
                part(2, 1, 1, 1),
                part(0, 3, 0, 2),
            ],
        }
    }

    /// Whether the smaller blocks only have luma, because chroma would get too small.
    fn is_only_luma(self, area: Area) -> bool {
        let (width, height) = area.levels;
        match self {
            Split::Quarters | Split::Columns => width == 3,
            Split::Rows => height == 3,
            Split::SideColumns => width == 4 || height == 3,
            Split::SideRows => height == 4 || width == 3,
        }
    }
}

/// How an intra block is divided for the prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parts {
    One,
    /// Two or four parts on top of each other. The smaller one of two comes first or last.
    Rows,
    RowsTop,
    RowsBottom,
    /// Side by side.
    Columns,
    ColumnsLeft,
    ColumnsRight,
}

impl Parts {
    /// For each quarter of the block which part it belongs to.
    fn numbers(self) -> [usize; 4] {
        match self {
            Parts::One => [0; 4],
            Parts::Rows | Parts::Columns => [0, 1, 2, 3],
            Parts::RowsTop | Parts::ColumnsLeft => [0, 1, 1, 1],
            Parts::RowsBottom | Parts::ColumnsRight => [0, 0, 0, 1],
        }
    }

    fn has_rows(self) -> bool {
        matches!(self, Parts::Rows | Parts::RowsTop | Parts::RowsBottom)
    }
}

/// How a block is divided for the transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transforms {
    One,
    Rows,
    Columns,
    Quarters,
}

impl Transforms {
    fn count(self) -> usize {
        if self == Transforms::One { 1 } else { 4 }
    }

    fn part(self, area: Area, number: usize) -> Area {
        match self {
            Transforms::One => area,
            Transforms::Rows => area.part((0, number), (0, 2)),
            Transforms::Columns => area.part((number, 0), (2, 0)),
            Transforms::Quarters => area.part((number % 2 * 2, number / 2 * 2), (1, 1)),
        }
    }
}

/// Which blocks of coefficients there are.
#[derive(Debug, Clone, Copy)]
struct Pattern {
    transforms: Transforms,
    luma: [bool; 4],
    chroma: [bool; 2],
}

const NOTHING_LEFT: Pattern = Pattern {
    transforms: Transforms::One,
    luma: [false; 4],
    chroma: [false; 2],
};

/// How a block moves.
#[derive(Debug, Clone, Copy)]
enum Movement {
    Whole(Motion),
    Parts(Affine),
}

/// How chroma is predicted from its neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChromaMode {
    LikeLuma,
    Other(u8),
    /// It follows from the samples of luma.
    FromLuma,
}

/// Modes of chroma that are not the one of luma.
const CHROMA_MODES: [u8; 4] = [DC, ACROSS, DOWN, SMOOTH];

/// What can still happen in a block, from the blocks around it.
#[derive(Debug, Clone, Copy)]
struct Node {
    /// How many times it was divided into quarters, and how many times in other ways.
    quarters: u32,
    others: u32,
    /// Whether all blocks in it are intra blocks, or none are.
    only_intra: Option<bool>,
    planes: Planes,
}

/// Reads one patch.
pub struct Patch<'a, 'b, S> {
    pub scene: &'a Scene<'a, S>,
    pub canvas: &'a mut Canvas<S>,
    pub coder: Arithmetic<'b>,
    pub contexts: Box<Contexts>,
    pub number: u8,
    pub quantizer: i32,
    /// Whether the largest blocks can have another quantizer.
    pub has_differences: bool,
    pub had_difference: bool,
    /// For which planes there are sample adaptive offsets.
    pub has_offsets: [bool; 3],
    /// The motion of the last blocks.
    pub history: Vec<Motion>,
    pub room: Box<Room>,
}

impl<S: Sample> Patch<'_, '_, S> {
    fn width(&self) -> usize {
        self.canvas.picture.planes[0].width
    }

    fn height(&self) -> usize {
        self.canvas.picture.planes[0].height
    }

    /// Reads one of the largest blocks.
    pub fn read_tree(&mut self, column: usize, row: usize) -> Result<()> {
        let level = self.scene.sequence.tree_size;
        let columns = self.width().div_ceil(1 << level);
        let tree = row * columns + column;
        if column == 0 {
            self.history.clear();
        }
        self.canvas.patches[tree] = self.number;
        if self.has_differences {
            let difference = self.read_difference()?;
            self.had_difference = difference != 0;
            let most = 63 + 8 * (self.scene.sequence.bits as i32 - 8);
            self.quantizer = (self.quantizer + difference).clamp(0, most);
        }
        self.canvas.quantizers[tree] = self.quantizer as u8;
        if self.has_offsets != [false; 3] {
            let offsets = |has: bool, tree: usize| {
                let is_same = has && self.canvas.patches[tree] == self.number;
                is_same.then(|| self.canvas.trees[tree].offsets)
            };
            let left = offsets(column > 0, tree.wrapping_sub(1));
            let top = offsets(row > 0, tree.wrapping_sub(columns));
            let contexts = &mut self.contexts.offsets;
            self.canvas.trees[tree].offsets =
                offsets::read(&mut self.coder, contexts, self.has_offsets, left, top);
        }
        for plane in 0..3 {
            self.canvas.trees[tree].is_filtered[plane] =
                self.scene.is_filtered[plane] && self.coder.bit(&mut self.contexts.adaptive_filter);
        }
        let area = Area {
            x: column << level,
            y: row << level,
            levels: (level, level),
        };
        let node = Node {
            quarters: 0,
            others: 0,
            only_intra: None,
            planes: Planes::All,
        };
        self.read_blocks(area, node)?;
        self.coder.check()?;
        self.canvas.is_done[tree] = true;
        Ok(())
    }

    /// Reads how much the quantizer changes.
    fn read_difference(&mut self) -> Result<i32> {
        let contexts = &mut self.contexts.quantizer;
        let first = usize::from(self.had_difference);
        if self.coder.bit(&mut contexts[first]) {
            return Ok(0);
        }
        let number = 1 + self.coder.count(&mut contexts[2..], 255) as i32;
        match number {
            256.. => Err(Error::Invalid("a quantizer")),
            _ if number % 2 == 1 => Ok((number + 1) / 2),
            _ => Ok(-number / 2),
        }
    }

    /// Reads a block, or smaller ones in its place.
    fn read_blocks(&mut self, area: Area, node: Node) -> Result<()> {
        let split = match area.levels {
            (2, 2) => None,
            _ => self.read_split(area, node),
        };
        let Some(split) = split else {
            return match node.planes {
                Planes::Chroma => self.read_chroma_block(area),
                _ => self.read_block(area, node),
            };
        };
        let mut inner = node;
        match split {
            Split::Quarters => inner.quarters += 1,
            _ => inner.others += 1,
        }
        if node.planes == Planes::All && split.is_only_luma(area) {
            inner.planes = Planes::Luma;
        }
        let is_small = match split {
            Split::SideColumns | Split::SideRows => area.level() == 7,
            _ => area.level() == 6,
        };
        if is_small && node.only_intra.is_none() && self.scene.kind != PictureKind::Intra {
            inner.only_intra = Some(self.coder.bit(&mut self.contexts.only_intra));
        }
        for part in split.parts(area) {
            if part.x < self.width() && part.y < self.height() {
                self.read_blocks(part, inner)?;
            }
        }
        match inner.planes == node.planes {
            true => Ok(()),
            false => self.read_chroma_block(area),
        }
    }

    /// How many of the blocks on the left and above are smaller than this one.
    fn smaller_neighbours(&self, area: Area) -> usize {
        let (x, y) = (area.x as isize / 4, area.y as isize / 4);
        let (left, top) = (
            self.canvas.map.unit(x - 1, y),
            self.canvas.map.unit(x, y - 1),
        );
        let is_smaller = |unit: &Unit, size: u8, own: u32| {
            unit.kind != vectors::Kind::Missing && u32::from(size) < own
        };
        usize::from(is_smaller(top, top.levels.0, area.levels.0))
            + usize::from(is_smaller(left, left.levels.1, area.levels.1))
    }

    fn read_split(&mut self, area: Area, node: Node) -> Option<Split> {
        let (width, height) = area.levels;
        let is_intra = self.scene.kind == PictureKind::Intra;
        let fits_x = area.x + area.width() <= self.width();
        let fits_y = area.y + area.height() <= self.height();
        let is_half = matches!((width, height), (6, 7) | (7, 6));
        let is_largest = (width, height) == (7, 7);
        // What is possible: nothing, quarters, two columns or rows, and the two others.
        let (mut stays, mut quarters) = (fits_x && fits_y, false);
        let (mut halves, mut sides) = ((false, false), (false, false));
        if is_half {
            halves = (true, true);
        } else if !stays {
            match (is_intra && is_largest, fits_x, fits_y) {
                (true, ..) => (stays, quarters) = (true, true),
                (_, _, true) => halves.0 = true,
                (_, true, _) => halves.1 = true,
                _ => quarters = true,
            }
        } else if node.quarters + node.others < self.scene.sequence.most_splits {
            let sequence = self.scene.sequence;
            quarters =
                is_intra && is_largest || node.others == 0 && width > sequence.least_quarters;
            if !(is_intra && is_largest) {
                let largest = width.max(height);
                let ratio = sequence.most_ratio;
                if largest <= sequence.most_halves {
                    halves.0 = width > 2 && height < width + ratio;
                    halves.1 = height > 2 && width < height + ratio;
                }
                if largest <= sequence.most_sides && width > 2 && height > 2 {
                    sides.0 = width > 3 && height + 1 < width + ratio;
                    sides.1 = height > 3 && width + 1 < height + ratio;
                }
            }
        }
        let context = self.smaller_neighbours(area);
        if quarters {
            let has_others = stays || halves != (false, false) || sides != (false, false);
            let context = if is_intra && is_largest { 3 } else { context };
            if !has_others || self.coder.bit(&mut self.contexts.quarter_split[context]) {
                return Some(Split::Quarters);
            }
            if is_intra && is_largest {
                // There is no transform of this size.
                return Some(Split::Quarters);
            }
        }
        let (has_halves, has_sides) = (halves != (false, false), sides != (false, false));
        if !has_halves && !has_sides {
            return None;
        }
        let size = match area.level() {
            11.. => 0,
            9 | 10 => 3,
            _ => 6,
        };
        if stays && !self.coder.bit(&mut self.contexts.split[context + size]) {
            return None;
        }
        let is_side = match (has_halves, has_sides) {
            (true, true) => self.coder.bit(&mut self.contexts.split_kind[context]),
            _ => has_sides,
        };
        let direction = match (width, height) {
            (6, 7) => 3,
            (7, 6) => 4,
            _ if width == height => 0,
            _ if width > height => 1,
            _ => 2,
        };
        let has = if is_side { sides } else { halves };
        let mut is_columns = match has {
            (true, true) => self
                .coder
                .bit(&mut self.contexts.split_direction[direction]),
            (is_columns, _) => is_columns,
        };
        if is_half {
            // Only squares can follow.
            is_columns = width == 7;
        }
        Some(match (is_side, is_columns) {
            (false, true) => Split::Columns,
            (false, false) => Split::Rows,
            (true, true) => Split::SideColumns,
            (true, false) => Split::SideRows,
        })
    }

    fn read_block(&mut self, area: Area, node: Node) -> Result<()> {
        let mut is_skipped = false;
        let mut has_own_motion = false;
        let mut movement = None;
        if self.scene.kind != PictureKind::Intra {
            let (x, y) = (area.x as isize / 4, area.y as isize / 4);
            let near = [(x - 1, y), (x, y - 1)].map(|(x, y)| *self.canvas.map.unit(x, y));
            if node.only_intra != Some(true) {
                let skipped = near.iter().filter(|unit| unit.is_skipped).count();
                let context = if area.level() < 6 { 3 } else { skipped };
                is_skipped = self.coder.bit(&mut self.contexts.skip[context]);
                let context = usize::from(area.level() < 6 || area.is_large());
                if is_skipped || self.coder.bit(&mut self.contexts.direct[context]) {
                    movement = Some(self.read_skip(area));
                }
            }
            if movement.is_none() {
                let is_intra = match node.only_intra {
                    Some(is_intra) => is_intra,
                    None => self.read_is_intra(area, near)?,
                };
                if !is_intra {
                    has_own_motion = true;
                    movement = Some(self.read_motion(area)?);
                }
            }
        }
        let Some(movement) = movement else {
            return self.read_intra(area, node.planes);
        };
        let motion = match movement {
            Movement::Whole(motion) => motion,
            Movement::Parts(affine) => Motion {
                sources: affine.sources,
                ..INTRA
            },
        };
        let pattern = match is_skipped {
            true => NOTHING_LEFT,
            false => self.read_pattern(area, node.planes, has_own_motion)?,
        };
        self.coder.check()?;
        self.check_sources(&motion)?;
        let unit = Unit {
            kind: vectors::Kind::Inter,
            is_skipped,
            corners: match movement {
                Movement::Whole(_) => 0,
                Movement::Parts(affine) => affine.count,
            },
            levels: (area.levels.0 as u8, area.levels.1 as u8),
            start: ((area.x / 4) as u16, (area.y / 4) as u16),
            mode: DC,
        };
        self.store(area, unit, motion, &pattern);
        self.predict(area, movement, node.planes);
        if self.scene.has_edges {
            self.mark_edges(area, pattern.transforms);
        }
        self.add_residue(area, &pattern)?;
        if let Movement::Whole(motion) = movement {
            self.remember(motion);
        }
        Ok(())
    }

    fn check_sources(&self, motion: &Motion) -> Result<()> {
        let is_there =
            |(&source, list): (&i8, &Vec<i32>)| source == NOTHING || (source as usize) < list.len();
        let mut sources = motion.sources.iter().zip(self.scene.distances);
        match motion.sources != [NOTHING; 2] && sources.all(is_there) {
            true => Ok(()),
            false => Err(Error::Invalid("a reference")),
        }
    }

    /// Keeps the motion for blocks that follow.
    fn remember(&mut self, motion: Motion) {
        let most = self.scene.sequence.history_size;
        if most == 0 {
            return;
        }
        if let Some(place) = self.history.iter().rposition(|other| *other == motion) {
            self.history.remove(place);
        } else if self.history.len() == most {
            self.history.remove(0);
        }
        self.history.push(motion);
    }

    fn finder(&self, area: Area) -> Finder<'_> {
        let scene = self.scene;
        let has_two_lists = scene.kind == PictureKind::B;
        let colocated = scene.references[usize::from(has_two_lists)].first();
        Finder {
            map: &self.canvas.map,
            distances: scene.distances,
            colocated: colocated.map(|reference| Colocated {
                motion: &reference.motion,
                distances: &reference.distances,
            }),
            has_two_lists,
            tree_size: scene.sequence.tree_size,
            x: area.x / 4,
            y: area.y / 4,
            width: area.width() / 4,
            height: area.height() / 4,
        }
    }

    /// Reads which motion is taken from other blocks.
    fn read_skip(&mut self, area: Area) -> Movement {
        let sequence = self.scene.sequence;
        let contexts = &mut self.contexts;
        if sequence.has_near_motion && self.coder.bit(&mut contexts.is_near) {
            let base = usize::from(!self.coder.bit(&mut contexts.near_base));
            let mut step = 0;
            if !self.coder.bit(&mut contexts.near_step) {
                step = 1;
                while step < 4 && !self.coder.even_bit() {
                    step += 1;
                }
            }
            let [first, second] = &mut contexts.near_direction;
            let direction = 2 * usize::from(self.coder.bit(first));
            let direction = direction + usize::from(self.coder.bit(second));
            return Movement::Whole(self.finder(area).near(base, step, direction));
        }
        if self.read_is_affine(area) {
            let number = self.coder.count(&mut self.contexts.affine_index, 4);
            return Movement::Parts(self.finder(area).affine(number as usize));
        }
        let is_p = self.scene.kind == PictureKind::P;
        let most = sequence.history_size as u32 + if is_p { 1 } else { 3 };
        let mut number = self.coder.count(&mut self.contexts.skip_index, most) as usize;
        if is_p && number > 0 {
            number += 2;
        }
        Movement::Whole(self.finder(area).skipped(number, &self.history))
    }

    fn read_is_affine(&mut self, area: Area) -> bool {
        area.levels.0 >= 4
            && area.levels.1 >= 4
            && self.scene.sequence.has_affine
            && self.coder.bit(&mut self.contexts.affine)
    }

    fn read_is_intra(&mut self, area: Area, near: [Unit; 2]) -> Result<bool> {
        let count = near
            .iter()
            .filter(|unit| unit.kind == vectors::Kind::Intra)
            .count();
        let context = match (area.is_large(), count, area.level()) {
            (true, ..) => 5,
            (_, 0, 9..) => 0,
            (_, 0, 7 | 8) => 3,
            (_, 0, _) => 4,
            _ => count,
        };
        let is_intra = self.coder.bit(&mut self.contexts.intra[context]);
        match is_intra && area.is_large() {
            true => Err(Error::Invalid("a large block")),
            false => Ok(is_intra),
        }
    }

    /// Reads how a block moves.
    fn read_motion(&mut self, area: Area) -> Result<Movement> {
        let sequence = self.scene.sequence;
        let is_affine = self.read_is_affine(area);
        let (mut is_from_history, mut precision) = (false, 0);
        if sequence.has_precision {
            if sequence.has_history_vectors && !is_affine {
                is_from_history = self.coder.bit(&mut self.contexts.from_history);
            }
            precision = if is_affine {
                self.coder.count(&mut self.contexts.affine_precision, 2)
            } else {
                self.coder.count(&mut self.contexts.precision, 4)
            };
        }
        let mut has = [true, false];
        if self.scene.kind == PictureKind::B {
            let contexts = &mut self.contexts.direction;
            if area.level() < 6 {
                // Small blocks never have two pictures.
                if self.coder.bit(&mut contexts[2]) {
                    return Err(Error::Invalid("the direction of a small block"));
                }
            } else if self.coder.bit(&mut contexts[0]) {
                has = [true, true];
            }
            if !has[1] && self.coder.bit(&mut contexts[1]) {
                has = [false, true];
            }
        }
        if is_affine {
            return self.read_corners(area, has, AFFINE_STEPS[precision as usize]);
        }
        let first_distances = [0, 1].map(|list: usize| self.scene.distances[list].first());
        let is_symmetric = sequence.has_symmetric
            && has == [true, true]
            && !is_from_history
            && matches!(first_distances, [Some(&one), Some(&other)] if one == -other)
            && self.coder.bit(&mut self.contexts.symmetric);
        let mut motion = INTRA;
        let mut difference = (0, 0);
        for list in (0..2).filter(|&list| has[list]) {
            let source = match is_symmetric {
                true => 0,
                false => self.read_source(list),
            };
            let guess = if is_from_history {
                let place = self.history.len().checked_sub(1);
                place.map_or(Vector::default(), |last| {
                    // With fewer than wanted, the newest one is used.
                    let place = last.checked_sub(precision as usize).unwrap_or(last);
                    let finder = self.finder(area);
                    finder.guess_from(&self.history[place], list, source, precision)
                })
            } else {
                self.finder(area).guess(list, source, precision)
            };
            difference = match is_symmetric && list == 1 {
                true => (-difference.0, -difference.1),
                false => self.read_vector()?,
            };
            motion.sources[list] = source;
            motion.vectors[list] = add(guess, difference, precision);
        }
        Ok(Movement::Whole(motion))
    }

    /// Reads the vectors of the two upper corners.
    fn read_corners(&mut self, area: Area, has: [bool; 2], step: u32) -> Result<Movement> {
        let mut affine = Affine {
            corners: [[Precise::default(); 3]; 2],
            sources: [NOTHING; 2],
            count: 2,
        };
        for list in (0..2).filter(|&list| has[list]) {
            let source = self.read_source(list);
            let guesses = self.finder(area).guess_corners(list, source, step);
            affine.sources[list] = source;
            for (corner, guess) in affine.corners[list].iter_mut().zip(guesses) {
                let (x, y) = self.read_vector()?;
                *corner = Precise::new(guess.x + (x << step), guess.y + (y << step));
            }
        }
        Ok(Movement::Parts(affine))
    }

    fn read_source(&mut self, list: usize) -> i8 {
        let most = self.scene.distances[list].len() as u32 - 1;
        self.coder.count(&mut self.contexts.reference, most) as i8
    }

    /// Reads the difference between a vector and what was expected.
    fn read_vector(&mut self) -> Result<(i32, i32)> {
        let mut read = |contexts: &mut [_; 3]| {
            let mut number = 0;
            while number < 3 && self.coder.bit(&mut contexts[number as usize]) {
                number += 1;
            }
            if number == 3 {
                let is_odd = self.coder.even_bit();
                number += 2 * self.coder.number()? as i32 + i32::from(is_odd);
            }
            if number > i32::from(i16::MAX) {
                return Err(Error::Invalid("a vector"));
            }
            Ok(match number > 0 && self.coder.even_bit() {
                true => -number,
                false => number,
            })
        };
        let [x, y] = &mut self.contexts.vector;
        Ok((read(x)?, read(y)?))
    }

    /// Reads which blocks of coefficients there are in a block from another picture.
    fn read_pattern(
        &mut self,
        area: Area,
        planes: Planes,
        has_own_motion: bool,
    ) -> Result<Pattern> {
        let mut pattern = NOTHING_LEFT;
        let has_chroma = planes == Planes::All;
        let context = usize::from(area.is_large());
        if has_own_motion && has_chroma && self.coder.bit(&mut self.contexts.has_nothing[context]) {
            return Ok(pattern);
        }
        let can_split = matches!(
            area.levels,
            (3, 3) | (3, 4) | (4, 3) | (4, 4) | (4, 5) | (5, 4) | (5, 5)
        );
        if can_split
            && self.scene.sequence.has_split_transforms
            && self.coder.bit(&mut self.contexts.transform_split)
        {
            pattern.transforms = Transforms::Quarters;
        }
        if has_chroma {
            pattern.chroma = self.read_has_chroma();
        }
        if has_chroma && pattern.chroma == [false; 2] && pattern.transforms == Transforms::One {
            // There has to be something.
            pattern.luma[0] = true;
        } else {
            self.read_has_luma(&mut pattern);
        }
        match area.is_large() && pattern.luma[0] {
            true => Err(Error::Invalid("coefficients of a large block")),
            false => Ok(pattern),
        }
    }

    fn read_has_luma(&mut self, pattern: &mut Pattern) {
        for has in &mut pattern.luma[..pattern.transforms.count()] {
            *has = self.coder.bit(&mut self.contexts.has_coefficients[0]);
        }
    }

    fn read_has_chroma(&mut self) -> [bool; 2] {
        [1, 2].map(|plane| self.coder.bit(&mut self.contexts.has_coefficients[plane]))
    }

    /// Keeps what is known about a block.
    fn store(&mut self, area: Area, unit: Unit, motion: Motion, pattern: &Pattern) {
        let is_busy = unit.kind == vectors::Kind::Intra
            || pattern.luma != [false; 4]
            || pattern.chroma != [false; 2];
        let columns = self.canvas.map.columns;
        for row in area.y / 4..(area.y + area.height()) / 4 {
            let range = row * columns + area.x / 4..row * columns + (area.x + area.width()) / 4;
            self.canvas.map.units[range.clone()].fill(unit);
            self.canvas.map.motion[range.clone()].fill(motion);
            self.canvas.marks[range].fill(if is_busy { IS_BUSY } else { 0 });
        }
    }

    /// Marks the edges of a block and of its transforms that are filtered.
    fn mark_edges(&mut self, area: Area, transforms: Transforms) {
        let (x, y) = (area.x / 4, area.y / 4);
        let (width, height) = (area.width() / 4, area.height() / 4);
        let quarters = [1, 2, 3];
        let middle = [2];
        let (rows, columns): (&[usize], &[usize]) = match transforms {
            Transforms::One => (&[], &[]),
            Transforms::Rows => (&quarters, &[]),
            Transforms::Columns => (&[], &quarters),
            Transforms::Quarters => (&middle, &middle),
        };
        for &row in rows {
            self.mark_edge((x, y + height * row / 4), width, true, LUMA_EDGE);
        }
        for &column in columns {
            self.mark_edge((x + width * column / 4, y), height, false, LUMA_EDGE);
        }
        let size = 1 << self.scene.sequence.tree_size;
        let tree_columns = self.width().div_ceil(size);
        let tree = area.y / size * tree_columns + area.x / size;
        // All patches are as wide as the picture.
        let can_cross = !area.y.is_multiple_of(size)
            || self.scene.sequence.crosses_patches
            || y > 0 && self.canvas.patches[tree - tree_columns] == self.number;
        if y > 0 && can_cross {
            self.mark_edge((x, y), width, true, ANY_EDGE);
        }
        if x > 0 {
            self.mark_edge((x, y), height, false, ANY_EDGE);
        }
    }

    fn mark_edge(&mut self, (x, y): (usize, usize), count: usize, is_row: bool, edge: u8) {
        if (if is_row { y } else { x }) % 2 != 0 {
            return;
        }
        let columns = self.canvas.map.columns;
        let (along, across) = if is_row { (1, columns) } else { (columns, 1) };
        for step in 0..count {
            let at = y * columns + x + step * along;
            let before = at - across;
            let marks = &self.canvas.marks;
            let is_busy = (marks[at] | marks[before]) & IS_BUSY > 0;
            let motion = &self.canvas.map.motion;
            if is_busy || !self.is_same(&motion[at], &motion[before]) {
                self.canvas.marks[at] |= if is_row { edge << TOP_SHIFT } else { edge };
            }
        }
    }

    /// Whether two blocks have nearly the same motion.
    fn is_same(&self, one: &Motion, other: &Motion) -> bool {
        let is_near = |list: usize, other_list: usize| {
            let (a, b) = (one.vectors[list], other.vectors[other_list]);
            let is_near = |a: i16, b: i16| (i32::from(a) - i32::from(b)).abs() < 4;
            one.sources[list] == NOTHING || (is_near(a.x, b.x) && is_near(a.y, b.y))
        };
        if one.sources == other.sources {
            return is_near(0, 0) && is_near(1, 1);
        }
        // The same pictures can be in the other list.
        let time = |motion: &Motion, list: usize| {
            let source = usize::try_from(motion.sources[list]).ok()?;
            let reference = self.scene.references[list].get(source)?;
            Some(reference.time)
        };
        time(one, 0) == time(other, 1)
            && time(one, 1) == time(other, 0)
            && is_near(0, 1)
            && is_near(1, 0)
    }

    /// Predicts a block from other pictures.
    fn predict(&mut self, area: Area, movement: Movement, planes: Planes) {
        let (sources, mut part) = match movement {
            Movement::Whole(motion) => (motion.sources, 0),
            Movement::Parts(affine) => (affine.sources, 4),
        };
        let has = sources.map(|source| source != NOTHING);
        if let Movement::Parts(affine) = movement {
            if has == [true, true] || self.scene.has_large_parts {
                part = 8;
            }
            for list in (0..2).filter(|&list| has[list]) {
                let vectors = &mut self.room.vectors[list];
                affine.vectors(list, area.levels, part, vectors);
                // Blocks that follow only know whole quarters of samples.
                let columns = self.canvas.map.columns;
                let (width, step) = (area.width() / 4, part / 4);
                for y in 0..area.height() / 4 {
                    let start = (area.y / 4 + y) * columns + area.x / 4;
                    for (x, motion) in self.canvas.map.motion[start..][..width]
                        .iter_mut()
                        .enumerate()
                    {
                        let at = y / step * (width / step) + x / step;
                        motion.vectors[list] = vectors[at].into();
                    }
                }
            }
        }
        let bits = self.scene.sequence.bits;
        let numbers = match planes {
            Planes::All => 0..3,
            Planes::Luma => 0..1,
            Planes::Chroma => 1..3,
        };
        let Room {
            targets,
            motion: room,
            vectors,
            ..
        } = &mut *self.room;
        for number in numbers {
            let shift = usize::from(number > 0);
            let place = Place {
                x: area.x >> shift,
                y: area.y >> shift,
                width: area.width() >> shift,
                height: area.height() >> shift,
            };
            for list in (0..2).filter(|&list| has[list]) {
                let reference = &self.scene.references[list][sources[list] as usize];
                let plane = &reference.picture.planes[number];
                let target = &mut targets[list];
                match movement {
                    Movement::Whole(motion) => {
                        let vector = motion.vectors[list];
                        motion::predict(target, room, plane, number > 0, place, vector, bits);
                    }
                    Movement::Parts(_) => {
                        let vectors = (&vectors[list][..], part);
                        motion::predict_parts(
                            target,
                            room,
                            plane,
                            number > 0,
                            place,
                            vectors,
                            bits,
                        );
                    }
                }
            }
            let plane = &mut self.canvas.picture.planes[number];
            let stride = plane.width;
            let rows = plane.samples[place.y * stride..].chunks_mut(stride);
            let [first, second] = &*targets;
            let single = if has[0] { first } else { second };
            for (y, row) in rows.take(place.height).enumerate() {
                let row = &mut row[place.x..][..place.width];
                let range = y * place.width..(y + 1) * place.width;
                if has == [true, true] {
                    let pairs = first[range.clone()].iter().zip(&second[range]);
                    for (sample, (one, other)) in row.iter_mut().zip(pairs) {
                        *sample = S::from_word((one + other + 1) >> 1);
                    }
                } else {
                    for (sample, value) in row.iter_mut().zip(&single[range]) {
                        *sample = S::from_word(*value);
                    }
                }
            }
        }
    }

    /// Reads the coefficients of a block that is predicted from other pictures.
    fn add_residue(&mut self, area: Area, pattern: &Pattern) -> Result<()> {
        for part in (0..4).filter(|&part| pattern.luma[part]) {
            let mut kinds = [transform::Kind::Dct; 2];
            if pattern.transforms == Transforms::Quarters {
                let kind = |is_rising: bool| match is_rising {
                    true => transform::Kind::Rising,
                    false => transform::Kind::Falling,
                };
                kinds = [kind(part % 2 == 1), kind(part / 2 == 1)];
            }
            let area = pattern.transforms.part(area, part);
            self.add(0, (area.x, area.y), area.levels, kinds, Second::None)?;
        }
        self.add_chroma(area, pattern)
    }

    fn add_chroma(&mut self, area: Area, pattern: &Pattern) -> Result<()> {
        let levels = (area.levels.0 - 1, area.levels.1 - 1);
        for plane in (1..3).filter(|&plane| pattern.chroma[plane - 1]) {
            let kinds = [transform::Kind::Dct; 2];
            let place = (area.x / 2, area.y / 2);
            self.add(plane, place, levels, kinds, Second::None)?;
        }
        Ok(())
    }

    /// Reads coefficients and adds the differences to the samples.
    fn add(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        levels: (u32, u32),
        kinds: [transform::Kind; 2],
        second: Second,
    ) -> Result<()> {
        let bits = self.scene.sequence.bits;
        let number = match plane {
            0 => self.quantizer as u8,
            _ => {
                let difference = self.scene.chroma_quantizers[plane - 1];
                chroma_quantizer(self.quantizer, difference, bits)
            }
        };
        let quantizer = Quantizer {
            number,
            matrices: self.scene.matrices,
            bits,
        };
        let block = &mut self.room.block;
        let contexts = &mut self.contexts.coefficients[usize::from(plane > 0)];
        let used = residue::read(&mut self.coder, contexts, levels, &quantizer, block)?;
        let (width, height) = (1 << levels.0, 1 << levels.1);
        let plan = Plan {
            width,
            height,
            used,
            kinds,
            second,
        };
        transform::inverse(block, plan, bits);
        let plane = &mut self.canvas.picture.planes[plane];
        let limit = (1 << bits) - 1;
        let stride = plane.width;
        let rows = plane.samples[y * stride..].chunks_mut(stride);
        for (row, differences) in rows.zip(block.chunks_exact(width).take(height)) {
            for (sample, difference) in row[x..].iter_mut().zip(differences) {
                let value = i32::from(sample.to_word()) + difference;
                *sample = S::from_word(value.clamp(0, limit) as u16);
            }
        }
        self.coder.check()
    }

    /// Reads a block that is predicted from its neighbours.
    fn read_intra(&mut self, area: Area, planes: Planes) -> Result<()> {
        let sequence = self.scene.sequence;
        let parts = self.read_parts(area);
        let mut pattern = NOTHING_LEFT;
        pattern.transforms = match parts {
            Parts::One => Transforms::One,
            _ if parts.has_rows() => Transforms::Rows,
            _ => Transforms::Columns,
        };
        let mut modes = [DC; 4];
        let mut unit = Unit {
            kind: vectors::Kind::Intra,
            levels: (area.levels.0 as u8, area.levels.1 as u8),
            start: ((area.x / 4) as u16, (area.y / 4) as u16),
            ..MISSING
        };
        let numbers = parts.numbers();
        for quarter in 0..pattern.transforms.count() {
            if quarter > 0 && numbers[quarter] == numbers[quarter - 1] {
                modes[quarter] = modes[quarter - 1];
            } else {
                let part = pattern.transforms.part(area, quarter);
                modes[quarter] = self.read_mode(part)?;
                if modes[quarter] == RAW && (parts != Parts::One || !sequence.has_raw) {
                    return Err(Error::Invalid("the prediction of a block"));
                }
            }
            unit.mode = modes[quarter];
            let part = pattern.transforms.part(area, quarter);
            self.store(part, unit, INTRA, &pattern);
        }
        let is_raw = modes[0] == RAW;
        let chroma_mode = match planes {
            Planes::Luma => ChromaMode::LikeLuma,
            _ => self.read_chroma_mode(modes[0])?,
        };
        let has_edge_filter = !is_raw
            && sequence.has_edge_filter
            && parts == Parts::One
            && self.coder.bit(&mut self.contexts.edge_filter);
        if !is_raw {
            self.read_has_luma(&mut pattern);
        }
        if planes == Planes::All && !(is_raw && chroma_mode == ChromaMode::LikeLuma) {
            pattern.chroma = self.read_has_chroma();
        }
        self.coder.check()?;
        if self.scene.has_edges {
            self.mark_edges(area, pattern.transforms);
        }
        if is_raw {
            let has_chroma = planes == Planes::All && chroma_mode == ChromaMode::LikeLuma;
            return match has_chroma {
                true => self.read_raw(area, 0..3),
                false => {
                    self.read_raw(area, 0..1)?;
                    match planes {
                        Planes::All => self.build_chroma(area, modes[0], chroma_mode, &pattern),
                        _ => Ok(()),
                    }
                }
            };
        }
        for (quarter, &mode) in modes[..pattern.transforms.count()].iter().enumerate() {
            let part = pattern.transforms.part(area, quarter);
            let has = self.fill_luma(part, mode, has_edge_filter);
            if pattern.luma[quarter] {
                let second = match part.levels {
                    _ if !sequence.has_second_transform => Second::None,
                    (2, 2) => Second::Smallest,
                    _ => Second::Lowest(
                        has.left && !matches!(mode, 3..=DOWN),
                        has.top && mode < ACROSS,
                    ),
                };
                let kinds = [transform::Kind::Dct; 2];
                self.add(0, (part.x, part.y), part.levels, kinds, second)?;
            }
        }
        match planes {
            Planes::All => self.build_chroma(area, modes[0], chroma_mode, &pattern),
            _ => Ok(()),
        }
    }

    fn read_parts(&mut self, area: Area) -> Parts {
        let (width, height) = area.levels;
        let most = self.scene.sequence.most_parts;
        let has_rows = height >= 4 && width < height + 2;
        let has_columns = width >= 4 && height < width + 2;
        let contexts = &mut self.contexts.parts;
        if width.max(height) > most
            || !(has_rows || has_columns)
            || !self.coder.bit(&mut contexts[0])
        {
            return Parts::One;
        }
        let is_rows = match has_rows && has_columns {
            true => self.coder.bit(&mut contexts[1]),
            false => has_rows,
        };
        let contexts = &mut contexts[if is_rows { 2 } else { 4 }..];
        let is_even = self.coder.bit(&mut contexts[0]);
        let is_last = !is_even && self.coder.bit(&mut contexts[1]);
        match (is_rows, is_even, is_last) {
            (true, true, _) => Parts::Rows,
            (true, _, false) => Parts::RowsTop,
            (true, _, true) => Parts::RowsBottom,
            (false, true, _) => Parts::Columns,
            (false, _, false) => Parts::ColumnsLeft,
            (false, _, true) => Parts::ColumnsRight,
        }
    }

    /// Reads how a part is predicted.
    fn read_mode(&mut self, area: Area) -> Result<u8> {
        let (x, y) = (area.x as isize / 4, area.y as isize / 4);
        let near = |x: isize, y: isize| {
            let unit = self.canvas.map.unit(x, y);
            match unit.kind {
                vectors::Kind::Intra => unit.mode,
                _ => DC,
            }
        };
        let (left, top) = (near(x - 1, y), near(x, y - 1));
        let likely = match left == top {
            true if left == DC => [DC, SMOOTH],
            true => [DC, left],
            false => [left.min(top), left.max(top)],
        };
        let contexts = &mut self.contexts.mode;
        if self.coder.bit(&mut contexts[0]) {
            return Ok(likely[usize::from(self.coder.bit(&mut contexts[6]))]);
        }
        let mut mode = 0;
        for context in &mut contexts[1..6] {
            mode = mode << 1 | u8::from(self.coder.bit(context));
        }
        Ok(mode + u8::from(mode >= likely[0]) + u8::from(mode + 1 >= likely[1]))
    }

    fn read_chroma_mode(&mut self, luma: u8) -> Result<ChromaMode> {
        let contexts = &mut self.contexts.chroma_mode;
        if self.coder.bit(&mut contexts[0]) {
            return Ok(ChromaMode::LikeLuma);
        }
        if self.scene.sequence.has_chroma_from_luma && self.coder.bit(&mut contexts[2]) {
            return Ok(ChromaMode::FromLuma);
        }
        let mode = self.coder.count(&mut contexts[1..2], 3) as usize;
        // One of them would be the same as luma.
        let same = CHROMA_MODES.iter().position(|&mode| mode == luma);
        let mode = mode + usize::from(same.is_some_and(|same| mode >= same));
        let mode = CHROMA_MODES.get(mode);
        let mode = mode.ok_or(Error::Invalid("the prediction of chroma"))?;
        Ok(ChromaMode::Other(*mode))
    }

    /// Reads chroma for several blocks that are too small to have their own.
    fn read_chroma_block(&mut self, area: Area) -> Result<()> {
        let last = (area.x + area.width(), area.y + area.height());
        let (x, y) = (last.0 / 4 - 1, last.1 / 4 - 1);
        let unit = *self.canvas.map.unit(x as isize, y as isize);
        let mut pattern = NOTHING_LEFT;
        if unit.kind == vectors::Kind::Intra {
            let mode = self.read_chroma_mode(unit.mode)?;
            if unit.mode == RAW && mode == ChromaMode::LikeLuma {
                return self.read_raw(area, 1..3);
            }
            pattern.chroma = self.read_has_chroma();
            return self.build_chroma(area, unit.mode, mode, &pattern);
        }
        let motion = self.canvas.map.motion[y * self.canvas.map.columns + x];
        pattern.chroma = self.read_has_chroma();
        self.check_sources(&motion)?;
        self.predict(area, Movement::Whole(motion), Planes::Chroma);
        self.add_chroma(area, &pattern)
    }

    /// How many samples there are above a block and to its left that can be used, and whether
    /// there is one in the corner.
    fn samples_around(&self, area: Area) -> ((usize, usize), bool) {
        let (x, y) = (area.x as isize / 4, area.y as isize / 4);
        let (width, height) = (area.width() as isize / 4, area.height() as isize / 4);
        let has = |x: isize, y: isize| self.canvas.map.unit(x, y).kind != vectors::Kind::Missing;
        let (mut above, mut beside) = (0, 0);
        if has(x, y - 1) {
            above = width;
            while above < 2 * width && has(x + above, y - 1) {
                above += 1;
            }
        }
        if has(x - 1, y) {
            beside = height;
            while beside < 2 * height && has(x - 1, y + beside) {
                beside += 1;
            }
        }
        let has_corner = has(x - 1, y - 1);
        ((4 * above as usize, 4 * beside as usize), has_corner)
    }

    fn collect(
        &self,
        plane: usize,
        area: Area,
        (above, beside): (usize, usize),
        has_corner: bool,
    ) -> Around {
        let shift = usize::from(plane > 0);
        let plane = &self.canvas.picture.planes[plane];
        let start = (area.y >> shift) * plane.width + (area.x >> shift);
        let counts = (above >> shift, beside >> shift);
        let middle = 1 << (self.scene.sequence.bits - 1);
        Around::collect(
            &plane.samples,
            plane.width,
            start,
            counts,
            has_corner,
            middle,
        )
    }

    /// Predicts a part of luma.
    fn fill_luma(&mut self, area: Area, mode: u8, has_edge_filter: bool) -> Neighbours {
        let (counts, has_corner) = self.samples_around(area);
        let around = self.collect(0, area, counts, has_corner);
        let has = Neighbours {
            left: counts.1 > 0,
            top: counts.0 > 0,
            ..Neighbours::default()
        };
        let plan = intra::Plan {
            size: (area.width(), area.height()),
            mode,
            has_edge_filter,
            has,
            bits: self.scene.sequence.bits,
        };
        let plane = &mut self.canvas.picture.planes[0];
        let target = &mut plane.samples[area.y * plane.width + area.x..];
        intra::predict(
            target,
            plane.width,
            plan,
            &around,
            &mut self.room.prediction,
        );
        has
    }

    /// Predicts chroma from its neighbours and adds the differences.
    fn build_chroma(
        &mut self,
        area: Area,
        luma_mode: u8,
        mode: ChromaMode,
        pattern: &Pattern,
    ) -> Result<()> {
        let (counts, has_corner) = self.samples_around(area);
        let has = Neighbours {
            left: counts.1 > 0,
            top: counts.0 > 0,
            ..Neighbours::default()
        };
        let bits = self.scene.sequence.bits;
        let size = (area.width() / 2, area.height() / 2);
        let around = [1, 2].map(|plane| self.collect(plane, area, counts, has_corner));
        let mode = match mode {
            ChromaMode::LikeLuma => luma_mode,
            ChromaMode::Other(mode) => mode,
            ChromaMode::FromLuma => RAW,
        };
        let [luma, cb, cr] = &mut self.canvas.picture.planes[..] else {
            return Ok(());
        };
        let (luma_stride, start) = (luma.width, area.y * luma.width + area.x);
        if mode == RAW {
            let middle = 1 << (bits - 1);
            let near = Around::collect(
                &luma.samples,
                luma_stride,
                start,
                counts,
                has_corner,
                middle,
            );
            let [one, other] = &around;
            let lines = intra::find_lines(&near, [one, other], size, has, bits);
            for (plane, line) in [cb, cr].into_iter().zip(lines) {
                let target = &mut plane.samples[area.y / 2 * plane.width + area.x / 2..];
                let source = &luma.samples[start..];
                let stride = plane.width;
                intra::predict_from_luma(target, stride, size, source, luma_stride, line, bits);
            }
        } else {
            let plan = intra::Plan {
                size,
                mode,
                has_edge_filter: false,
                has,
                bits,
            };
            for (plane, around) in [cb, cr].into_iter().zip(&around) {
                let target = &mut plane.samples[area.y / 2 * plane.width + area.x / 2..];
                let room = &mut self.room.prediction;
                intra::predict(target, plane.width, plan, around, room);
            }
        }
        self.add_chroma(area, pattern)
    }

    /// Reads samples that are in the stream as they are.
    fn read_raw(&mut self, area: Area, planes: std::ops::Range<usize>) -> Result<()> {
        let sequence = self.scene.sequence;
        let shift = sequence.bits - sequence.raw_bits;
        self.coder.rare_bit();
        let start = self.coder.next_byte();
        let data = self.coder.data().get(start..).unwrap_or(&[]);
        let mut bits = crate::bits::BitReader::new(data);
        let mut count = 0;
        for number in planes {
            let half = usize::from(number > 0);
            let (x, y) = (area.x >> half, area.y >> half);
            let (width, height) = (area.width() >> half, area.height() >> half);
            let plane = &mut self.canvas.picture.planes[number];
            let stride = plane.width;
            for top in (0..height).step_by(32) {
                for left in (0..width).step_by(32) {
                    let rows = plane.samples[(y + top) * stride..].chunks_mut(stride);
                    for row in rows.take(height.min(32)) {
                        for sample in &mut row[x + left..][..width.min(32)] {
                            let value = bits.take(sequence.raw_bits) as u16;
                            *sample = S::from_word(value << shift);
                        }
                    }
                }
            }
            count += width * height * sequence.raw_bits as usize;
        }
        bits.check()?;
        self.coder.restart(start + count / 8)
    }
}
