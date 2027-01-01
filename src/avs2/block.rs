//! Reads the blocks of AVS2 and puts them together. The filters come later, for the whole
//! picture.

use super::arithmetic::{Arithmetic, Contexts};
use super::intra::{self, Around, Neighbours};
use super::motion::{self, Distance, EARLIER, Guess, INTRA, LATER, Motion, NOTHING, Vector};
use super::residue::{self, Direction, Layout, Quantizer};
use super::transform::{self, Block, Second, Shape};
use super::{PictureKind, Sequence};
use crate::error::{Error, Result};
use crate::picture::{Picture, Plane, Sample};
use std::sync::Arc;

/// How a block is divided for the prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The motion comes from other blocks.
    Skip,
    Whole,
    /// Two parts on top of each other: both as high, or with a small one at the top or bottom.
    Rows,
    RowsTop,
    RowsBottom,
    /// Two parts side by side.
    Columns,
    ColumnsLeft,
    ColumnsRight,
    /// Predicted from the samples around it.
    Intra,
    IntraQuarters,
    /// Four parts on top of each other or side by side.
    IntraRows,
    IntraColumns,
}

impl Kind {
    pub fn is_intra(self) -> bool {
        matches!(
            self,
            Kind::Intra | Kind::IntraQuarters | Kind::IntraRows | Kind::IntraColumns
        )
    }

    pub fn has_rows(self) -> bool {
        matches!(self, Kind::Rows | Kind::RowsTop | Kind::RowsBottom)
    }

    pub fn has_columns(self) -> bool {
        matches!(self, Kind::Columns | Kind::ColumnsLeft | Kind::ColumnsRight)
    }

    /// Where the second part starts, in quarters of the size.
    fn second_start(self) -> usize {
        match self {
            Kind::RowsTop | Kind::ColumnsLeft => 1,
            Kind::RowsBottom | Kind::ColumnsRight => 3,
            _ => 2,
        }
    }
}

/// How a block is divided for the transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    None,
    Rows,
    Columns,
    Quarters,
}

impl Split {
    /// The place and size of a part, in quarters of the size of the block.
    fn part(self, number: usize) -> (usize, usize, usize, usize) {
        match self {
            Split::None => (0, 0, 4, 4),
            Split::Rows => (0, number, 4, 1),
            Split::Columns => (number, 0, 1, 4),
            Split::Quarters => (number % 2 * 2, number / 2 * 2, 2, 2),
        }
    }
}

/// A block uses a picture that is not in the list.
const MISSING_REFERENCE: Error = Error::Invalid("a reference");

/// What is known about 8x8 samples.
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    /// Counts from 1. It is 0 if the unit is missing.
    pub slice: u16,
    /// The logarithm of the size of the block.
    pub size: u8,
    pub kind: Kind,
    pub split: Split,
    /// Which parts of luma have coefficients, and then Cb and Cr.
    pub pattern: u8,
    pub quantizer: u8,
    /// Whether chroma is not predicted in the same way as luma.
    has_chroma_mode: bool,
}

const MISSING: Unit = Unit {
    slice: 0,
    size: 3,
    kind: Kind::Skip,
    split: Split::None,
    pattern: 0,
    quantizer: 0,
    has_chroma_mode: false,
};

/// How the sample adaptive offset changes samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offset {
    Off,
    /// By their values. There are two pairs of bands.
    Band {
        starts: [u8; 2],
        offsets: [i8; 4],
    },
    /// By comparing them with two neighbours, which are in opposite directions.
    Edge {
        direction: u8,
        offsets: [i8; 4],
    },
}

/// What the filters do in one of the largest blocks.
#[derive(Debug, Clone, Copy)]
pub struct Tree {
    pub offsets: [Offset; 3],
    pub is_filtered: [bool; 3],
}

const NO_FILTERS: Tree = Tree {
    offsets: [Offset::Off; 3],
    is_filtered: [false; 3],
};

/// A picture while it is put together.
pub struct Canvas<S> {
    pub picture: Picture<S>,
    /// For each 8x8 samples.
    pub units: Vec<Unit>,
    /// For each 4x4 samples.
    pub motion: Vec<Motion>,
    modes: Vec<u8>,
    pub trees: Vec<Tree>,
}

impl<S: Sample> Canvas<S> {
    pub fn new(picture: Picture<S>, tree_size: u32) -> Canvas<S> {
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let units = (width / 8) * (height / 8);
        let trees = width.div_ceil(1 << tree_size) * height.div_ceil(1 << tree_size);
        Canvas {
            picture,
            units: vec![MISSING; units],
            motion: vec![INTRA; 4 * units],
            modes: vec![intra::DC; 4 * units],
            trees: vec![NO_FILTERS; trees],
        }
    }

    /// The place of one of the largest blocks.
    fn place(&self, tree: usize, level: u32) -> (usize, usize) {
        let columns = self.picture.planes[0].width.div_ceil(1 << level);
        ((tree % columns) << level, (tree / columns) << level)
    }

    pub fn is_missing(&self, tree: usize, level: u32) -> bool {
        let (x, y) = self.place(tree, level);
        self.units[y / 8 * (self.picture.planes[0].width / 8) + x / 8].slice == 0
    }

    /// Throws away what is known about a block that could not be decoded.
    pub fn forget(&mut self, tree: usize, level: u32) {
        let (x, y) = self.place(tree, level);
        let columns = self.picture.planes[0].width / 8;
        let size = 1 << (level - 3);
        for row in self.units[y / 8 * columns..].chunks_mut(columns).take(size) {
            row[x / 8..]
                .iter_mut()
                .take(size)
                .for_each(|unit| *unit = MISSING);
        }
        for row in self.motion[y / 4 * 2 * columns..]
            .chunks_mut(2 * columns)
            .take(2 * size)
        {
            row[x / 4..]
                .iter_mut()
                .take(2 * size)
                .for_each(|motion| *motion = INTRA);
        }
        self.trees[tree] = NO_FILTERS;
    }

    /// Takes one of the largest blocks from another picture.
    pub fn copy(&mut self, tree: usize, level: u32, source: &Picture<S>) {
        let (x, y) = self.place(tree, level);
        for (number, (plane, source)) in self
            .picture
            .planes
            .iter_mut()
            .zip(&source.planes)
            .enumerate()
        {
            let shift = usize::from(number > 0);
            let (x, y, size) = (x >> shift, y >> shift, 1usize << level >> shift);
            let stride = plane.width;
            let end = (x + size).min(stride);
            let rows = plane
                .samples
                .chunks_mut(stride)
                .zip(source.samples.chunks(stride));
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
    /// How far its own references are away.
    pub distances: Vec<Distance>,
    /// The place in time.
    pub time: i64,
}

/// What all slices of a picture have in common.
pub struct Scene<'a, S> {
    pub sequence: &'a Sequence,
    pub kind: PictureKind,
    pub references: &'a [Arc<Reference<S>>],
    pub distances: &'a [Distance],
    /// What is added to the quantizer for Cb and Cr.
    pub chroma_quantizers: [i32; 2],
    /// For which planes the adaptive loop filter is used.
    pub is_filtered: [bool; 3],
}

/// Reads one slice.
pub struct Slice<'a, 'b, S> {
    pub scene: &'a Scene<'a, S>,
    pub canvas: &'a mut Canvas<S>,
    pub coder: Arithmetic<'b>,
    pub contexts: Box<Contexts>,
    pub number: u16,
    pub quantizer: u8,
    /// Whether blocks can have another quantizer.
    pub has_differences: bool,
    pub had_difference: bool,
    /// For which planes there are sample adaptive offsets.
    pub has_offsets: [bool; 3],
    pub room: Box<Room>,
}

/// Memory for one block.
pub struct Room {
    block: Block,
    predictions: [motion::Prediction; 2],
}

impl Room {
    pub fn new() -> Box<Room> {
        Box::new(Room {
            block: [0; 64 * 64],
            predictions: [[0; 64 * 64]; 2],
        })
    }
}

/// The chroma quantizer for each luma quantizer.
#[rustfmt::skip]
const CHROMA_QUANTIZERS: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 42, 43, 43, 44, 44, 45, 45,
    46, 46, 47, 47, 48, 48, 48, 49, 49, 49, 50, 50, 50, 51,
];

pub fn chroma_quantizer(luma: i32, difference: i32, bits: u32) -> u8 {
    let more = 8 * (bits as i32 - 8);
    let value = luma + difference - more;
    let value = match value {
        0.. => i32::from(CHROMA_QUANTIZERS[value.min(63) as usize]),
        _ => value,
    };
    (value + more).clamp(0, 63 + more) as u8
}

/// Whether one place is decoded before another in the same largest block.
fn is_before(first: (usize, usize), second: (usize, usize)) -> bool {
    let (x, y) = (first.0 ^ second.0, first.1 ^ second.1);
    // The highest bit that is different decides, and rows come first.
    match y < x && y < x ^ y {
        true => first.0 < second.0,
        false => first.1 < second.1,
    }
}

impl<S: Sample> Slice<'_, '_, S> {
    fn width(&self) -> usize {
        self.canvas.picture.planes[0].width
    }

    fn height(&self) -> usize {
        self.canvas.picture.planes[0].height
    }

    /// Reads one of the largest blocks. Returns whether the slice goes on after it.
    pub fn read_tree(&mut self, column: usize, row: usize) -> Result<bool> {
        let level = self.scene.sequence.tree_size;
        let (x, y) = (column << level, row << level);
        let columns = self.width() / 8;
        let count = 1 << (level - 3);
        for y in y / 8..(y / 8 + count).min(self.height() / 8) {
            let end = (x / 8 + count).min(columns);
            self.canvas.units[y * columns..][x / 8..end].fill(Unit {
                slice: self.number,
                ..MISSING
            });
        }
        self.read_filters(column, row)?;
        self.read_blocks(x, y, level)?;
        self.coder.check()?;
        Ok(!self.coder.rare_bit())
    }

    fn read_filters(&mut self, column: usize, row: usize) -> Result<()> {
        let level = self.scene.sequence.tree_size;
        let columns = self.width().div_ceil(1 << level);
        let tree = row * columns + column;
        if self.has_offsets != [false; 3] {
            self.canvas.trees[tree].offsets = self.read_offsets(column, row, tree, columns)?;
        }
        for plane in 0..3 {
            self.canvas.trees[tree].is_filtered[plane] =
                self.scene.is_filtered[plane] && self.coder.bit(&mut self.contexts.alf);
        }
        Ok(())
    }

    fn read_offsets(
        &mut self,
        column: usize,
        row: usize,
        tree: usize,
        columns: usize,
    ) -> Result<[Offset; 3]> {
        let size = 1 << (self.scene.sequence.tree_size - 3);
        let (x, y) = (column * size, row * size);
        let left = (x > 0 && self.slice_of(x - 1, y) == self.number).then(|| tree - 1);
        let top = (y > 0 && self.slice_of(x, y - 1) == self.number).then(|| tree - columns);
        let merge = &mut self.contexts.sao_merge;
        let source = match (left, top) {
            (Some(_), Some(_)) => {
                if self.coder.bit(&mut merge[1]) {
                    left
                } else if self.coder.bit(&mut merge[2]) {
                    top
                } else {
                    None
                }
            }
            (None, None) => None,
            (one, other) => one.or(other).filter(|_| self.coder.bit(&mut merge[0])),
        };
        if let Some(source) = source {
            return Ok(self.canvas.trees[source].offsets);
        }
        let mut offsets = [Offset::Off; 3];
        for (offset, _) in offsets
            .iter_mut()
            .zip(self.has_offsets)
            .filter(|(_, has)| *has)
        {
            if self.coder.bit(&mut self.contexts.sao_mode) {
                continue;
            }
            *offset = match self.coder.even_bit() {
                true => self.read_bands()?,
                false => self.read_edges(),
            };
        }
        Ok(offsets)
    }

    fn read_bands(&mut self) -> Result<Offset> {
        let mut offsets = [0; 4];
        for offset in &mut offsets {
            if self.coder.bit(&mut self.contexts.sao_offset) {
                continue;
            }
            let count = 1 + self.count_even(6);
            *offset = if self.coder.even_bit() { -count } else { count };
        }
        let first = (0..5).fold(0, |sum, bit| sum | u8::from(self.coder.even_bit()) << bit);
        let (mut order, mut distance) = (1, 2);
        while !self.coder.even_bit() {
            distance += 1 << order;
            order += 1;
            if order == 4 {
                order = 0;
                break;
            }
        }
        for bit in (0..order).rev() {
            distance += u8::from(self.coder.even_bit()) << bit;
        }
        Ok(Offset::Band {
            starts: [first, (first + distance) % 32],
            offsets,
        })
    }

    fn read_edges(&mut self) -> Offset {
        const LARGE: [i8; 8] = [1, 0, 2, -1, 3, 4, 5, 6];
        let offsets = [
            LARGE[self.count_even(7) as usize],
            self.count_even(1),
            -self.count_even(1),
            -LARGE[self.count_even(7) as usize],
        ];
        let low = u8::from(self.coder.even_bit());
        Offset::Edge {
            direction: low | u8::from(self.coder.even_bit()) << 1,
            offsets,
        }
    }

    /// Counts bits that are false.
    fn count_even(&mut self, most: i8) -> i8 {
        let mut count = 0;
        while count < most && !self.coder.even_bit() {
            count += 1;
        }
        count
    }

    fn slice_of(&self, x: usize, y: usize) -> u16 {
        self.canvas.units[y * (self.width() / 8) + x].slice
    }

    /// Reads a block, or four smaller ones in its place.
    fn read_blocks(&mut self, x: usize, y: usize, level: u32) -> Result<()> {
        let size = 1 << level;
        let is_inside = x + size <= self.width() && y + size <= self.height();
        let is_split = match level {
            3 => false,
            _ if !is_inside => true,
            _ => self.coder.bit(&mut self.contexts.split[level as usize - 4]),
        };
        if !is_split {
            return self.read_block(x, y, level);
        }
        let half = size / 2;
        for (x, y) in [(x, y), (x + half, y), (x, y + half), (x + half, y + half)] {
            if x < self.width() && y < self.height() {
                self.read_blocks(x, y, level - 1)?;
            }
        }
        Ok(())
    }

    /// The unit at a place that counts 4 samples, if it belongs to this slice.
    fn unit(&self, x: isize, y: isize) -> Option<&Unit> {
        let (columns, rows) = (self.width() as isize / 4, self.height() as isize / 4);
        if x < 0 || y < 0 || x >= columns || y >= rows {
            return None;
        }
        let unit = &self.canvas.units[(y / 2 * (columns / 2) + x / 2) as usize];
        (unit.slice == self.number).then_some(unit)
    }

    fn read_block(&mut self, x: usize, y: usize, level: u32) -> Result<()> {
        let left = self.unit(x as isize / 4 - 1, y as isize / 4).copied();
        let before = left.map_or(self.quantizer, |left| left.quantizer);
        let has_left_mode = left.is_some_and(|left| left.has_chroma_mode);
        let (kind, mut has_residue) = match self.scene.kind {
            PictureKind::Intra => (Kind::IntraQuarters, true),
            _ => self.read_kind(level),
        };
        let mut unit = Unit {
            slice: self.number,
            size: level as u8,
            kind,
            split: Split::None,
            pattern: 0,
            quantizer: before,
            has_chroma_mode: true,
        };
        let mut modes = [intra::DC; 4];
        let mut chroma_mode = 0;
        if kind.is_intra() {
            (unit.kind, unit.split) = self.read_intra_kind(level);
            let count = if unit.split == Split::None { 1 } else { 4 };
            for part in 0..count {
                let (left, top, width, height) = place(unit.split, part, x, y, 1 << level);
                modes[part] = self.read_mode(left, top, width, height)?;
            }
            chroma_mode = self.read_chroma_mode(modes[0], has_left_mode)?;
            unit.has_chroma_mode = chroma_mode != 0;
        } else {
            self.read_motion(kind, x, y, level)?;
        }
        if has_residue {
            self.read_pattern(&mut unit, x, y)?;
            if !self.has_differences {
                unit.quantizer = self.quantizer;
            } else if unit.pattern != 0 {
                let difference = self.read_difference();
                self.had_difference = difference != 0;
                let half = 32 + 4 * (self.scene.sequence.bits as i32 - 8);
                let quantizer = i32::from(before) + difference;
                if difference.abs() > half || !(0..2 * half).contains(&quantizer) {
                    return Err(Error::Invalid("a quantizer"));
                }
                unit.quantizer = quantizer as u8;
            }
            if unit.pattern == 0 {
                self.had_difference = false;
            }
            has_residue = unit.pattern != 0;
        }
        self.coder.check()?;
        let columns = self.width() / 8;
        let count = 1 << (level - 3);
        for row in self.canvas.units[(y / 8) * columns..]
            .chunks_mut(columns)
            .take(count)
        {
            row[x / 8..][..count].fill(unit);
        }
        if unit.kind.is_intra() {
            self.build_intra(&unit, x, y, modes, chroma_mode)
        } else if has_residue {
            self.add_residue(&unit, x, y)
        } else {
            Ok(())
        }
    }

    /// Returns also whether there can be coefficients.
    fn read_kind(&mut self, level: u32) -> (Kind, bool) {
        let contexts = &mut self.contexts.block_kind;
        let mut number = self.coder.count(contexts, 5);
        if number == 5 && level > 3 {
            number += u32::from(!self.coder.rare_bit());
        }
        let has_shapes = level > 3 && self.scene.sequence.has_uneven_parts;
        let mut shape = |even: Kind, first: Kind, second: Kind| {
            let contexts = &mut self.contexts.uneven_shape;
            if !has_shapes || self.coder.bit(&mut contexts[0]) {
                even
            } else if self.coder.bit(&mut contexts[1]) {
                first
            } else {
                second
            }
        };
        match number {
            0 => (Kind::Skip, false),
            1 => (Kind::Skip, true),
            2 => (Kind::Whole, true),
            3 => (shape(Kind::Rows, Kind::RowsTop, Kind::RowsBottom), true),
            4 => (
                shape(Kind::Columns, Kind::ColumnsLeft, Kind::ColumnsRight),
                true,
            ),
            // There is no other kind for this number.
            5 if level > 3 => (Kind::Skip, false),
            _ => (Kind::IntraQuarters, true),
        }
    }

    fn read_intra_kind(&mut self, level: u32) -> (Kind, Split) {
        let has_strips = self.scene.sequence.has_intra_strips && matches!(level, 4 | 5);
        if level > 3 && !has_strips {
            return (Kind::Intra, Split::None);
        }
        let context = 1 + usize::from(has_strips);
        if !self.coder.bit(&mut self.contexts.transform_split[context]) {
            (Kind::Intra, Split::None)
        } else if !has_strips {
            (Kind::IntraQuarters, Split::Quarters)
        } else if self.coder.bit(&mut self.contexts.intra_shape) {
            (Kind::IntraRows, Split::Rows)
        } else {
            (Kind::IntraColumns, Split::Columns)
        }
    }

    /// Reads how a part is predicted.
    fn read_mode(&mut self, x: usize, y: usize, width: usize, height: usize) -> Result<u8> {
        let (column, row) = (x / 4, y / 4);
        let stride = self.width() / 4;
        let near = |slice: &Self, x: isize, y: isize| match slice.unit(x, y) {
            Some(_) => slice.canvas.modes[y as usize * stride + x as usize],
            None => intra::DC,
        };
        let left = near(self, column as isize - 1, row as isize);
        let top = near(self, column as isize, row as isize - 1);
        let likely = match left == top {
            true if left == intra::DC => [intra::DC, intra::SMOOTH],
            true => [intra::DC, left],
            false => [left.min(top), left.max(top)],
        };
        let contexts = &mut self.contexts.luma_mode;
        let mode = if self.coder.bit(&mut contexts[0]) {
            likely[usize::from(self.coder.bit(&mut contexts[6]))]
        } else {
            let mut mode = 0;
            for context in &mut contexts[1..6] {
                mode = mode << 1 | u8::from(self.coder.bit(context));
            }
            mode + u8::from(mode >= likely[0]) + u8::from(mode + 1 >= likely[1])
        };
        if mode >= intra::MODES {
            return Err(Error::Invalid("the prediction of a block"));
        }
        for row in self.canvas.modes[row * stride..]
            .chunks_mut(stride)
            .take(height / 4)
        {
            row[column..][..width / 4].fill(mode);
        }
        Ok(mode)
    }

    /// Returns 0 for the same mode as luma.
    fn read_chroma_mode(&mut self, luma: u8, has_left_mode: bool) -> Result<u8> {
        let contexts = &mut self.contexts.chroma_mode;
        if self.coder.bit(&mut contexts[usize::from(has_left_mode)]) {
            return Ok(0);
        }
        let mode = 1 + self.coder.count(&mut contexts[2..], 3) as u8;
        // One of them would be the same as luma.
        let same = CHROMA_MODES.iter().position(|&mode| mode == luma);
        match same.is_some_and(|same| mode > same as u8) {
            true if mode == 4 => Err(Error::Invalid("the prediction of chroma")),
            true => Ok(mode + 1),
            false => Ok(mode),
        }
    }

    /// Reads which parts have coefficients.
    fn read_pattern(&mut self, unit: &mut Unit, x: usize, y: usize) -> Result<()> {
        let pattern = &mut self.contexts.pattern;
        if unit.kind.is_intra() {
            self.read_luma_pattern(unit, x, y);
            let pattern = &mut self.contexts.pattern;
            if self.coder.bit(&mut pattern[6]) {
                unit.pattern |= if self.coder.bit(&mut pattern[7]) {
                    0x30
                } else {
                    0x10 << u32::from(self.coder.bit(&mut pattern[7]))
                };
            }
            return Ok(());
        }
        let is_empty = unit.kind != Kind::Skip && self.coder.bit(&mut pattern[8]);
        let is_split = is_empty || self.coder.bit(&mut self.contexts.transform_split[0]);
        if is_split {
            let has_strips = self.scene.sequence.has_inter_strips && unit.size > 3;
            unit.split = match unit.kind {
                _ if !has_strips => Split::Quarters,
                kind if kind.has_rows() => Split::Rows,
                kind if kind.has_columns() => Split::Columns,
                _ => Split::Quarters,
            };
        }
        if is_empty {
            return Ok(());
        }
        if self.coder.bit(&mut pattern[4]) {
            unit.pattern = if self.coder.bit(&mut pattern[5]) {
                0x30
            } else {
                0x10 << u32::from(self.coder.bit(&mut pattern[5]))
            };
        }
        if !is_split && unit.pattern == 0 {
            // There has to be something.
            unit.pattern = 1;
        } else {
            self.read_luma_pattern(unit, x, y);
        }
        Ok(())
    }

    fn read_luma_pattern(&mut self, unit: &mut Unit, x: usize, y: usize) {
        let count = if unit.split == Split::None { 1 } else { 4 };
        for part in 0..count {
            let (left, top, _, _) = place(unit.split, part, x, y, 1 << unit.size);
            let has = |x4: isize, y4: isize| match x4 * 4 >= x as isize && y4 * 4 >= y as isize {
                true => has_luma(unit, x4, y4),
                false => self.unit(x4, y4).is_some_and(|unit| has_luma(unit, x4, y4)),
            };
            let (left, top) = (left as isize / 4, top as isize / 4);
            let context = usize::from(has(left - 1, top)) + 2 * usize::from(has(left, top - 1));
            let bit = self.coder.bit(&mut self.contexts.pattern[context]);
            unit.pattern |= u8::from(bit) << part;
        }
    }

    /// Reads how much the quantizer changes.
    fn read_difference(&mut self) -> i32 {
        let contexts = &mut self.contexts.quantizer;
        if self
            .coder
            .bit(&mut contexts[usize::from(self.had_difference)])
        {
            return 0;
        }
        let number = 1 + self.coder.count(&mut contexts[2..], 256) as i32;
        match number % 2 {
            1 => (number + 1) / 2,
            _ => -number / 2,
        }
    }

    /// Reads the motion of a block, and predicts it.
    fn read_motion(&mut self, kind: Kind, x: usize, y: usize, level: u32) -> Result<()> {
        let size = 1usize << level;
        if kind == Kind::Skip {
            return self.skip(x, y, level);
        }
        let second = kind.second_start() * size / 4;
        let parts = [(x, y, size, size); 2];
        let mut parts = if kind.has_rows() {
            let [(x, y, width, height), _] = parts;
            [
                (x, y, width, second),
                (x, y + second, width, height - second),
            ]
        } else if kind.has_columns() {
            let [(x, y, width, height), _] = parts;
            [
                (x, y, second, height),
                (x + second, y, width - second, height),
            ]
        } else {
            parts
        }
        .map(|(x, y, width, height)| Part {
            x,
            y,
            width,
            height,
            motion: INTRA,
        });
        let count = if kind == Kind::Whole { 1 } else { 2 };
        let parts = &mut parts[..count];
        let is_small = count == 2 && level == 3;
        let mut spread = 0;
        if self.scene.kind == PictureKind::B {
            self.read_directions(parts, is_small);
        } else {
            self.read_sources(parts, is_small);
            let is_single = parts.iter().all(|part| part.motion.sources[1] == NOTHING);
            if self.scene.kind == PictureKind::F && is_single && !is_small {
                spread = self.read_spread(level);
            }
        }
        for part in &*parts {
            self.store(part);
        }
        for list in 0..2 {
            for (number, part) in parts.iter_mut().enumerate() {
                if part.motion.sources[list] == NOTHING {
                    continue;
                }
                let [first, _] = part.motion.vectors;
                let distances = self.scene.distances;
                let vector = if list == 0 || !self.is_made_from_first(part) {
                    let guess = self.guess(part, number, list)?;
                    let difference = self.read_vector()?;
                    guess.plus(difference, self.scene.sequence.has_growing_steps)
                } else {
                    let [one, other] = part.motion.sources.map(|source| source as usize);
                    let (Some(&one), Some(&other)) = (distances.get(one), distances.get(other))
                    else {
                        return Err(MISSING_REFERENCE);
                    };
                    let vector = other.scale_same_place(first, one);
                    match part.motion.is_symmetric {
                        true => vector.negated(),
                        false => vector,
                    }
                };
                part.motion.vectors[list] = vector;
                self.store(part);
            }
        }
        for part in &*parts {
            self.predict(part, spread)?;
        }
        Ok(())
    }

    fn is_made_from_first(&self, part: &Part) -> bool {
        self.scene.kind != PictureKind::B || part.motion.is_symmetric
    }

    /// Reads how parts are predicted in a B picture.
    fn read_directions(&mut self, parts: &mut [Part], is_small: bool) {
        // 0 is from the earlier picture, 1 from the later one, 2 from both with one vector, and
        // 3 from both with two.
        let contexts = &mut self.contexts.direction;
        let directions = if parts.len() == 1 {
            [self.coder.count(&mut contexts[..3], 3); 2]
        } else if is_small {
            let contexts = &mut self.contexts.small_direction;
            let first = u32::from(!self.coder.bit(&mut contexts[0]));
            let is_same = self.coder.bit(&mut contexts[1]);
            [first, if is_same { first } else { 1 - first }]
        } else {
            let first = self.coder.count(&mut contexts[3..6], 3);
            let second = if self.coder.bit(&mut contexts[6]) {
                first
            } else {
                let others = [[1, 2, 3], [0, 2, 3], [0, 1, 3], [0, 1, 2]][first as usize];
                let contexts = &mut contexts[7 + 2 * first as usize..][..2];
                others[self.coder.count(contexts, 2) as usize]
            };
            [first, second].map(|direction| [3, 1, 0, 2][direction as usize])
        };
        for (part, direction) in parts.iter_mut().zip(directions) {
            part.motion = with_direction(direction);
        }
    }

    /// Reads which pictures the parts use in other pictures.
    fn read_sources(&mut self, parts: &mut [Part], is_small: bool) {
        let count = self.scene.references.len() as u32;
        let has_pairs = self.scene.kind == PictureKind::F
            && count > 1
            && self.scene.sequence.has_pairs
            && !is_small;
        let mut pairs = [false; 2];
        if has_pairs {
            let contexts = &mut self.contexts.direction;
            if parts.len() == 1 {
                pairs[0] = self.coder.bit(&mut contexts[0]);
            } else {
                pairs[0] = self.coder.bit(&mut contexts[1]);
                pairs[1] = pairs[0] == self.coder.bit(&mut contexts[2]);
            }
        }
        for (part, is_pair) in parts.iter_mut().zip(pairs) {
            let first = match count {
                0 | 1 => 0,
                _ => self.coder.count(&mut self.contexts.reference, count - 1) as i8,
            };
            let second = if is_pair {
                i8::from(first == 0)
            } else {
                NOTHING
            };
            part.motion.sources = [first, second];
        }
    }

    /// Reads which two places around the vector are mixed.
    fn read_spread(&mut self, level: u32) -> usize {
        let contexts = &mut self.contexts.direction[3 * (level as usize - 3) + 3..][..3];
        if !self.coder.bit(&mut contexts[0]) {
            0
        } else if !self.coder.bit(&mut contexts[1]) {
            3 + usize::from(self.coder.even_bit())
        } else if !self.coder.bit(&mut contexts[2]) {
            7 + usize::from(self.coder.even_bit())
        } else {
            let far = usize::from(self.coder.even_bit());
            1 + 4 * far + usize::from(self.coder.even_bit())
        }
    }

    fn read_vector(&mut self) -> Result<Vector> {
        let mut vector = [0; 2];
        for (value, contexts) in vector.iter_mut().zip(&mut self.contexts.vector) {
            let mut size = 0;
            while size < 3 && self.coder.bit(&mut contexts[size]) {
                size += 1;
            }
            let mut size = size as i32;
            if size == 3 {
                size += i32::from(self.coder.even_bit());
                size += 2 * self.coder.number()? as i32;
            }
            let is_negative = size != 0 && self.coder.even_bit();
            *value = if is_negative { -size } else { size } as i16;
        }
        let [x, y] = vector;
        Ok(Vector { x, y })
    }

    /// Remembers the motion of a part.
    fn store(&mut self, part: &Part) {
        let stride = self.width() / 4;
        let rows = self.canvas.motion[part.y / 4 * stride..].chunks_mut(stride);
        for row in rows.take(part.height / 4) {
            row[part.x / 4..][..part.width / 4].fill(part.motion);
        }
    }

    /// The motion at a place that counts 4 samples, if it belongs to this slice.
    fn motion(&self, x: isize, y: isize) -> Option<Motion> {
        self.unit(x, y)?;
        let stride = self.width() / 4;
        Some(self.canvas.motion[y as usize * stride + x as usize])
    }

    /// Whether the block above and to the right of a part is decoded already.
    fn has_right(&self, x: usize, y: usize, width: usize) -> bool {
        let mask = (1 << (self.scene.sequence.tree_size - 2)) - 1;
        let (right, row) = ((x + width) / 4, (y / 4) & mask);
        let last = (right - 1) & mask;
        row == 0 || (last != mask && is_before((last + 1, row - 1), (last, row)))
    }

    /// Guesses the vector of a part.
    fn guess(&self, part: &Part, number: usize, list: usize) -> Result<Vector> {
        let (x, y) = (part.x as isize / 4, part.y as isize / 4);
        let right = match self.has_right(part.x, part.y, part.width) {
            true => self.motion(x + part.width as isize / 4, y - 1),
            false => None,
        };
        let near = [
            self.motion(x - 1, y),
            self.motion(x, y - 1),
            right.or_else(|| self.motion(x - 1, y - 1)),
        ];
        let preferred = match (part.width.cmp(&part.height), number) {
            (std::cmp::Ordering::Equal, _) => Guess::Middle,
            (std::cmp::Ordering::Less, 0) => Guess::Left,
            (std::cmp::Ordering::Less, _) => Guess::Right,
            (std::cmp::Ordering::Greater, 0) => Guess::Top,
            (std::cmp::Ordering::Greater, _) => Guess::Left,
        };
        let source = part.motion.sources[list];
        let distance = self.distance(source)?;
        // If there are backgrounds, the last picture has the place of one. Its vectors say
        // nothing about others.
        let has_background = self.scene.sequence.has_backgrounds
            && matches!(self.scene.kind, PictureKind::P | PictureKind::F);
        let last = self.scene.references.len() as i8 - 1;
        let fits = |other: i8| !has_background || (other == last) == (source == last);
        let near = near.map(|motion| {
            let motion = motion.unwrap_or(INTRA);
            match self.distance(motion.sources[list]) {
                Ok(other) if fits(motion.sources[list]) => (
                    distance.scale_neighbour(motion.vectors[list], other),
                    motion.sources[list],
                ),
                _ => (Vector::default(), NOTHING),
            }
        });
        Ok(motion::guess(near, source, preferred))
    }

    fn distance(&self, source: i8) -> Result<Distance> {
        let distance = self.scene.distances.get(source as usize);
        distance.copied().ok_or(MISSING_REFERENCE)
    }

    /// Finds the motion of the first reference at the same place. It is only kept for each
    /// 16x16 samples. Returns also how far that one goes.
    fn same_place(&self, x: usize, y: usize) -> Result<Option<(Vector, Distance)>> {
        let reference = self.scene.references.first().ok_or(MISSING_REFERENCE)?;
        let center = |place: usize, size: usize| {
            let start = place / 16 * 4;
            match start + 2 < size {
                true => start + 2,
                false => (start + size) >> 1,
            }
        };
        let (columns, rows) = (self.width() / 4, self.height() / 4);
        let motion = reference.motion[center(y, rows) * columns + center(x, columns)];
        let distance = reference.distances.get(motion.sources[0] as usize);
        Ok(distance.map(|&distance| (motion.vectors[0], distance)))
    }

    /// Takes the motion of a block from elsewhere, and predicts it.
    fn skip(&mut self, x: usize, y: usize, level: u32) -> Result<()> {
        let size = 1usize << level;
        let kind = self.scene.kind;
        let count = self.scene.references.len();
        let mut weight = 0;
        if kind == PictureKind::F && self.scene.sequence.has_weighted_skip && count > 1 {
            let contexts = &mut self.contexts.weighted_skip;
            weight = self.coder.count(contexts, count as u32 - 1);
        }
        let has_modes = match kind {
            PictureKind::F => weight == 0 && self.scene.sequence.has_skip_modes,
            _ => kind == PictureKind::B,
        };
        let mode = match has_modes {
            true => self.coder.count(&mut self.contexts.skip_kind, 4),
            false => 0,
        };
        let mut part = Part {
            x,
            y,
            width: size,
            height: size,
            motion: INTRA,
        };
        if mode > 0 {
            let near = self.around(&part);
            part.motion = match kind {
                PictureKind::B => skip_b(near, mode),
                _ => skip_f(near, mode),
            };
            self.store(&part);
            return self.predict(&part, 0);
        }
        let half = if level > 3 { size / 2 } else { size };
        (part.width, part.height) = (half, half);
        for (part_x, part_y) in [(0, 0), (half, 0), (0, half), (half, half)] {
            if part_x == size || part_y == size {
                continue;
            }
            (part.x, part.y) = (x + part_x, y + part_y);
            let same = self.same_place(part.x, part.y)?;
            part.motion = if kind == PictureKind::B {
                let (earlier, later) = (self.distance(EARLIER)?, self.distance(LATER)?);
                let mut motion = with_direction(2);
                motion.vectors = match same {
                    Some((vector, other)) => [
                        earlier.scale_later(vector, other),
                        later.scale_later(vector, other).negated(),
                    ],
                    None => {
                        let whole = Part {
                            x,
                            y,
                            width: size,
                            height: size,
                            motion,
                        };
                        [self.guess(&whole, 0, 0)?, self.guess(&whole, 0, 1)?]
                    }
                };
                motion
            } else {
                let first = self.distance(0)?;
                let vector = match same {
                    Some((vector, other)) => first.scale_same_place(vector, other),
                    None => Vector::default(),
                };
                let mut motion = Motion {
                    vectors: [vector, Vector::default()],
                    sources: [0, NOTHING],
                    is_symmetric: false,
                };
                if weight > 0 {
                    let second = self.distance(weight as i8)?;
                    motion.vectors[1] = second.scale_same_place(vector, first);
                    motion.sources[1] = weight as i8;
                }
                motion
            };
            self.store(&part);
            self.predict(&part, 0)?;
        }
        Ok(())
    }

    /// The motion at six places around a block.
    fn around(&self, part: &Part) -> [Option<Motion>; 6] {
        let (x, y) = (part.x as isize / 4, part.y as isize / 4);
        let size = part.width as isize / 4;
        let has_right = self.has_right(part.x, part.y, part.width);
        [
            self.motion(x - 1, y - 1),
            self.motion(x, y - 1),
            self.motion(x - 1, y),
            self.motion(x + size, y - 1).filter(|_| has_right),
            self.motion(x + size - 1, y - 1),
            self.motion(x - 1, y + size - 1),
        ]
    }

    /// Predicts a part from other pictures. With a `spread` it mixes two places.
    fn predict(&mut self, part: &Part, spread: usize) -> Result<()> {
        let bits = self.scene.sequence.bits;
        let mut vectors = part.motion.vectors;
        let mut sources = part.motion.sources;
        if spread > 0 {
            let (x, y) = [(1, 0), (0, 1), (1, -1), (1, 1)][(spread - 1) % 4];
            let far = if spread > 4 { 2 } else { 1 };
            let Vector {
                x: start_x,
                y: start_y,
            } = vectors[0];
            vectors = [-far, far].map(|far| Vector {
                x: start_x.wrapping_add(far * x),
                y: start_y.wrapping_add(far * y),
            });
            sources[1] = sources[0];
        }
        let room = &mut *self.room;
        for (number, target) in self.canvas.picture.planes.iter_mut().enumerate() {
            let shift = usize::from(number > 0);
            let (x, y) = (part.x >> shift, part.y >> shift);
            let (width, height) = (part.width >> shift, part.height >> shift);
            let mut count = 0;
            for (&source, vector) in sources.iter().zip(vectors) {
                if source == NOTHING {
                    continue;
                }
                let reference = self.scene.references.get(source as usize);
                let reference = reference.ok_or(MISSING_REFERENCE)?;
                let plane: &Plane<S> = &reference.picture.planes[number];
                let place = (
                    (x << (2 + shift)) as i32 + i32::from(vector.x),
                    (y << (2 + shift)) as i32 + i32::from(vector.y),
                );
                let prediction = &mut room.predictions[count];
                motion::predict(prediction, plane, number > 0, place, (width, height), bits);
                count += 1;
            }
            let stride = target.width;
            let rows = target.samples[y * stride..].chunks_mut(stride).take(height);
            let [first, second] = &room.predictions;
            let sources = first.chunks_exact(width).zip(second.chunks_exact(width));
            for (row, (first, second)) in rows.zip(sources) {
                let row = &mut row[x..][..width];
                if count == 1 {
                    for (sample, &first) in row.iter_mut().zip(first) {
                        *sample = S::from_word(first);
                    }
                } else {
                    for ((sample, &first), &second) in row.iter_mut().zip(first).zip(second) {
                        *sample = S::from_word((first + second + 1) >> 1);
                    }
                }
            }
        }
        Ok(())
    }

    /// Predicts a block from the samples around it, and adds what the coefficients say.
    fn build_intra(
        &mut self,
        unit: &Unit,
        x: usize,
        y: usize,
        modes: [u8; 4],
        chroma_mode: u8,
    ) -> Result<()> {
        let size = 1usize << unit.size;
        let count = if unit.split == Split::None { 1 } else { 4 };
        for (part, &mode) in modes[..count].iter().enumerate() {
            let (left, top, width, height) = place(unit.split, part, x, y, size);
            let has = self.neighbours(left, top, width, height);
            self.fill(0, (left, top), (width, height), mode, has);
            if unit.pattern >> part & 1 > 0 {
                let second = Second {
                    mode,
                    has_top: has.top,
                    has_left: has.left,
                };
                self.add_luma(unit, part, (x, y), Some(second))?;
            }
        }
        let mode = match chroma_mode {
            0 => modes[0],
            _ => CHROMA_MODES[usize::from(chroma_mode) - 1],
        };
        let has = self.neighbours(x, y, size, size);
        for plane in 1..3 {
            self.fill(plane, (x / 2, y / 2), (size / 2, size / 2), mode, has);
        }
        self.add_chroma(unit, x, y)
    }

    /// Finds out which neighbours of a part can be used.
    fn neighbours(&self, x: usize, y: usize, width: usize, height: usize) -> Neighbours {
        let (x4, y4) = (x as isize / 4, y as isize / 4);
        let has = |x: isize, y: isize| self.unit(x, y).is_some();
        let mask = (1 << (self.scene.sequence.tree_size - 2)) - 1;
        let (column, last) = ((x / 4) & mask, ((y + height) / 4 - 1) & mask);
        let has_below =
            last != mask && (column == 0 || is_before((column - 1, last + 1), (column, last)));
        Neighbours {
            left: has(x4 - 1, y4),
            top: has(x4, y4 - 1),
            corner: has(x4 - 1, y4 - 1),
            right: self.has_right(x, y, width) && has(x4 + width as isize / 2 - 1, y4 - 1),
            below: has_below && has(x4 - 1, y4 + height as isize / 2 - 1),
        }
    }

    fn fill(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        size: (usize, usize),
        mode: u8,
        has: Neighbours,
    ) {
        let bits = self.scene.sequence.bits;
        let plane = &mut self.canvas.picture.planes[plane];
        let (stride, start) = (plane.width, y * plane.width + x);
        let around = Around::new(&plane.samples, stride, start, size, has, 1 << (bits - 1));
        let target = &mut plane.samples[start..];
        intra::predict(target, stride, size, mode, &around, has, bits);
    }

    fn add_residue(&mut self, unit: &Unit, x: usize, y: usize) -> Result<()> {
        for part in 0..4 {
            if unit.pattern >> part & 1 > 0 {
                self.add_luma(unit, part, (x, y), None)?;
            }
        }
        self.add_chroma(unit, x, y)
    }

    fn add_luma(
        &mut self,
        unit: &Unit,
        part: usize,
        (x, y): (usize, usize),
        second: Option<Second>,
    ) -> Result<()> {
        let (x, y, width, height) = place(unit.split, part, x, y, 1 << unit.size);
        let bits = self.scene.sequence.bits;
        let size = u32::from(unit.size) - u32::from(unit.split != Split::None);
        let quantizer = Quantizer::new(unit.quantizer, size, bits);
        // Blocks with 64 rows or columns only have coefficients for half as many.
        let shift = usize::from(width.max(height) == 64);
        let layout = Layout {
            width: width >> shift,
            height: height >> shift,
            is_luma: true,
            direction: second.map_or(Direction::Other, |second| direction(second.mode)),
        };
        let second = second.filter(|_| self.scene.sequence.has_second_transform);
        self.add(0, (x, y), (width, height), layout, quantizer, second)
    }

    fn add_chroma(&mut self, unit: &Unit, x: usize, y: usize) -> Result<()> {
        let size = 1 << (unit.size - 1);
        let bits = self.scene.sequence.bits;
        for plane in 1..3 {
            if unit.pattern >> (3 + plane) & 1 == 0 {
                continue;
            }
            let difference = self.scene.chroma_quantizers[plane - 1];
            let quantizer = chroma_quantizer(unit.quantizer.into(), difference, bits);
            let quantizer = Quantizer::new(quantizer, u32::from(unit.size) - 1, bits);
            let layout = Layout {
                width: size,
                height: size,
                is_luma: false,
                direction: Direction::Other,
            };
            self.add(plane, (x / 2, y / 2), (size, size), layout, quantizer, None)?;
        }
        Ok(())
    }

    /// Reads coefficients and adds the differences to the samples.
    fn add(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        layout: Layout,
        quantizer: Quantizer,
        second: Option<Second>,
    ) -> Result<()> {
        let bits = self.scene.sequence.bits;
        let block = &mut self.room.block;
        let used = residue::read(
            &mut self.coder,
            &mut self.contexts,
            layout,
            quantizer,
            block,
        )?;
        let shape = Shape {
            width,
            height,
            used,
        };
        transform::inverse(block, shape, second, bits);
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
        Ok(())
    }
}

/// A part of a block that is predicted with the same vectors.
struct Part {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    motion: Motion,
}

/// The modes of chroma, if they are not the same as for luma.
const CHROMA_MODES: [u8; 4] = [intra::DC, intra::ACROSS, intra::DOWN, intra::SMOOTH];

/// The place and the size of a part of a block.
fn place(
    split: Split,
    part: usize,
    x: usize,
    y: usize,
    size: usize,
) -> (usize, usize, usize, usize) {
    let (left, top, width, height) = split.part(part);
    let quarter = size / 4;
    (
        x + left * quarter,
        y + top * quarter,
        width * quarter,
        height * quarter,
    )
}

/// Whether the part of a block at a place has coefficients. The place counts 4 samples.
fn has_luma(unit: &Unit, x: isize, y: isize) -> bool {
    let size = 1 << (unit.size - 2);
    let (x, y) = (x as usize % size, y as usize % size);
    let part = match unit.split {
        Split::None => 0,
        Split::Rows => 4 * y / size,
        Split::Columns => 4 * x / size,
        Split::Quarters => 2 * x / size + 2 * (2 * y / size),
    };
    unit.pattern >> part & 1 > 0
}

/// Which order the coefficients have for a mode.
fn direction(mode: u8) -> Direction {
    match mode {
        8..=16 | 32 => Direction::Down,
        3 | 4 | 20..=28 => Direction::Across,
        _ => Direction::Other,
    }
}

/// The motion for a way to predict parts of B pictures, without vectors.
fn with_direction(direction: u32) -> Motion {
    Motion {
        sources: match direction {
            0 => [EARLIER, NOTHING],
            1 => [NOTHING, LATER],
            _ => [EARLIER, LATER],
        },
        is_symmetric: direction == 2,
        ..INTRA
    }
}

/// Makes the motion of a block in a B picture from that of its neighbours.
fn skip_b(near: [Option<Motion>; 6], mode: u32) -> Motion {
    let of_kind = |kind: fn(&Motion) -> bool| {
        let mut found = near.into_iter().flatten().filter(kind);
        let first = found.next();
        let last = found.next_back();
        // The first one, and the last one, which can be the same.
        (first, last.or(first), last.is_some())
    };
    let (first_pair, pair, has_pairs) =
        of_kind(|motion| motion.sources == [EARLIER, LATER] && !motion.is_symmetric);
    let (_, symmetric, _) =
        of_kind(|motion| motion.sources == [EARLIER, LATER] && motion.is_symmetric);
    let (_, earlier, _) = of_kind(|motion| motion.sources == [EARLIER, NOTHING]);
    let (_, later, _) = of_kind(|motion| motion.sources == [NOTHING, LATER]);
    let forward = earlier.map(|motion| motion.vectors[0]);
    let backward = later.map(|motion| motion.vectors[1]);
    // With several pairs, the first one fills in for what is missing.
    let spare = if has_pairs { first_pair } else { None };
    let any = spare.or(pair);
    let vectors = match mode {
        1 => match (pair, forward, backward) {
            (Some(pair), _, _) => pair.vectors,
            (None, Some(forward), Some(backward)) => [forward, backward],
            _ => Default::default(),
        },
        3 => match (symmetric.or(spare), backward, forward) {
            (Some(motion), _, _) => motion.vectors,
            (None, Some(backward), _) => [backward.negated(), backward],
            (None, None, Some(forward)) => [forward, forward.negated()],
            _ => Default::default(),
        },
        2 => {
            let vector = backward.or(any.map(|motion| motion.vectors[1]));
            [Vector::default(), vector.unwrap_or_default()]
        }
        _ => {
            let vector = forward.or(any.map(|motion| motion.vectors[0]));
            [vector.unwrap_or_default(), Vector::default()]
        }
    };
    Motion {
        vectors,
        ..with_direction([2, 3, 1, 2, 0][mode as usize])
    }
}

/// Makes the motion of a block in an F picture from that of its neighbours.
fn skip_f(near: [Option<Motion>; 6], mode: u32) -> Motion {
    let used = near
        .into_iter()
        .flatten()
        .filter(|motion| motion.sources[0] != NOTHING);
    let (pairs, singles): (Vec<_>, Vec<_>) = used.partition(|motion| motion.sources[1] != NOTHING);
    let [pairs, singles] =
        [pairs, singles].map(|found| (found.first().copied(), found.last().copied(), found.len()));
    let join = |one: Motion, other: Motion| Motion {
        vectors: [one.vectors[0], other.vectors[0]],
        sources: [one.sources[0], other.sources[0]],
        is_symmetric: false,
    };
    // Two single ones together are a pair.
    let joined = match singles {
        (Some(first), Some(last), 2..) => Some(join(last, first)),
        _ => None,
    };
    let nothing = Motion {
        sources: [0, 0],
        ..INTRA
    };
    let single = |motion: Motion, list: usize| Motion {
        vectors: [motion.vectors[list], Vector::default()],
        sources: [motion.sources[list], NOTHING],
        is_symmetric: false,
    };
    let first_pair = pairs.1.or(joined);
    match mode {
        1 => first_pair.unwrap_or(nothing),
        2 => match pairs {
            (Some(first), _, 2..) => first,
            (_, _, 1) => joined.unwrap_or(nothing),
            _ => nothing,
        },
        3 => match (singles.1, pairs.0) {
            (Some(last), _) => single(last, 0),
            (None, Some(first)) => single(first, 0),
            _ => single(nothing, 0),
        },
        _ => match (singles, pairs.0) {
            ((Some(first), _, 2..), _) => single(first, 0),
            (_, Some(first)) => single(first, 1),
            _ => single(nothing, 0),
        },
    }
}
