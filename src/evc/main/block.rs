//! The blocks of a picture in the Main profile: what the stream says about them, and their
//! samples.

use std::sync::Arc;

use super::candidates::{Around, Model, Recent, Rules};
use super::coefficients::{Shape, read_levels, read_runs};
use super::filter::Outline;
use super::header::{Tile, Tools};
use super::intra::{self, Edges, Sides};
use super::models;
use super::motion::{self, MOST, Place, Prediction, Room, Turn};
use super::noise;
use super::transform::{self, Kind};
use crate::avs2::motion::{NOTHING, Vector};
use crate::error::{Error, Result};
use crate::evc::arithmetic::Arithmetic;
use crate::evc::block::Reference;
use crate::evc::intra as baseline;
use crate::evc::motion::join;
use crate::evc::transform::Block;
use crate::picture::{Picture, Plane, Sample};

/// The largest transform as a power of two.
const TRANSFORM_LOG: u32 = 6;

/// How a block is predicted from other pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    pub vectors: [Vector; 2],
    /// Which pictures of both lists it uses, or [`NOTHING`].
    pub sources: [i8; 2],
}

pub const NO_MOTION: Motion = Motion {
    vectors: [Vector { x: 0, y: 0 }; 2],
    sources: [NOTHING; 2],
};

/// What is known about 4x4 samples.
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    pub motion: Motion,
    /// The vectors after a search for better ones.
    pub refined: [Vector; 2],
    pub is_done: bool,
    pub is_intra: bool,
    /// Whether it is copied from the same picture.
    pub is_copy: bool,
    /// Whether it has nothing but a number for its motion.
    pub is_skipped: bool,
    /// Whether luma has coefficients.
    pub is_coded: bool,
    /// Whether only a part of the block can have them.
    pub is_partial: bool,
    /// How intra blocks are predicted.
    pub mode: u8,
    pub quantizer: u8,
    /// How many corners have vectors if the block turns, minus one.
    pub turn: u8,
    /// The first unit of the block.
    pub start: [u16; 2],
    /// The size of the block as powers of two.
    pub logs: [u8; 2],
    pub tile: u16,
}

pub const UNIT: Unit = Unit {
    motion: NO_MOTION,
    refined: [Vector { x: 0, y: 0 }; 2],
    is_done: false,
    is_intra: false,
    is_copy: false,
    is_skipped: false,
    is_coded: false,
    is_partial: false,
    mode: intra::MEAN,
    quantizer: 0,
    turn: 0,
    start: [0; 2],
    logs: [0; 2],
    tile: 0,
};

/// The picture that is decoded.
pub struct Canvas<S> {
    pub picture: Picture<S>,
    pub units: Vec<Unit>,
    /// How many units are in a row.
    pub columns: usize,
}

/// What all blocks of a picture have in common.
pub struct Scene<'a, S> {
    pub tools: &'a Tools,
    /// For each list. P pictures have only one, and intra pictures have none.
    pub references: [&'a [Arc<Reference<S>>]; 2],
    pub candidates: Rules<'a>,
    pub motion: motion::Rules,
    /// Whether intra blocks use only the samples of other intra blocks.
    pub is_separate: bool,
    /// The smallest area whose quantizer can change, as a power of two.
    pub change_area: Option<u32>,
    /// The quantizers of Cb and Cr by that of luma.
    pub chroma: [&'a [i32]; 2],
    /// The quantizer at the start of each tile.
    pub quantizer: i32,
    /// Whether steps can change which lists are used.
    pub has_groups: bool,
    /// Whether the largest blocks say if they use the adaptive filter.
    pub has_filter_flags: bool,
}

/// Which kinds of blocks there can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Allowed {
    All,
    Inter,
    Intra,
}

/// How a block is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Split {
    Quad,
    /// Into parts next to each other or not, and with three parts or not.
    Line(bool, bool),
}

/// A block that can be split.
#[derive(Debug, Clone, Copy)]
struct Node {
    x: usize,
    y: usize,
    logs: [u32; 2],
    allowed: Allowed,
    /// Whether the parts go from right to left.
    is_reversed: bool,
    change: Change,
}

/// When the quantizer can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// The block is a part of one that was too small for it.
    Never,
    /// For each block with coefficients.
    Always,
    /// The next time there are coefficients.
    Later,
    /// For the next block, even without coefficients.
    Now,
}

/// A part of a block that has all the coefficients.
#[derive(Debug, Clone, Copy)]
struct Partial {
    /// Whether it is as wide as the block.
    has_rows: bool,
    is_quarter: bool,
    is_end: bool,
}

/// What the coefficients of a block say.
#[derive(Default)]
struct Residue {
    /// For each plane and up to four parts.
    coded: [[bool; 4]; 3],
    sides: Option<[bool; 2]>,
    partial: Option<Partial>,
}

/// The motion that the stream gives to a block.
struct Inter {
    motion: Motion,
    model: Option<Model>,
    /// Whether the motion is improved.
    is_searched: bool,
}

pub struct Decoder<'a, S> {
    scene: &'a Scene<'a, S>,
    canvas: &'a mut Canvas<S>,
    pub coder: Arithmetic<'a>,
    /// The blocks that were decoded, for the filter at their edges.
    outlines: &'a mut Vec<Outline>,
    /// The quantizer of the last block.
    quantizer: i32,
    change: Change,
    is_changed: bool,
    recent: Recent,
    /// The coefficients of each plane, for up to four parts.
    blocks: Vec<Block>,
    /// How many columns and rows of them are used.
    used: [(usize, usize); 12],
    predictions: [Prediction; 2],
    room: Room,
    edges: Box<Edges>,
    /// How much larger than the largest sample the prediction of each plane was.
    excess: [u16; 3],
}

impl<'a, S: Sample> Decoder<'a, S> {
    pub fn new(
        scene: &'a Scene<'a, S>,
        canvas: &'a mut Canvas<S>,
        outlines: &'a mut Vec<Outline>,
        coder: Arithmetic<'a>,
    ) -> Decoder<'a, S> {
        let plane = || vec![0; MOST * MOST];
        Decoder {
            scene,
            canvas,
            coder,
            outlines,
            quantizer: scene.quantizer,
            change: Change::Always,
            is_changed: false,
            recent: Recent::default(),
            blocks: vec![[0; 64 * 64]; 12],
            used: [(0, 0); 12],
            predictions: [(); 2].map(|()| [plane(), plane(), plane()]),
            room: motion::room(),
            edges: Box::new(Edges::EMPTY),
            excess: [0; 3],
        }
    }

    /// Decodes the largest blocks of a tile. `is_filtered` gets whether each one uses the adaptive
    /// filter.
    pub fn tile(&mut self, tile: &Tile, is_filtered: &mut [bool]) -> Result<()> {
        let log = self.scene.tools.tree_log;
        let columns = self.scene.motion.picture.0.div_ceil(1 << log);
        for y in (tile.y..tile.y + tile.height).step_by(1 << log) {
            self.recent.clear();
            for x in (tile.x..tile.x + tile.width).step_by(1 << log) {
                if self.scene.has_filter_flags {
                    let is_used = self.coder.bit(models::ADAPTIVE);
                    is_filtered[(y >> log) * columns + (x >> log)] = is_used;
                }
                self.tree(Node {
                    x,
                    y,
                    logs: [log; 2],
                    allowed: Allowed::All,
                    is_reversed: false,
                    change: match self.scene.tools.has_areas {
                        true => Change::Never,
                        false => Change::Always,
                    },
                })?;
            }
        }
        match self.coder.end() {
            true => self.coder.check(),
            false => Err(Error::Invalid("the end of a tile")),
        }
    }

    fn around(&self, place: Place) -> Around<'_> {
        Around {
            units: &self.canvas.units,
            columns: self.canvas.columns,
            rows: self.canvas.units.len() / self.canvas.columns,
            x: place.x / 4,
            y: place.y / 4,
            width: place.width / 4,
            height: place.height / 4,
        }
    }

    fn tree(&mut self, mut node: Node) -> Result<()> {
        let (tools, scene) = (self.scene.tools, self.scene);
        let Node { x, y, logs, .. } = node;
        let [width, height] = logs.map(|log| 1 << log);
        let (picture_width, picture_height) = scene.motion.picture;
        let is_over = x + width > picture_width || y + height > picture_height;
        let split = self.read_split(&node, is_over)?;
        let area = logs[0] + logs[1];
        if let Some(least) = scene.change_area.filter(|_| tools.has_areas) {
            let is_now = node.change == Change::Now;
            if split.is_none() && area >= least && !is_now {
                node.change = match logs.contains(&7) {
                    true => Change::Now,
                    false => Change::Later,
                };
                self.is_changed = false;
            } else if (matches!(split, Some(Split::Line(_, true))) && area == least + 1)
                || (area == least && !is_now)
            {
                node.change = Change::Now;
                self.is_changed = false;
            }
        }
        let Some(split) = split else {
            if is_over {
                return Err(Error::Invalid("a block goes over the edge of the picture"));
            }
            self.coder.check()?;
            self.change = node.change;
            let has_chroma = node.allowed != Allowed::Intra;
            let is_intra = scene.references[0].is_empty() || (tools.has_merges && area == 4);
            let allowed = if is_intra {
                Allowed::Intra
            } else {
                node.allowed
            };
            return self.block(node, allowed, [true, has_chroma]);
        };
        self.read_order(&mut node, split, is_over);
        // Very small blocks have no chroma of their own.
        let child = match split {
            Split::Line(_, true) => area - 2,
            _ => area - 1,
        };
        let has_chroma = self.canvas.picture.planes.len() > 1;
        let is_small = tools.splits.is_some() && tools.has_merges && child < 6;
        let is_joined = is_small && has_chroma && node.allowed == Allowed::All;
        if is_joined {
            let is_intra =
                scene.references[0].is_empty() || child == 4 || self.coder.bit(models::ONLY_INTRA);
            node.allowed = if is_intra {
                Allowed::Intra
            } else {
                Allowed::Inter
            };
        }
        let quarter = |log: u32, part: usize| match part {
            0 => (log - 2, 0),
            1 => (log - 1, 1 << (log - 2)),
            _ => (log - 2, 3 << (log - 2)),
        };
        let [log_width, log_height] = logs;
        let part = |number: usize| match split {
            Split::Quad => {
                let size = 1 << (log_width - 1);
                let logs = logs.map(|log| log - 1);
                (logs, size * (number % 2), size * (number / 2))
            }
            Split::Line(true, false) => {
                let log = log_width - 1;
                ([log, log_height], number << log, 0)
            }
            Split::Line(false, false) => {
                let log = log_height - 1;
                ([log_width, log], 0, number << log)
            }
            Split::Line(true, true) => {
                let (log, start) = quarter(log_width, number);
                ([log, log_height], start, 0)
            }
            Split::Line(false, true) => {
                let (log, start) = quarter(log_height, number);
                ([log_width, log], 0, start)
            }
        };
        let order: &[usize] = match (split, node.is_reversed) {
            (Split::Quad, false) => &[0, 1, 2, 3],
            (Split::Quad, true) => &[1, 0, 3, 2],
            (Split::Line(true, false), true) => &[1, 0],
            (Split::Line(true, true), true) => &[2, 1, 0],
            (Split::Line(_, false), _) => &[0, 1],
            (Split::Line(_, true), _) => &[0, 1, 2],
        };
        for number in order {
            let (logs, more_x, more_y) = part(*number);
            let (x, y) = (x + more_x, y + more_y);
            if x < picture_width && y < picture_height {
                self.tree(Node { x, y, logs, ..node })?;
            }
        }
        if is_joined && node.allowed == Allowed::Intra {
            if is_over {
                return Err(Error::Invalid("a block goes over the edge of the picture"));
            }
            self.block(Node { x, y, logs, ..node }, Allowed::Intra, [false, true])?;
        }
        Ok(())
    }

    fn read_split(&mut self, node: &Node, is_over: bool) -> Result<Option<Split>> {
        let tools = self.scene.tools;
        let [log_width, log_height] = node.logs;
        let Some(splits) = &tools.splits else {
            let is_split = log_width > 2 && self.coder.split(is_over);
            return Ok(is_split.then_some(Split::Quad));
        };
        if log_width <= splits.least && log_height <= splits.least {
            return Ok(None);
        }
        let Node { x, y, .. } = *node;
        let (width, height) = self.scene.motion.picture;
        let has_shape = |long: u32, ratio: u32| {
            let least = splits.least + ratio;
            match ratio {
                0 | 1 => (least..=tools.tree_log).contains(&long),
                2 => (least..=splits.most_quarters).contains(&long),
                _ => false,
            }
        };
        let has_thirds = |log: u32, other: u32| {
            splits.thirds.contains(&log) && (log > other || (log == other && has_shape(log, 2)))
        };
        // In halves next to each other, above each other, and the same in three parts.
        let long = log_width.max(log_height);
        let ratio = log_width.abs_diff(log_height);
        let (along, other) = match ratio {
            0 => (has_shape(long, 1), has_shape(long, 1)),
            _ => {
                let short = log_width.min(log_height);
                let is_shape = has_shape((long - 1).max(short), ratio - 1);
                (is_shape, has_shape(long, ratio + 1))
            }
        };
        let (mut across, mut down) = match log_width >= log_height {
            true => (along, other),
            false => (other, along),
        };
        if log_width > log_height && matches!(ratio, 4 | 5) {
            // At the bottom of the picture, blocks can be longer.
            let half = 1 << (tools.tree_log - 1);
            across |= y >= height - height % half && x < width - width % half;
        }
        let mut thirds = [
            has_thirds(log_width, log_height),
            has_thirds(log_height, log_width),
        ];
        if is_over {
            thirds = [false; 2];
            if x + (1 << log_width) > width && y + (1 << log_height) <= height {
                down = !across;
            } else {
                across = !down;
            }
        }
        if node.allowed == Allowed::Inter {
            let area = log_width + log_height;
            across &= log_height != 2 || area != 5;
            down &= log_width != 2 || area != 5;
            thirds[0] &= log_height != 2 || area != 6;
            thirds[1] &= log_width != 2 || area != 6;
        }
        if is_over {
            return match (across, down) {
                (true, _) => Ok(Some(Split::Line(true, false))),
                (_, true) => Ok(Some(Split::Line(false, false))),
                _ => Err(Error::Invalid("a block goes over the edge of the picture")),
            };
        }
        if !(across || down || thirds != [false; 2]) {
            return Ok(None);
        }
        let model = match tools.has_start {
            true => self.split_model(node),
            false => 0,
        };
        if !self.coder.bit(models::HALVE + model) {
            return Ok(None);
        }
        let is_across = match (across || thirds[0], down || thirds[1]) {
            (true, true) => {
                let model = match tools.has_start {
                    true => (log_width + 2 - log_height) as usize,
                    false => 0,
                };
                self.coder.bit(models::HALVE_ACROSS + model)
            }
            (is_across, _) => is_across,
        };
        let (half, third) = match is_across {
            true => (across, thirds[0]),
            false => (down, thirds[1]),
        };
        let is_third = match (half, third) {
            (true, true) => self.coder.bit(models::HALVE_TWICE),
            (_, third) => third,
        };
        Ok(Some(Split::Line(is_across, is_third)))
    }

    /// By the size, and how many blocks around are smaller.
    fn split_model(&self, node: &Node) -> usize {
        const SIZES: [[u8; 6]; 6] = [
            [0, 4, 4, 0, 0, 0],
            [4, 4, 3, 3, 2, 2],
            [4, 3, 3, 2, 2, 1],
            [0, 3, 2, 2, 1, 1],
            [0, 2, 2, 1, 1, 0],
            [0, 2, 1, 1, 0, 0],
        ];
        let [log_width, log_height] = node.logs;
        let around = self.around(node.place());
        let width = around.width as isize;
        let others = [(0, -1, 0), (-1, 0, 1), (width, 0, 1)];
        let is_smaller = |&(x, y, side): &(isize, isize, usize)| {
            let unit = around.get(x, y);
            unit.is_some_and(|unit| u32::from(unit.logs[side]) < node.logs[side])
        };
        let count = others.iter().filter(|other| is_smaller(other)).count();
        3 * usize::from(SIZES[log_width as usize - 2][log_height as usize - 2]) + count.min(2)
    }

    /// Reads whether the parts go from right to left.
    fn read_order(&mut self, node: &mut Node, split: Split, is_over: bool) {
        let tools = self.scene.tools;
        let [width, height] = node.logs;
        let Some(sizes) = &tools.reversed else {
            return;
        };
        let can_be = match split {
            Split::Quad => true,
            Split::Line(is_across, _) => is_across && width > height,
        };
        let has_size = sizes.contains(&width) && sizes.contains(&height);
        if !can_be || is_over || !has_size {
            return;
        }
        let model = match tools.has_start {
            true => 2 * (width.max(height) as usize - 2) + usize::from(width != height),
            false => 0,
        };
        node.is_reversed = self.coder.bit(models::REVERSE + model);
    }

    fn block(&mut self, node: Node, allowed: Allowed, planes: [bool; 2]) -> Result<()> {
        let tools = self.scene.tools;
        let place = node.place();
        self.outlines.push(Outline { place, planes });
        let around = self.around(place);
        let (width, height) = (around.width as isize, around.height as isize);
        let near = [(0, -1), (-1, height - 1), (width, height - 1)];
        let near = near.map(|(x, y)| around.get(x, y).filter(|_| tools.has_start).copied());
        let count =
            |test: fn(&Unit) -> bool| near.iter().flatten().filter(|unit| test(unit)).count();
        let skipped = count(|unit| unit.is_skipped).min(1);
        let intra = count(|unit| unit.is_intra).min(2);
        let copies = count(|unit| unit.is_copy).min(1);
        let turned = count(|unit| unit.turn > 0).min(1);
        let mut unit = Unit {
            is_done: true,
            start: [place.x as u16 / 4, place.y as u16 / 4],
            logs: node.logs.map(|log| log as u8),
            tile: self.canvas.units[place.y / 4 * self.canvas.columns + place.x / 4].tile,
            ..UNIT
        };
        self.excess = [0; 3];
        if allowed != Allowed::Intra && self.coder.bit(models::SKIPS + skipped) {
            unit.is_skipped = true;
            let inter = self.read_merged(place, turned);
            self.predict_inter(place, &mut unit, inter);
            self.finish(node, planes, unit, &Residue::default());
            return Ok(());
        }
        unit.is_intra = match allowed {
            Allowed::All => self.coder.bit(models::KIND + intra),
            Allowed::Intra => true,
            Allowed::Inter => false,
        };
        let has_copies = match tools.copies {
            Some(most) => {
                let is_possible = match allowed {
                    Allowed::All => !unit.is_intra,
                    Allowed::Inter => false,
                    Allowed::Intra => planes[0],
                };
                is_possible && node.logs.iter().all(|log| *log <= most)
            }
            None => false,
        };
        #[cfg(test)]
        if has_copies {
            self.offer_copy(place);
        }
        if has_copies && self.coder.bit(models::COPY + copies) {
            unit.is_intra = false;
            unit.is_copy = true;
            let (x, y) = (self.coder.difference()?, self.coder.difference()?);
            unit.motion.vectors[0] = Vector { x, y };
            unit.refined = unit.motion.vectors;
            let residue = self.read_residue(node, &unit, planes, false)?;
            self.copy(place, planes, Vector { x, y })?;
            self.finish(node, planes, unit, &residue);
        } else if unit.is_intra {
            let chroma = self.read_mode(place, planes, &mut unit)?;
            let residue = self.read_residue(node, &unit, planes, false)?;
            if planes[0] {
                self.predict_intra(place, 0, unit.mode);
            }
            if planes[1] {
                self.predict_intra(place, 1, chroma);
            }
            self.finish(node, planes, unit, &residue);
        } else {
            let (inter, is_merged) = self.read_inter(place, turned)?;
            let residue = self.read_residue(node, &unit, planes, is_merged)?;
            self.predict_inter(place, &mut unit, inter);
            self.finish(node, planes, unit, &residue);
        }
        Ok(())
    }

    /// Makes sure that random streams only copy what is there.
    #[cfg(test)]
    fn offer_copy(&mut self, place: Place) {
        let (units, columns) = (&self.canvas.units, self.canvas.columns);
        let tile = units[place.y / 4 * columns + place.x / 4].tile;
        let is_possible = |x: i16, y: i16| {
            let left = place.x.checked_add_signed(x.into());
            let top = place.y.checked_add_signed(y.into());
            let (Some(left), Some(top)) = (left, top) else {
                return false;
            };
            let (right, bottom) = (left + place.width - 1, top + place.height - 1);
            let mut rows = top / 4..=bottom / 4;
            right / 4 < columns
                && rows.all(|y| {
                    (left / 4..=right / 4).all(|x| {
                        let unit = units.get(y * columns + x);
                        unit.is_some_and(|unit| unit.is_done && unit.tile == tile)
                    })
                })
        };
        if let Some(writer) = &mut self.coder.writer {
            writer.offer_copy(is_possible);
        }
    }

    /// Reads a block that takes the motion of others, and maybe changes it.
    fn read_merged(&mut self, place: Place, turned: usize) -> Inter {
        let (scene, tools) = (self.scene, self.scene.tools);
        let rules = &scene.candidates;
        let mut inter = Inter {
            motion: NO_MOTION,
            model: None,
            is_searched: false,
        };
        if !tools.has_merges {
            for list in 0..1 + usize::from(rules.has_both) {
                inter.motion.vectors[list] = self.read_simple(place, list);
                inter.motion.sources[list] = 0;
            }
            return inter;
        }
        if tools.has_steps && self.coder.bit(models::STEP) {
            let has_groups = scene.has_groups && place.width * place.height > 32;
            let coder = &mut self.coder;
            let group = match has_groups {
                true => coder.count_up_to(models::STEP_GROUP..models::STEP_GROUP + 2, 2),
                false => 0,
            };
            let base = coder.count_up_to(models::STEP_NUMBER..models::STEP_NUMBER + 3, 3);
            let length = coder.count_up_to(models::STEP_LENGTH..models::STEP_LENGTH + 7, 7);
            let side = [0, 1].map(|i| usize::from(coder.bit(models::STEP_SIDE + i)));
            let number = group << 7 | base << 5 | length << 2 | side[0] << 1 | side[1];
            let around = self.around(place);
            inter.motion = around.with_step(rules, &self.recent, number);
        } else if tools.has_turns
            && place.width.min(place.height) >= 8
            && self.coder.bit(models::TURN + turned)
        {
            let range = models::TURN_NUMBER..models::TURN_NUMBER + 5;
            let number = self.coder.count_up_to(range, 4);
            inter.model = Some(self.around(place).merge_models(rules)[number]);
        } else {
            // The smallest blocks have only four, but the stream could name six.
            #[cfg(test)]
            if let Some(writer) = &mut self.coder.writer
                && place.width * place.height <= 32
            {
                writer.offer_small_number();
            }
            let range = models::MERGE_NUMBER..models::MERGE_NUMBER + 5;
            let number = self.coder.count_up_to(range, 5);
            inter.motion = self.around(place).merge(rules, &self.recent, false)[number];
            inter.is_searched = tools.has_search;
        }
        inter
    }

    /// Reads which of four candidates is used.
    fn read_simple(&mut self, place: Place, list: usize) -> Vector {
        let number = self.coder.candidate();
        let around = self.around(place);
        match around.simple(list).get(number) {
            Some(vector) => *vector,
            None => {
                let at = around.y * around.columns + around.x;
                self.scene.references[list][0].motions[at].vectors[0]
            }
        }
    }

    /// Makes two vectors from the one that the next picture has at the same place.
    fn direct(&self, place: Place) -> Motion {
        let [earlier, later] = self.scene.references.map(|list| &list[0]);
        let around = self.around(place);
        let at = (around.y + around.height - 1) * around.columns + around.x + around.width - 1;
        let vector = later.motions[at].vectors[0];
        let whole = later.time - later.first_time;
        let time = self.scene.candidates.time;
        let vectors = [time - earlier.time, time - later.time].map(|distance| {
            let product = |value: i16| i32::from(value).wrapping_mul(distance);
            vector.map(|value| product(value).checked_div(whole).unwrap_or(0) as i16)
        });
        Motion {
            vectors,
            sources: [0; 2],
        }
    }

    /// Returns also whether the motion comes from other blocks.
    fn read_inter(&mut self, place: Place, turned: usize) -> Result<(Inter, bool)> {
        let (scene, tools) = (self.scene, self.scene.tools);
        let rules = &scene.candidates;
        let has_both = rules.has_both;
        let mut inter = Inter {
            motion: NO_MOTION,
            model: None,
            is_searched: false,
        };
        let precision = match tools.has_precisions {
            true => {
                let range = models::PRECISION..models::PRECISION + 4;
                self.coder.count_up_to(range, 4)
            }
            false => 0,
        };
        #[cfg(test)]
        if !tools.has_merges && has_both {
            // The next picture can have vectors of copies, but no time to scale them with. xevd
            // takes the time of an older picture then.
            let later = &scene.references[1][0];
            let writer = self.coder.writer.as_mut();
            if let Some(writer) = writer.filter(|_| later.first_time == later.time) {
                writer.refuse();
            }
        }
        if tools.has_merges {
            if precision == 0 && self.coder.bit(models::MERGE) {
                return Ok((self.read_merged(place, turned), true));
            }
        } else if has_both && self.coder.bit(models::DIRECT) {
            inter.motion = self.direct(place);
            return Ok((inter, false));
        }
        let mut used = [true, false];
        if has_both {
            let can_mix = !tools.has_merges || place.width + place.height > 12;
            used = match can_mix && !self.coder.bit(models::DIRECTION) {
                true => [true; 2],
                false => {
                    let is_second = self.coder.bit(models::DIRECTION + 1);
                    [!is_second, is_second]
                }
            };
        }
        let lists = (0..2).filter(|&list| used[list]);
        let counts = scene.references.map(<[_]>::len);
        let add = |a: Vector, b: Vector| Vector {
            x: a.x.wrapping_add(b.x),
            y: a.y.wrapping_add(b.y),
        };
        let can_turn = tools.has_turns && precision == 0 && place.width.min(place.height) >= 16;
        if can_turn && self.coder.bit(models::TURN + turned) {
            let mut model = Model {
                corners: [[Vector::default(); 3]; 2],
                sources: [NOTHING; 2],
                has_third: self.coder.bit(models::TURN_THIRD),
            };
            for list in lists {
                let source = self.coder.reference(counts[list]) as i8;
                let number = usize::from(self.coder.bit(models::TURN_START));
                let is_same = self.coder.bit(models::TURN_ZERO + list);
                let count = 2 + usize::from(model.has_third);
                let mut changes = [Vector::default(); 3];
                for change in changes[..count].iter_mut().filter(|_| !is_same) {
                    change.x = self.coder.difference()?;
                    change.y = self.coder.difference()?;
                }
                let around = self.around(place);
                let models = around.starting_models(tools.tree_log, list, source, model.has_third);
                let start = models[number];
                let first = add(start[0], changes[0]);
                let other = |i: usize| add(add(start[i], changes[0]), changes[i]);
                let third = if model.has_third {
                    other(2)
                } else {
                    Vector::default()
                };
                model.corners[list] = [first, other(1), third];
                model.sources[list] = source;
            }
            inter.model = Some(model);
            return Ok((inter, false));
        }
        // Which list takes its vector as it is found, if the pictures are found too.
        let found = match tools.has_merges && used == [true; 2] {
            true if !self.coder.bit(models::BOTH) => {
                Some(usize::from(!self.coder.bit(models::BOTH + 1)))
            }
            _ => None,
        };
        for list in lists {
            if !tools.has_merges {
                inter.motion.sources[list] = self.coder.reference(counts[list]) as i8;
                let start = self.read_simple(place, list);
                let (x, y) = (self.coder.difference()?, self.coder.difference()?);
                inter.motion.vectors[list] = add(start, Vector { x, y });
                continue;
            }
            let source = match found {
                None => self.coder.reference(counts[list]) as i8,
                Some(_) => {
                    let around = self.around(place);
                    around.source(rules, &self.recent, list, precision)
                }
            };
            let mut change = Vector::default();
            if found != Some(list) {
                change.x = self.coder.difference()?;
                change.y = self.coder.difference()?;
            }
            let around = self.around(place);
            let start = around.start(rules, &self.recent, list, precision, source);
            inter.motion.sources[list] = source;
            inter.motion.vectors[list] = add(start, change.map(|value| value << precision));
        }
        Ok((inter, false))
    }

    /// Reads how an intra block is predicted, and returns that for chroma.
    fn read_mode(&mut self, place: Place, planes: [bool; 2], unit: &mut Unit) -> Result<u8> {
        let tools = self.scene.tools;
        let has_chroma = planes[1] && self.canvas.picture.planes.len() > 1;
        let around = self.around(place);
        if !planes[0] {
            let (x, y) = (around.width as isize / 2, around.height as isize / 2);
            let middle = around.get(x, y).filter(|unit| unit.is_intra);
            unit.mode = middle.map_or(intra::MEAN, |unit| unit.mode);
        } else if tools.has_directions {
            let places = [(-1, 0), (0, -1), (around.width as isize, 0)];
            let [left, top, right] = places.map(|(x, y)| {
                let unit = around.get(x, y).filter(|unit| unit.is_intra);
                unit.map(|unit| unit.mode)
            });
            let order = intra::order(left, top, right);
            let coder = &mut self.coder;
            let number = if coder.bit(models::LIKELY) {
                usize::from(coder.bit(models::LIKELY_NUMBER))
            } else if coder.even_bit() {
                2 + coder.even_bits(3) as usize
            } else {
                // Some have one bit more.
                match coder.even_bits(4) as usize {
                    number @ 0..9 => 10 + number,
                    number => 10 + 2 * number - 9 + usize::from(coder.even_bit()),
                }
            };
            unit.mode = order[number];
        } else {
            let [left, top] = [(-1, 0), (0, -1)].map(|(x, y)| {
                let unit = around.get(x, y).filter(|unit| unit.is_intra);
                unit.map_or(0, |unit| usize::from(unit.mode) + 1)
            });
            let symbol = self.coder.count(models::MODE, 4)? as u8;
            let symbols = &baseline::SYMBOLS[left][top];
            unit.mode = symbols
                .iter()
                .position(|other| *other == symbol)
                .unwrap_or(0) as u8;
        }
        if !tools.has_directions || !has_chroma || self.coder.bit(models::CHROMA_MODE) {
            return Ok(unit.mode);
        }
        const CHROMA: [u8; 4] = [intra::BOTH, intra::MEAN, intra::ACROSS, intra::DOWN];
        let mut others = CHROMA.into_iter().filter(|mode| *mode != unit.mode);
        let most = others.clone().count() - 1;
        let number = self.coder.count_even_bits(most)?;
        Ok(others.nth(number).unwrap_or(intra::MEAN))
    }

    /// Reads the coefficients of a block. Blocks with the motion of others say nothing if they
    /// have none, because they would be skipped.
    fn read_residue(
        &mut self,
        node: Node,
        unit: &Unit,
        planes: [bool; 2],
        is_merged: bool,
    ) -> Result<Residue> {
        let (scene, tools) = (self.scene, self.scene.tools);
        let mut residue = Residue::default();
        let logs = node.logs.map(|log| log.min(TRANSFORM_LOG));
        let parts = [node.logs[0] - logs[0], node.logs[1] - logs[1]].map(|log| 1usize << log);
        let is_split = parts != [1; 2];
        let has_chroma = planes[1] && self.canvas.picture.planes.len() > 1;
        let has_any_bit = !unit.is_intra && planes == [true; 2];
        for (row, column) in (0..parts[1]).flat_map(|y| (0..parts[0]).map(move |x| (y, x))) {
            let part = 2 * row + column;
            if has_any_bit && !is_merged && part == 0 && !self.coder.bit(models::ANY) {
                return Ok(residue);
            }
            let mut coded = [false; 3];
            if has_chroma {
                coded[1] = self.coder.bit(models::CODED + 1);
                coded[2] = self.coder.bit(models::CODED + 2);
            }
            let is_known = has_any_bit && coded == [false; 3] && !is_split;
            coded[0] = planes[0] && (is_known || self.coder.bit(models::CODED));
            let has_any = coded != [false; 3];
            let can_change = match self.change {
                Change::Never => false,
                Change::Always => has_any,
                Change::Later => has_any && !self.is_changed,
                Change::Now => !self.is_changed,
            };
            if scene.change_area.is_some() && can_change {
                let change = self.coder.count_evenly(models::QUANTIZER, 51)? as i32;
                let is_less = change != 0 && self.coder.even_bit();
                let change = if is_less { -change } else { change };
                self.quantizer = (self.quantizer + change + 52) % 52;
                self.is_changed = true;
            }
            if tools.has_sides && coded[0] && unit.is_intra && node.logs.iter().all(|log| *log <= 5)
            {
                residue.sides = self
                    .coder
                    .even_bit()
                    .then(|| [0; 2].map(|_| self.coder.bit(models::SIDES)));
            }
            if tools.has_sides && has_any && !unit.is_intra && !unit.is_copy && !is_split {
                residue.partial = self.read_partial(node.logs);
            }
            let logs = residue.part_logs(logs);
            for (plane, _) in coded.iter().enumerate().filter(|(_, coded)| **coded) {
                let shift = u32::from(plane > 0);
                let shape = Shape {
                    logs: (logs[0] - shift, logs[1] - shift),
                    is_chroma: plane > 0,
                    has_start: tools.has_start,
                };
                let number = 4 * plane + part;
                let block = &mut self.blocks[number];
                self.used[number] = match tools.has_levels {
                    true => read_levels(&mut self.coder, block, shape)?,
                    false => read_runs(&mut self.coder, block, shape)?,
                };
                residue.coded[plane][part] = true;
            }
        }
        Ok(residue)
    }

    /// Reads if only a part of the block has coefficients, and which one.
    fn read_partial(&mut self, logs: [u32; 2]) -> Option<Partial> {
        let has_start = self.scene.tools.has_start;
        let [log_width, log_height] = logs;
        let (halves, quarters) = (logs.map(|log| log >= 3), logs.map(|log| log >= 4));
        if halves == [false; 2] {
            return None;
        }
        let model = usize::from(has_start && log_width + log_height < 8);
        if !self.coder.bit(models::PARTIAL + model) {
            return None;
        }
        let is_quarter = quarters != [false; 2] && self.coder.bit(models::PARTIAL_QUARTER);
        let has_rows = match if is_quarter { quarters } else { halves } {
            [true, true] => {
                let model = match log_width.cmp(&log_height) {
                    _ if !has_start => 0,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Less => 1,
                    std::cmp::Ordering::Greater => 2,
                };
                self.coder.bit(models::PARTIAL_ROWS + model)
            }
            [_, has_rows] => has_rows,
        };
        Some(Partial {
            has_rows,
            is_quarter,
            is_end: self.coder.bit(models::PARTIAL_END),
        })
    }

    /// Adds the differences to the prediction, filters the block and stores what is known.
    fn finish(&mut self, node: Node, planes: [bool; 2], mut unit: Unit, residue: &Residue) {
        unit.quantizer = self.quantizer as u8;
        unit.is_partial = residue.partial.is_some();
        let place = node.place();
        let has_luma = residue.coded[0] != [false; 4];
        self.add(node, residue);
        if planes[0]
            && !unit.is_copy
            && (has_luma || unit.is_intra)
            && self.scene.tools.has_noise_filter
        {
            self.reduce_noise(place, unit.is_intra);
        }
        let (left, columns) = (place.x / 4, self.canvas.columns);
        let rows = self
            .canvas
            .units
            .chunks_exact_mut(columns)
            .skip(place.y / 4);
        let rows = rows.take(place.height / 4).enumerate();
        if !planes[0] {
            return;
        }
        let logs = residue.part_logs(node.logs).map(|log| 1usize << log >> 2);
        let [start_x, start_y] = residue.part_start(node.logs).map(|start| start / 4);
        for (y, row) in rows {
            for (x, target) in row[left..][..place.width / 4].iter_mut().enumerate() {
                let (motion, refined) = (target.motion, target.refined);
                *target = unit;
                if !unit.is_intra && !unit.is_copy {
                    // These were stored with the prediction.
                    (target.motion, target.refined) = (motion, refined);
                }
                let is_inside = (start_x..start_x + logs[0]).contains(&x)
                    && (start_y..start_y + logs[1]).contains(&y);
                // xevd takes the first part of a large block for all of it.
                target.is_coded = is_inside && residue.coded[0][0];
            }
        }
    }

    fn add(&mut self, node: Node, residue: &Residue) {
        let (scene, tools) = (self.scene, self.scene.tools);
        let bits = scene.motion.bits;
        let whole = node.logs.map(|log| log.min(TRANSFORM_LOG));
        let logs = residue.part_logs(whole);
        let start = residue.part_start(node.logs);
        for plane in 0..3 {
            let quantizer = match plane {
                0 => self.quantizer,
                _ => scene.chroma[plane - 1][self.quantizer as usize],
            };
            let quantizer = quantizer + 6 * (bits as i32 - 8);
            let last = if tools.has_rounding { 72 } else { 71 };
            let scale = [40, 45, 51, 57, 64, last][quantizer as usize % 6] << (quantizer / 6);
            let shift = u32::from(plane > 0);
            let kind = match (plane, residue.sides, &residue.partial) {
                (0, Some(sides), _) => Kind::Sides(sides),
                (0, None, Some(partial)) if node.logs.iter().all(|log| *log <= 5) => {
                    // The differences are smaller next to the rest of the block.
                    let is_start = !partial.is_end;
                    Kind::Sides([!partial.has_rows && is_start, partial.has_rows && is_start])
                }
                _ if tools.has_rounding => Kind::Rounded,
                _ => Kind::Plain,
            };
            for part in (0..4).filter(|part| residue.coded[plane][*part]) {
                let number = 4 * plane + part;
                let size = logs.map(|log| 1usize << (log - shift));
                let block = &mut self.blocks[number];
                let sizes = (logs[0] - shift, logs[1] - shift);
                transform::inverse(block, sizes, self.used[number], scale, bits, kind);
                let x = (node.x + start[0] + 64 * (part % 2)) >> shift;
                let y = (node.y + start[1] + 64 * (part / 2)) >> shift;
                let excess = i32::from(self.excess[plane]);
                let plane = &mut self.canvas.picture.planes[plane];
                let rows = plane.samples.chunks_exact_mut(plane.width).skip(y);
                for (row, differences) in rows.zip(block.chunks_exact(size[0])).take(size[1]) {
                    for (sample, difference) in row[x..].iter_mut().zip(differences) {
                        let sum = i32::from(sample.to_word()) + excess + i32::from(*difference);
                        *sample = S::from_word(sum.clamp(0, (1 << bits) - 1) as u16);
                    }
                }
                block[..size[0] * size[1]].fill(0);
            }
        }
    }

    /// Filters the luma of a block to remove noise.
    fn reduce_noise(&mut self, place: Place, is_intra: bool) {
        let scene = self.scene;
        let Place {
            x,
            y,
            width,
            height,
        } = place;
        let Some(quantizer) = noise::strength(width, height, is_intra, scene.quantizer) else {
            return;
        };
        let is_separate = is_intra && scene.is_separate;
        let mut samples = [0; noise::MOST];
        let stride = width + 2;
        let around = self.around(place);
        let plane = &self.canvas.picture.planes[0];
        let has = |x: isize, y: isize, is_separate: bool| {
            let unit = around.get(x.div_euclid(4), y.div_euclid(4));
            unit.is_some_and(|unit| !is_separate || unit.is_intra)
        };
        let (right, bottom) = (width as isize, height as isize);
        for (row, target) in samples
            .chunks_exact_mut(stride)
            .take(height + 2)
            .enumerate()
        {
            let row = row as isize - 1;
            for (column, target) in target.iter_mut().enumerate() {
                let column = column as isize - 1;
                let inside = (column.clamp(0, right - 1), row.clamp(0, bottom - 1));
                let is_corner = inside.0 != column && inside.1 != row;
                let is_used = match (column, row) {
                    place if place == inside => true,
                    _ if is_corner => has(column, row, false),
                    (_, row) if row == bottom => false,
                    _ => has(column, row, is_separate),
                };
                let (column, row) = if is_used { (column, row) } else { inside };
                let at = (y as isize + row) as usize * plane.width;
                *target = plane.samples[at + (x as isize + column) as usize].to_word();
            }
        }
        noise::reduce(
            &mut samples[..stride * (height + 2)],
            stride,
            quantizer,
            scene.motion.bits,
        );
        let plane = &mut self.canvas.picture.planes[0];
        let rows = plane.samples.chunks_exact_mut(plane.width).skip(y);
        for (row, source) in rows.zip(samples.chunks_exact(stride).skip(1)).take(height) {
            for (sample, source) in row[x..][..width].iter_mut().zip(&source[1..]) {
                *sample = S::from_word(*source);
            }
        }
    }

    /// Copies a block from the same picture.
    fn copy(&mut self, place: Place, planes: [bool; 2], vector: Vector) -> Result<()> {
        let (width, height) = self.scene.motion.picture;
        let start = |at: usize, step: i16, size: usize, end: usize| {
            let start = at.checked_add_signed(step.into());
            start.filter(|start| start + size <= end)
        };
        let x = start(place.x, vector.x, place.width, width);
        let y = start(place.y, vector.y, place.height, height);
        let (Some(_), Some(_)) = (x, y) else {
            return Err(Error::Invalid("a copy from outside of the picture"));
        };
        for (number, plane) in self.canvas.picture.planes.iter_mut().enumerate() {
            let shift = usize::from(number > 0);
            if !planes[shift] {
                continue;
            }
            let (width, height) = (place.width >> shift, place.height >> shift);
            let target = &mut self.predictions[0][number];
            let x = (place.x >> shift).wrapping_add_signed(isize::from(vector.x) >> shift);
            let y = (place.y >> shift).wrapping_add_signed(isize::from(vector.y) >> shift);
            let rows = plane.samples.chunks_exact(plane.width).skip(y);
            for (target, row) in target.chunks_exact_mut(width).zip(rows).take(height) {
                for (target, sample) in target.iter_mut().zip(&row[x..]) {
                    *target = sample.to_word();
                }
            }
            put(plane, target, place, shift);
        }
        Ok(())
    }

    /// Predicts luma, or both planes with chroma.
    fn predict_intra(&mut self, place: Place, shift: usize, mode: u8) {
        let scene = self.scene;
        let has_directions = scene.tools.has_directions;
        let is_separate = scene.is_separate;
        let around = Around {
            units: &self.canvas.units,
            columns: self.canvas.columns,
            rows: self.canvas.units.len() / self.canvas.columns,
            x: place.x / 4,
            y: place.y / 4,
            width: place.width / 4,
            height: place.height / 4,
        };
        let [left, right] = around.sides();
        let sides = Sides { left, right };
        let has = |x: isize, y: isize| {
            let unit = around.get(x, y);
            unit.is_some_and(|unit| !is_separate || unit.is_intra)
        };
        let bits = scene.motion.bits;
        let gray = 1 << (bits - 1);
        let planes = self.canvas.picture.planes.iter_mut().enumerate();
        for (number, plane) in planes.filter(|(number, _)| usize::from(*number > 0) == shift) {
            let (x, y) = (place.x >> shift, place.y >> shift);
            let (width, height) = (place.width >> shift, place.height >> shift);
            let size = 4 >> shift;
            let get = |x: usize, y: usize| plane.samples[y * plane.width + x].to_word();
            let edges = &mut *self.edges;
            let corner = match has(-1, -1) {
                true => get(x - 1, y - 1),
                false => gray,
            };
            let count = (width + height) / size;
            edges.top[0] = corner;
            for i in 0..count {
                let is_known = has(i as isize, -1);
                for at in i * size..(i + 1) * size {
                    edges.top[1 + at] = match is_known {
                        true => get(x + at, y - 1),
                        false if has_directions => edges.top[at],
                        false => gray,
                    };
                }
            }
            if has_directions && !has(-1, -1) {
                edges.top[0] = edges.top[1];
            }
            edges.left[0] = edges.top[0];
            edges.right[0] = edges.top[1 + width];
            for (target, column, at_x) in [
                (&mut edges.left, -1, x.wrapping_sub(1)),
                (&mut edges.right, around.width as isize, x + width),
            ] {
                for i in 0..count {
                    let is_known = has(column, i as isize);
                    for at in i * size..(i + 1) * size {
                        target[1 + at] = match is_known {
                            true => get(at_x, y + at),
                            false if has_directions => target[at],
                            false => gray,
                        };
                    }
                }
            }
            let target = &mut self.predictions[0][number];
            match has_directions {
                true => intra::predict(mode, edges, sides, (width, height), bits, target),
                false => {
                    predict_simple(mode, edges, (width, height), target);
                    // The mean of a narrow block is divided by too little.
                    let most = (1 << bits) - 1;
                    self.excess[number] = target[0].saturating_sub(most);
                    if target[0] > most {
                        target[..width * height].fill(most);
                    }
                }
            }
            put(plane, target, place, shift);
        }
    }

    fn predict_inter(&mut self, place: Place, unit: &mut Unit, mut inter: Inter) {
        let scene = self.scene;
        let (left, top, columns) = (place.x / 4, place.y / 4, self.canvas.columns);
        let units = &mut self.canvas.units;
        if let Some(model) = &inter.model {
            inter.motion.sources = model.sources;
            unit.turn = 1 + u8::from(model.has_third);
        }
        let motion = inter.motion;
        for row in units[top * columns..]
            .chunks_mut(columns)
            .take(place.height / 4)
        {
            for unit in &mut row[left..][..place.width / 4] {
                (unit.motion, unit.refined) = (motion, motion.vectors);
            }
        }
        let mut sources = motion.sources;
        let reference = |list: usize, sources: [i8; 2]| {
            let source = usize::try_from(sources[list]).ok()?;
            Some(&scene.references[list][source])
        };
        let mut last = motion;
        if let Some(model) = &inter.model {
            let corners = [0, 1].map(|list| {
                let is_used = sources[list] != NOTHING;
                is_used.then_some((&model.corners[list], model.has_third))
            });
            motion::turned_vectors(corners, place, |list, x, y, vector| {
                let unit = &mut units[(top + y) * columns + left + x];
                unit.motion.vectors[list] = vector;
                unit.refined[list] = vector;
            });
            let turns = [0, 1].map(|list| {
                let reference = reference(list, sources)?;
                let turn = Turn::new(&model.corners[list], model.has_third, place);
                Some((&*reference.picture, turn))
            });
            for (vector, turn) in last.vectors.iter_mut().zip(&turns) {
                if let Some((_, turn)) = turn {
                    let middle = turn.at(place.width as i32 / 2, place.height as i32 / 2);
                    let [x, y] =
                        middle.map(|value| motion::round(value, 7).clamp(-0x8000, 0x7FFF) as i16);
                    *vector = Vector { x, y };
                }
            }
            motion::predict_turned(
                &mut self.predictions,
                &mut self.room,
                turns,
                place,
                &scene.motion,
            );
        } else {
            let both = [reference(0, sources), reference(1, sources)];
            let mut is_searched = inter.is_searched && place.width.min(place.height) >= 8;
            if let [Some(first), Some(second)] = both {
                let limits = motion
                    .vectors
                    .map(|vector| motion::limit(place, vector, scene.motion.picture));
                // Two that are the same but for what the limits cut off are not mixed.
                if first.time == second.time && limits[0] == limits[1] {
                    sources[1] = NOTHING;
                }
                let time = scene.candidates.time;
                is_searched &= first.time != time && time - first.time == second.time - time;
            } else {
                is_searched = false;
            }
            if let (true, [Some(first), Some(second)]) = (is_searched, both) {
                motion::predict_refined(
                    &mut self.predictions,
                    &mut self.room,
                    [&first.picture, &second.picture],
                    place,
                    motion.vectors,
                    &scene.motion,
                    |part, vectors| {
                        let rows = units[part.y / 4 * columns..].chunks_mut(columns);
                        for row in rows.take(part.height / 4) {
                            for unit in &mut row[part.x / 4..][..part.width / 4] {
                                unit.refined = vectors;
                            }
                        }
                    },
                );
                last.vectors = units[top * columns + left].refined;
            } else {
                for list in 0..2 {
                    if let Some(reference) = reference(list, sources) {
                        motion::predict(
                            &mut self.predictions[list],
                            &mut self.room,
                            &reference.picture,
                            place,
                            motion.vectors[list],
                            &scene.motion,
                        );
                    }
                }
            }
        }
        if scene.candidates.has_recent {
            self.recent.push(last);
        }
        let [first, second] = &mut self.predictions;
        for (number, plane) in self.canvas.picture.planes.iter_mut().enumerate() {
            let shift = usize::from(number > 0);
            let count = (place.width >> shift) * (place.height >> shift);
            let prediction = match sources {
                [_, NOTHING] => &first[number],
                [NOTHING, _] => &second[number],
                _ => {
                    join(&mut first[number][..count], &second[number][..count]);
                    &first[number]
                }
            };
            put(plane, prediction, place, shift);
        }
    }
}

/// Stores a predicted block.
fn put<S: Sample>(plane: &mut Plane<S>, source: &[u16], place: Place, shift: usize) {
    let (width, height) = (place.width >> shift, place.height >> shift);
    let rows = plane
        .samples
        .chunks_exact_mut(plane.width)
        .skip(place.y >> shift);
    for (row, source) in rows.zip(source.chunks_exact(width)).take(height) {
        for (sample, source) in row[place.x >> shift..].iter_mut().zip(source) {
            *sample = S::from_word(*source);
        }
    }
}

/// Predicts a block in one of the five ways of the Baseline profile.
fn predict_simple(mode: u8, edges: &Edges, (width, height): (usize, usize), target: &mut [u16]) {
    let (top, left) = (&edges.top, &edges.left);
    let sum = |samples: &[u16]| samples.iter().map(|sample| u32::from(*sample)).sum::<u32>();
    let mean =
        (sum(&top[1..=width]) + sum(&left[1..=height]) + width as u32) >> (width.ilog2() + 1);
    for (y, row) in target.chunks_exact_mut(width).take(height).enumerate() {
        for (x, sample) in row.iter_mut().enumerate() {
            *sample = match mode {
                0 => mean as u16,
                1 => left[1 + y],
                2 => top[1 + x],
                3 if x >= y => top[x - y],
                3 => left[y - x],
                _ => (top[x + y + 2] + left[x + y + 2]) >> 1,
            };
        }
    }
}

impl Node {
    fn place(&self) -> Place {
        Place {
            x: self.x,
            y: self.y,
            width: 1 << self.logs[0],
            height: 1 << self.logs[1],
        }
    }
}

impl Residue {
    /// The size of the part with coefficients.
    fn part_logs(&self, logs: [u32; 2]) -> [u32; 2] {
        let Some(partial) = &self.partial else {
            return logs;
        };
        let less = 1 + u32::from(partial.is_quarter);
        match partial.has_rows {
            true => [logs[0], logs[1] - less],
            false => [logs[0] - less, logs[1]],
        }
    }

    /// Where it starts.
    fn part_start(&self, logs: [u32; 2]) -> [usize; 2] {
        let sizes = self.part_logs(logs);
        match &self.partial {
            Some(partial) if partial.is_end => [0, 1].map(|i| (1 << logs[i]) - (1 << sizes[i])),
            _ => [0; 2],
        }
    }
}
