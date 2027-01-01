//! The Main profile, which has many tools that can be switched on or off one by one.

mod adaptive;
pub mod block;
mod candidates;
mod coefficients;
mod filter;
pub mod header;
mod intra;
mod models;
mod motion;
mod noise;
pub mod range;
mod transform;

use std::collections::BTreeMap;
use std::sync::Arc;

pub use adaptive::Filters;
use block::{Canvas, Decoder, Motion, Scene, UNIT};
use candidates::{Other, Rules};
use header::{Tile, Tools};

use super::arithmetic::Arithmetic;
use super::block::Reference;
use super::{Header, PictureSettings};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::picture::{Picture, Sample};

/// What a picture is decoded with.
pub struct Task<'a, S> {
    pub tools: &'a Tools,
    pub settings: &'a PictureSettings,
    pub header: &'a Header,
    /// The adaptive filters by their numbers.
    pub filters: &'a BTreeMap<u32, Arc<Filters>>,
    pub references: [&'a [Arc<Reference<S>>]; 2],
    pub time: i32,
    pub bits: u32,
    /// The quantizers of Cb and Cr by that of luma.
    pub chroma: [&'a [i32]; 2],
}

/// A decoded picture, and what others need to know about it.
pub struct Decoded<S> {
    pub picture: Picture<S>,
    pub motions: Vec<Motion>,
    /// How many of the largest blocks could not be decoded.
    pub missing: usize,
    pub result: Result<()>,
}

impl<S: Sample> Task<'_, S> {
    /// Decodes into a gray picture.
    pub fn run(&self, picture: Picture<S>, mut bits: BitReader) -> Result<Decoded<S>> {
        let (tools, header) = (self.tools, self.header);
        let details = &header.details;
        let size = (picture.planes[0].width, picture.planes[0].height);
        let whole = Tile {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        };
        let tiles = match &self.settings.grid {
            Some(grid) => grid.tiles(size, tools.tree_log)?,
            None => vec![whole],
        };
        let mut luma = None;
        let mut chroma_filters = [None; 2];
        if let Some(adaptive) = &details.adaptive {
            let missing = Error::Missing("an adaptive filter");
            let find = |number: u32| self.filters.get(&number).ok_or(missing);
            luma = Some(find(adaptive.luma)?.luma.as_ref().ok_or(missing)?);
            for (target, number) in chroma_filters.iter_mut().zip(adaptive.chroma) {
                if let Some(number) = number {
                    *target = Some(find(number)?.chroma.as_ref().ok_or(missing)?);
                }
            }
        }
        let times = self
            .references
            .map(|list| -> Vec<i32> { list.iter().map(|reference| reference.time).collect() });
        let times = [&*times[0], &*times[1]];
        let has_both = !times[1].is_empty();
        let helper = details.helper;
        let (list, number) = match helper {
            Some(helper) => (helper.list, helper.number),
            None => (usize::from(has_both), 0),
        };
        let other = match self.references[list].get(number) {
            Some(reference) => Other {
                motions: &reference.motions,
                time: reference.time,
                times: &reference.times,
                list: helper.map(|helper| helper.source),
            },
            None if times[0].is_empty() => Other {
                motions: &[],
                time: 0,
                times: &[],
                list: None,
            },
            None => return Err(Error::Missing("a picture to predict from")),
        };
        let scene = Scene {
            tools,
            references: self.references,
            candidates: Rules {
                has_both,
                time: self.time,
                times,
                other,
                tree_log: tools.tree_log,
                has_recent: tools.has_recent,
            },
            motion: motion::Rules {
                picture: size,
                bits: self.bits,
                has_long_filters: tools.has_merges,
            },
            is_separate: self.settings.is_separate,
            change_area: self.settings.change_area,
            chroma: self.chroma,
            quantizer: header.quantizer,
            has_groups: details.has_groups,
            has_filter_flags: details
                .adaptive
                .as_ref()
                .is_some_and(|adaptive| adaptive.has_flags),
        };
        let columns = size.0 / 4;
        let mut canvas = Canvas {
            picture,
            units: vec![UNIT; columns * (size.1 / 4)],
            columns,
        };
        for (number, tile) in tiles.iter().enumerate() {
            let tile = tile.shrink(2);
            for row in canvas
                .units
                .chunks_exact_mut(columns)
                .skip(tile.y)
                .take(tile.height)
            {
                let row = &mut row[tile.x..][..tile.width];
                row.iter_mut().for_each(|unit| unit.tile = number as u16);
            }
        }
        let tree = 1 << tools.tree_log;
        let tree_columns = size.0.div_ceil(tree);
        let mut is_filtered = vec![true; tree_columns * size.1.div_ceil(tree)];
        let mut outlines = Vec::new();
        let mut result = Ok(());
        let start = models::start(tools.has_start, has_both, header.quantizer);
        for (number, tile) in details.tiles.iter().enumerate() {
            let coder = Arithmetic::with_models(bits.clone(), start);
            let mut decoder = Decoder::new(&scene, &mut canvas, &mut outlines, coder);
            #[cfg(test)]
            super::random::hand_over(&mut decoder.coder);
            let tile_result = decoder.tile(&tiles[*tile], &mut is_filtered);
            #[cfg(test)]
            super::random::take_back(&mut decoder.coder);
            result = result.and(tile_result);
            if let Some(size) = details.sizes.get(number) {
                bits.skip(8 * (*size as u32).min(u32::MAX / 8));
            }
        }
        let missing = self.fill_gaps(&mut canvas, tree);
        if header.has_filter {
            let settings = filter::Settings {
                chroma: self.chroma,
                bits: self.bits,
                times,
                tree_log: tools.tree_log,
                crosses_tiles: self.is_open(),
                offsets: tools.has_wide_edges.then_some(details.edges),
            };
            filter::filter(&mut canvas, &outlines, &settings);
        }
        let Canvas {
            mut picture, units, ..
        } = canvas;
        if let Some(luma) = luma {
            let settings = adaptive::Settings {
                luma,
                is_used: &is_filtered,
                chroma: chroma_filters,
                bits: self.bits,
                tree_log: tools.tree_log,
                tiles: &tiles,
                crosses_tiles: self.is_open(),
            };
            adaptive::filter(&mut picture, &settings);
        }
        let motions = units.iter().map(|unit| Motion {
            vectors: unit.refined,
            sources: unit.motion.sources,
        });
        Ok(Decoded {
            picture,
            motions: motions.collect(),
            missing,
            result,
        })
    }

    /// Whether the filters go over the edges of tiles. A picture with a single tile is closed too,
    /// which matters for the samples outside of it.
    fn is_open(&self) -> bool {
        self.settings.grid.as_ref().is_some_and(|grid| grid.is_open)
    }

    /// Takes what is missing from another picture. Returns how many of the largest blocks are not
    /// complete.
    fn fill_gaps(&self, canvas: &mut Canvas<S>, tree: usize) -> usize {
        let source = self.references[0].first();
        let (columns, rows) = (canvas.columns, canvas.units.len() / canvas.columns);
        let mut missing = 0;
        let size = tree / 4;
        for top in (0..rows).step_by(size) {
            for left in (0..columns).step_by(size) {
                let mut is_missing = false;
                for y in top..(top + size).min(rows) {
                    for x in left..(left + size).min(columns) {
                        if canvas.units[y * columns + x].is_done {
                            continue;
                        }
                        is_missing = true;
                        let Some(source) = source else {
                            continue;
                        };
                        let planes = canvas.picture.planes.iter_mut().zip(&source.picture.planes);
                        for (number, (plane, source)) in planes.enumerate() {
                            let size = if number > 0 { 2 } else { 4 };
                            for row in 0..size {
                                let at = (y * size + row) * plane.width + x * size;
                                plane.samples[at..][..size]
                                    .copy_from_slice(&source.samples[at..][..size]);
                            }
                        }
                    }
                }
                missing += usize::from(is_missing);
            }
        }
        missing
    }
}
