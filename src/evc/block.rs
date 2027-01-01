//! The blocks of a picture: what the stream says about them, and their samples.

use std::sync::Arc;

use super::arithmetic::{self as models, Arithmetic};
use super::intra::{self, Edges};
use super::main::block::Motion;
use super::motion::{self, Place, Prediction, Room};
use super::transform::{self, Block};
use crate::avs2::motion::{NOTHING, Vector};
use crate::error::{Error, Result};
use crate::picture::{Picture, Plane, Sample};

/// Flags for the edges that are filtered.
pub const LEFT_EDGE: u8 = 1;
pub const TOP_EDGE: u8 = 2;

/// The largest block.
pub const TREE_SIZE: usize = 64;

/// What is known about 4x4 samples.
#[derive(Debug, Clone, Copy)]
pub struct Unit {
    pub vectors: [Vector; 2],
    /// Which pictures of both lists it uses, or [`NOTHING`].
    pub sources: [i8; 2],
    pub is_done: bool,
    pub is_intra: bool,
    /// Whether luma has coefficients.
    pub is_coded: bool,
    /// How intra blocks are predicted, plus one.
    pub mode: u8,
    pub quantizer: u8,
    pub edges: u8,
}

pub const UNIT: Unit = Unit {
    vectors: [Vector { x: 0, y: 0 }; 2],
    sources: [NOTHING; 2],
    is_done: false,
    is_intra: false,
    is_coded: false,
    mode: 0,
    quantizer: 0,
    edges: 0,
};

/// A picture that others can be predicted from.
#[derive(Debug)]
pub struct Reference<S> {
    pub picture: Arc<Picture<S>>,
    /// The vectors for the first list, one for each 4x4 samples.
    pub vectors: Vec<Vector>,
    /// When the picture is shown, and the first one of its own first list.
    pub time: i32,
    pub first_time: i32,
    /// The same for both lists in the Main profile, and the times of all pictures in the first.
    pub motions: Vec<Motion>,
    pub times: Vec<i32>,
}

/// What all blocks of a picture have in common.
pub struct Scene<'a, S> {
    /// For each list. P pictures have only one, and intra pictures have none.
    pub references: [&'a [Arc<Reference<S>>]; 2],
    pub time: i32,
    pub size: (usize, usize),
    pub bits: u32,
    /// Whether intra blocks use only the samples of other intra blocks.
    pub is_separate: bool,
    /// Whether blocks can change the quantizer.
    pub has_changes: bool,
    /// The quantizers of Cb and Cr by that of luma.
    pub chroma: [&'a [i32]; 2],
}

/// The picture that is decoded.
pub struct Canvas<S> {
    pub picture: Picture<S>,
    pub units: Vec<Unit>,
    /// How many units are in a row.
    pub columns: usize,
}

impl<S: Sample> Canvas<S> {
    pub fn new(picture: Picture<S>) -> Canvas<S> {
        let Plane { width, height, .. } = picture.planes[0];
        Canvas {
            picture,
            units: vec![UNIT; width / 4 * (height / 4)],
            columns: width / 4,
        }
    }
}

impl<S: Sample> Canvas<S> {
    /// Takes the samples of blocks that are missing from another picture.
    pub fn replace(&mut self, place: Place, source: &Picture<S>) {
        let planes = self.picture.planes.iter_mut().zip(&source.planes);
        for (number, (plane, source)) in planes.enumerate() {
            let shift = usize::from(number > 0);
            let (x, y) = (place.x >> shift, place.y >> shift);
            let end = (x + (place.size >> shift)).min(plane.width);
            let rows = plane.samples.chunks_mut(plane.width);
            let rows = rows.zip(source.samples.chunks(plane.width));
            for (row, source) in rows.skip(y).take(place.size >> shift) {
                row[x..end].copy_from_slice(&source[x..end]);
            }
        }
    }
}

pub struct Decoder<'a, S> {
    pub scene: &'a Scene<'a, S>,
    pub canvas: &'a mut Canvas<S>,
    pub coder: Arithmetic<'a>,
    /// The quantizer of the last block.
    pub quantizer: i32,
    /// The coefficients of each plane.
    blocks: Box<[Block; 3]>,
    /// How many columns and rows of them are used.
    used: [(usize, usize); 3],
    predictions: Box<[Prediction; 2]>,
    room: Box<Room>,
}

impl<'a, S: Sample> Decoder<'a, S> {
    pub fn new(
        scene: &'a Scene<'a, S>,
        canvas: &'a mut Canvas<S>,
        coder: Arithmetic<'a>,
        quantizer: i32,
    ) -> Decoder<'a, S> {
        Decoder {
            scene,
            canvas,
            coder,
            quantizer,
            blocks: Box::new([[0; 64 * 64]; 3]),
            used: [(0, 0); 3],
            predictions: Box::new([[0; 64 * 64]; 2]),
            room: Box::new([0; (64 + 5) * (64 + 5)]),
        }
    }

    /// Decodes a block that can be split.
    pub fn tree(&mut self, x: usize, y: usize, size: usize) -> Result<()> {
        let (width, height) = self.scene.size;
        let is_over = x + size > width || y + size > height;
        if size > 4 && self.coder.split(is_over) {
            let half = size / 2;
            for (x, y) in [(x, y), (x + half, y), (x, y + half), (x + half, y + half)] {
                if x < width && y < height {
                    self.tree(x, y, half)?;
                }
            }
            return Ok(());
        }
        if is_over {
            return Err(Error::Invalid("a block goes over the edge of the picture"));
        }
        self.coder.check()?;
        self.block(Place { x, y, size })
    }

    fn unit(&self, x: usize, y: usize) -> &Unit {
        &self.canvas.units[y * self.canvas.columns + x]
    }

    fn block(&mut self, place: Place) -> Result<()> {
        let lists = self.scene.references;
        let is_inter = !lists[0].is_empty();
        let has_both = !lists[1].is_empty();
        let mut unit = Unit {
            is_done: true,
            ..UNIT
        };
        let mut coded = [false; 3];
        if is_inter && self.coder.bit(models::SKIP) {
            for list in 0..1 + usize::from(has_both) {
                let candidate = self.coder.candidate();
                unit.vectors[list] = self.candidate(place, list, candidate);
                unit.sources[list] = 0;
            }
        } else if is_inter && !self.coder.bit(models::INTRA) {
            if has_both && self.coder.bit(models::DIRECT) {
                unit.vectors = self.direct(place);
                unit.sources = [0; 2];
            } else {
                let mut used = [true, has_both];
                if has_both && self.coder.bit(models::DIRECTION) {
                    let is_second = self.coder.bit(models::DIRECTION + 1);
                    used = [!is_second, is_second];
                }
                for list in (0..2).filter(|&list| used[list]) {
                    unit.sources[list] = self.coder.reference(lists[list].len()) as i8;
                    let candidate = self.coder.candidate();
                    let x = self.coder.difference()?;
                    let y = self.coder.difference()?;
                    let start = self.candidate(place, list, candidate);
                    unit.vectors[list] = Vector {
                        x: start.x.wrapping_add(x),
                        y: start.y.wrapping_add(y),
                    };
                }
            }
            self.residue(place.size, false, &mut coded)?;
        } else {
            unit.is_intra = true;
            let (x, y) = (place.x / 4, place.y / 4);
            let left = if x > 0 { self.unit(x - 1, y).mode } else { 0 };
            let top = if y > 0 { self.unit(x, y - 1).mode } else { 0 };
            let symbol = self.coder.count(models::MODE, 4)? as u8;
            let symbols = &intra::SYMBOLS[usize::from(left)][usize::from(top)];
            let mode = symbols.iter().position(|&other| other == symbol);
            unit.mode = 1 + mode.unwrap_or(0) as u8;
            self.residue(place.size, true, &mut coded)?;
        }
        unit.quantizer = self.quantizer as u8;
        unit.is_coded = coded[0];
        if unit.is_intra {
            self.predict_intra(place, unit.mode - 1);
        } else {
            self.predict_inter(place, &unit);
        }
        self.add(place, &coded);
        self.mark(place, unit);
        Ok(())
    }

    /// Stores what is known about a block.
    fn mark(&mut self, place: Place, unit: Unit) {
        let (left, count) = (place.x / 4, place.size / 4);
        let rows = self.canvas.units.chunks_exact_mut(self.canvas.columns);
        for (y, row) in rows.skip(place.y / 4).take(count).enumerate() {
            let row = &mut row[left..][..count];
            row.fill(unit);
            if y == 0 && place.y > 0 {
                row.iter_mut().for_each(|unit| unit.edges = TOP_EDGE);
            }
            if place.x > 0 {
                row[0].edges |= LEFT_EDGE;
            }
        }
    }

    /// One of the vectors that can be changed or used as they are.
    fn candidate(&self, place: Place, list: usize, number: usize) -> Vector {
        let (x, y) = (place.x / 4, place.y / 4);
        let other = match number {
            0 if x > 0 => Some(self.unit(x - 1, y)),
            1 if y > 0 => Some(self.unit(x, y - 1)),
            2 if y > 0 && x + place.size / 4 < self.canvas.columns => {
                Some(self.unit(x + place.size / 4, y - 1))
            }
            3 => {
                let reference = &self.scene.references[list][0];
                return reference.vectors[y * self.canvas.columns + x];
            }
            _ => None,
        };
        match other {
            Some(other) if other.is_done && !other.is_intra => other.vectors[list],
            _ => Vector { x: 1, y: 1 },
        }
    }

    /// Makes two vectors from the one that the next picture has at the same place.
    fn direct(&self, place: Place) -> [Vector; 2] {
        let [earlier, later] = self.scene.references.map(|list| &list[0]);
        let last = place.size / 4 - 1;
        let at = (place.y / 4 + last) * self.canvas.columns + place.x / 4 + last;
        let vector = later.vectors[at];
        let whole = later.time - later.first_time;
        let time = self.scene.time;
        [time - earlier.time, time - later.time].map(|distance| {
            let scale = |value: i16| match whole {
                0 => 0,
                _ => (i32::from(value).wrapping_mul(distance) / whole) as i16,
            };
            vector.map(scale)
        })
    }

    /// Reads the coefficients of a block.
    fn residue(&mut self, size: usize, is_intra: bool, coded: &mut [bool; 3]) -> Result<()> {
        let planes = self.canvas.picture.planes.len();
        if !is_intra && !self.coder.bit(models::ANY) {
            return Ok(());
        }
        for (plane, coded) in coded[..planes].iter_mut().enumerate().skip(1) {
            *coded = self.coder.bit(models::CODED + plane);
        }
        // There is something in one of the planes.
        let is_known = !is_intra && *coded == [false; 3];
        coded[0] = is_known || self.coder.bit(models::CODED);
        if *coded != [false; 3] && self.scene.has_changes {
            let change = self.coder.count_evenly(models::QUANTIZER, 51)? as i32;
            let is_less = change != 0 && self.coder.even_bit();
            let change = if is_less { -change } else { change };
            self.quantizer = (self.quantizer + change + 52) % 52;
        }
        for (plane, _) in coded.iter().enumerate().filter(|(_, coded)| **coded) {
            let is_chroma = plane > 0;
            let log = size.ilog2() - u32::from(is_chroma);
            let block = &mut self.blocks[plane];
            self.used[plane] = read_coefficients(&mut self.coder, block, log, is_chroma)?;
        }
        Ok(())
    }

    /// Adds the differences to the prediction.
    fn add(&mut self, place: Place, coded: &[bool; 3]) {
        let (bits, depth) = (self.scene.bits, 6 * (self.scene.bits as i32 - 8));
        for (number, _) in coded.iter().enumerate().filter(|(_, coded)| **coded) {
            let quantizer = match number {
                0 => self.quantizer,
                _ => self.scene.chroma[number - 1][self.quantizer as usize],
            };
            let quantizer = quantizer + depth;
            let scale = [40, 45, 51, 57, 64, 71][quantizer as usize % 6] << (quantizer / 6);
            let shift = u32::from(number > 0);
            let log = place.size.ilog2() - shift;
            let size = 1 << log;
            let (x, y) = (place.x >> shift, place.y >> shift);
            let block = &mut self.blocks[number];
            transform::inverse(block, (log, log), self.used[number], scale, bits);
            let plane = &mut self.canvas.picture.planes[number];
            let rows = plane.samples.chunks_exact_mut(plane.width).skip(y);
            for (row, differences) in rows.zip(block.chunks_exact(size)).take(size) {
                for (sample, difference) in row[x..].iter_mut().zip(differences) {
                    let sum = i32::from(sample.to_word()) + i32::from(*difference);
                    *sample = S::from_word(sum.clamp(0, (1 << bits) - 1) as u16);
                }
            }
            block[..size * size].fill(0);
        }
    }

    fn predict_intra(&mut self, place: Place, mode: u8) {
        let canvas = &mut *self.canvas;
        let (columns, units) = (canvas.columns, &canvas.units);
        let is_separate = self.scene.is_separate;
        // Takes places relative to the block, in units.
        let has = |x: isize, y: isize| {
            let x = (place.x / 4).wrapping_add_signed(x);
            let y = (place.y / 4).wrapping_add_signed(y);
            let unit = units.get(y.wrapping_mul(columns).wrapping_add(x));
            x < columns && unit.is_some_and(|unit| unit.is_done && (!is_separate || unit.is_intra))
        };
        let gray = 1 << (self.scene.bits - 1);
        for (number, plane) in canvas.picture.planes.iter_mut().enumerate() {
            let shift = usize::from(number > 0);
            let (x, y, size) = (place.x >> shift, place.y >> shift, place.size >> shift);
            let (unit, width) = (4 >> shift, plane.width);
            let mut edges = Edges {
                top: [gray; 129],
                left: [gray; 129],
            };
            if has(-1, -1) {
                let corner = plane.samples[(y - 1) * width + x - 1].to_word();
                (edges.top[0], edges.left[0]) = (corner, corner);
            }
            for i in 0..2 * size / unit {
                if has(i as isize, -1) {
                    let samples = &plane.samples[(y - 1) * width + x + i * unit..][..unit];
                    let target = &mut edges.top[1 + i * unit..];
                    for (target, sample) in target.iter_mut().zip(samples) {
                        *target = sample.to_word();
                    }
                }
                if has(-1, i as isize) {
                    let target = &mut edges.left[1 + i * unit..][..unit];
                    for (row, target) in target.iter_mut().enumerate() {
                        *target = plane.samples[(y + i * unit + row) * width + x - 1].to_word();
                    }
                }
            }
            intra::predict(mode, &edges, size, |row, samples| {
                let target = &mut plane.samples[(y + row) * width + x..][..size];
                for (target, sample) in target.iter_mut().zip(samples) {
                    *target = S::from_word(*sample);
                }
            });
        }
    }

    fn predict_inter(&mut self, place: Place, unit: &Unit) {
        let mut sources = unit.sources;
        if sources.iter().all(|source| *source != NOTHING) {
            let same = |list: usize| {
                let reference = &self.scene.references[list][sources[list] as usize];
                (
                    reference.time,
                    motion::limit(place, unit.vectors[list], self.scene.size),
                )
            };
            // Two that are the same but for what the limits cut off are not mixed.
            if same(0) == same(1) {
                sources[1] = NOTHING;
            }
        }
        for (number, plane) in self.canvas.picture.planes.iter_mut().enumerate() {
            let is_chroma = number > 0;
            let shift = u32::from(is_chroma);
            let [first, second] = &mut *self.predictions;
            let targets = [&mut *first, &mut *second];
            for (list, target) in targets.into_iter().enumerate() {
                let Ok(source) = usize::try_from(sources[list]) else {
                    continue;
                };
                let reference = &self.scene.references[list][source];
                motion::predict(
                    target,
                    &mut self.room,
                    &reference.picture.planes[number],
                    is_chroma,
                    place,
                    unit.vectors[list],
                    self.scene.size,
                    self.scene.bits,
                );
            }
            let size = place.size >> shift;
            let count = size * size;
            let prediction = match sources {
                [_, NOTHING] => &first[..count],
                [NOTHING, _] => &second[..count],
                _ => {
                    motion::join(&mut first[..count], &second[..count]);
                    &first[..count]
                }
            };
            let rows = plane.samples.chunks_exact_mut(plane.width);
            let rows = rows
                .skip(place.y >> shift)
                .zip(prediction.chunks_exact(size));
            for (row, prediction) in rows {
                let row = &mut row[place.x >> shift..][..size];
                for (sample, predicted) in row.iter_mut().zip(prediction) {
                    *sample = S::from_word(*predicted);
                }
            }
        }
    }
}

/// Reads how many zeros come before each coefficient, and its value. Returns how many columns and
/// rows are used.
fn read_coefficients(
    coder: &mut Arithmetic,
    block: &mut Block,
    log: u32,
    is_chroma: bool,
) -> Result<(usize, usize)> {
    let scan = SCANS[log as usize - 1];
    let model = 2 * usize::from(is_chroma);
    let mut used = (0, 0);
    let mut at = 0;
    loop {
        at += coder.count(models::RUN + model, (scan.len() - 1 - at) as u32)? as usize;
        let (x, y) = scan[at];
        let (x, y) = (usize::from(x), usize::from(y));
        let level = 1 + coder.count(models::LEVEL + model, 32766)? as i16;
        let is_negative = coder.even_bit();
        block[y << log | x] = if is_negative { -level } else { level };
        used = (used.0.max(x + 1), used.1.max(y + 1));
        at += 1;
        if at == scan.len() || coder.bit(models::LAST + model / 2) {
            return Ok(used);
        }
    }
}

/// The order of the coefficients in blocks with 2, 4, 8, 16, 32 and 64 columns.
static SCANS: [&[(u8, u8)]; 6] = [
    &zigzag::<4>(),
    &zigzag::<16>(),
    &zigzag::<64>(),
    &zigzag::<256>(),
    &zigzag::<1024>(),
    &zigzag::<4096>(),
];

const fn zigzag<const COUNT: usize>() -> [(u8, u8); COUNT] {
    let mut places = [(0, 0); COUNT];
    let size = COUNT.isqrt();
    let (mut x, mut y) = (0, 0);
    let mut at = 0;
    while at < COUNT {
        places[at] = (x as u8, y as u8);
        at += 1;
        // Up on even diagonals, and down on odd ones.
        if (x + y) % 2 == 0 {
            if x + 1 == size {
                y += 1;
            } else {
                x += 1;
                y = if y > 0 { y - 1 } else { 0 };
            }
        } else if y + 1 == size {
            x += 1;
        } else {
            y += 1;
            x = if x > 0 { x - 1 } else { 0 };
        }
    }
    places
}
