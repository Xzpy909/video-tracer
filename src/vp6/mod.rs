//! VP6, which many Flash videos have, and some AVI files and games.
//!
//! Everything but the coefficients is stored with an arithmetic coder, and most of the time
//! these are too. Blocks are transformed as in VP3.

mod coefficients;
mod header;
mod huffman;
mod models;
mod modes;
#[cfg(test)]
mod random;
mod range;
mod render;
mod tables;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane};

use coefficients::{ABOVE, Block, Contexts, HasDc, HuffmanReader, LEFT, Source};
use header::{Header, Settings};
use models::Models;
use modes::{ModeReader, Prediction, Reference};
use render::{Place, Predictor};
use tables::{AC_FACTORS, DC_FACTORS, FILTER_LIMITS};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// Where the video comes from, which makes a difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container {
    /// The first row is at the bottom.
    Avi,
    Flash,
    /// There are two videos, and the second one tells how opaque the first one is.
    FlashAlpha,
}

/// A picture that others are predicted from.
#[derive(Clone)]
struct Known {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

/// One of the videos in a file.
struct Layer {
    /// All planes, or only luma.
    planes: usize,
    settings: Option<Settings>,
    models: Models,
    /// The last picture, and the last one that was kept for longer.
    known: Option<[Known; 2]>,
}

/// What became of a packet.
struct Decoded {
    is_key: bool,
    missing: usize,
    result: Result<()>,
}

pub(crate) struct Decoder {
    container: Container,
    threads: usize,
    /// The size in the container.
    size: Option<(usize, usize)>,
    /// How many columns and rows of the coded picture are not shown.
    hidden: Option<(usize, usize)>,
    /// The video, and the one for transparency.
    layers: Vec<Layer>,
}

/// What is known about a block for the ones after it.
#[derive(Debug, Clone, Copy, Default)]
struct Neighbor {
    reference: Reference,
    /// Its first coefficient before it is multiplied.
    dc: i16,
}

/// Predicts the first coefficients of a picture.
struct DcPredictor {
    above: Vec<[Neighbor; 4]>,
    left: [Neighbor; 4],
    /// For each plane and each reference, the last one.
    last: [[i16; 4]; 3],
}

impl DcPredictor {
    fn new(columns: usize) -> DcPredictor {
        let mut last = [[0; 4]; 3];
        // Without a prediction, chroma starts with something else.
        for last in &mut last[1..] {
            last[Reference::None as usize] = 128;
        }
        DcPredictor {
            above: vec![[Neighbor::default(); 4]; columns],
            left: [Neighbor::default(); 4],
            last,
        }
    }

    fn add(&mut self, column: usize, reference: Reference, blocks: &mut [Block; 6]) {
        for (index, block) in blocks.iter_mut().enumerate() {
            let left = &mut self.left[LEFT[index]];
            let above = &mut self.above[column][ABOVE[index]];
            let last = &mut self.last[index.saturating_sub(3)][reference as usize];
            let get =
                |other: &Neighbor| (other.reference == reference).then_some(i32::from(other.dc));
            let expected = match (get(left), get(above)) {
                (Some(left), Some(above)) => (left + above) / 2,
                (Some(one), None) | (None, Some(one)) => one,
                (None, None) => i32::from(*last),
            };
            let dc = &mut block.values[0];
            *dc = dc.wrapping_add(expected as i16);
            *last = *dc;
            *left = Neighbor { reference, dc: *dc };
            *above = *left;
        }
    }
}

impl Layer {
    fn new(planes: usize) -> Layer {
        Layer {
            planes,
            settings: None,
            models: Models::new(false),
            known: None,
        }
    }

    /// Decodes a picture and keeps it.
    fn decode(&mut self, data: &[u8]) -> Result<Decoded> {
        if self.known.is_none() {
            // Then only a key frame helps.
            self.settings = None;
        }
        let mut header = Header::read(data, &mut self.settings)?;
        let settings = self
            .settings
            .as_ref()
            .ok_or(Error::Missing("the key frame"))?;
        let (columns, rows) = (settings.columns, settings.rows);
        let (is_key, is_golden) = (header.is_key, header.is_golden);
        let chroma = match self.planes {
            1 => ChromaFormat::Gray,
            _ => ChromaFormat::Yuv420,
        };
        let mut picture = Picture::new(16 * columns, 16 * rows, chroma, self.planes, 128)?;
        if is_key {
            self.models = Models::new(settings.is_interlaced);
            // Only to fill in what is lost.
            let is_same = |known: &[Known; 2]| {
                known[0].picture.planes[0].width == 16 * columns
                    && known[0].picture.planes[0].height == 16 * rows
            };
            self.known = self.known.take().filter(is_same);
        }
        let known = self.known.as_ref();
        let result =
            decode_macroblocks(&mut header, settings, &mut self.models, known, &mut picture);
        let (missing, result) = match result {
            Ok(()) => (0, Ok(())),
            Err((done, error)) => {
                if let Some([last, _]) = known {
                    fill_in(&mut picture, &last.picture, columns, done);
                }
                (columns * rows - done, Err(error))
            }
        };

        let was_damaged =
            !is_key && known.is_some_and(|both| both.iter().any(|one| one.is_damaged));
        let last = Known {
            picture: Arc::new(picture),
            is_damaged: was_damaged || missing > 0,
        };
        let golden = match self.known.take() {
            Some([_, golden]) if !is_golden => golden,
            _ => last.clone(),
        };
        self.known = Some([last, golden]);
        Ok(Decoded {
            is_key,
            missing,
            result,
        })
    }
}

/// Takes all macroblocks after the first `done` ones from another picture.
fn fill_in(picture: &mut Picture<u8>, other: &Picture<u8>, columns: usize, done: usize) {
    for (plane, other) in picture.planes.iter_mut().zip(&other.planes) {
        let size = plane.width / columns;
        let rows = plane.samples.chunks_mut(plane.width);
        for (y, (row, other)) in rows.zip(other.samples.chunks(plane.width)).enumerate() {
            let first = (done.saturating_sub(y / size * columns) * size).min(plane.width);
            row[first..].copy_from_slice(&other[first..]);
        }
    }
}

/// Decodes everything after the header. An error comes with the number of macroblocks before it.
fn decode_macroblocks(
    header: &mut Header,
    settings: &Settings,
    models: &mut Models,
    known: Option<&[Known; 2]>,
    picture: &mut Picture<u8>,
) -> std::result::Result<(), (usize, Error)> {
    let (columns, rows) = (settings.columns, settings.rows);
    let range = &mut header.range;
    if !header.is_key {
        models.read_vectors(range);
    }
    models.read_coefficients(range, header.is_key);
    let models = &*models;
    let field_probability = match settings.is_interlaced {
        true => Some(range.number(8)),
        false => None,
    };
    let mut source = match header.coefficients {
        None => Source::Shared,
        Some(data) if header.has_huffman_codes => {
            Source::Huffman(Box::new(HuffmanReader::new(data, models)))
        }
        Some(data) => Source::Range(range::RangeReader::new(data)),
    };
    let mut contexts = Contexts::new(models);
    let mut modes = (!header.is_key).then(|| ModeReader::new(models, columns, rows));
    let [dc_factor, ac_factor] =
        [&DC_FACTORS, &AC_FACTORS].map(|factors| 4 * i16::from(factors[header.quality]));
    let last_places = last_places(models, settings);
    let predictor = Predictor {
        filter: settings.filter,
        filter_table: settings.filter_table,
        edge_limit: settings
            .smooths_edges
            .then(|| FILTER_LIMITS[header.quality].into()),
    };

    let mut dc_predictor = DcPredictor::new(columns);
    let mut above: Vec<HasDc> = vec![[false; 4]; columns];
    let mut blocks = [const { Block::EMPTY }; 6];
    for row in 0..rows {
        let mut left: HasDc = [false; 4];
        dc_predictor.left = [Neighbor::default(); 4];
        let mut has_fields = false;
        for column in 0..columns {
            if let Some(probability) = field_probability {
                // It is mostly the same as in the last one.
                let probability = match (column, has_fields) {
                    (0, _) => probability,
                    (_, true) => probability - probability / 2,
                    (_, false) => probability + (256 - probability) / 2,
                };
                has_fields = range.read(probability as u8);
            }
            let prediction = match &mut modes {
                Some(modes) => modes.read(range, models),
                None => Prediction::INTRA,
            };
            let sides = [&mut left, &mut above[column]];
            let result = match &mut source {
                Source::Shared => contexts.read(range, models, ac_factor, sides, &mut blocks),
                Source::Range(range) => contexts.read(range, models, ac_factor, sides, &mut blocks),
                Source::Huffman(codes) => codes.read(models, ac_factor, &mut blocks),
            };
            result.map_err(|error| (row * columns + column, error))?;
            dc_predictor.add(column, prediction.reference, &mut blocks);

            let reference = match (prediction.reference, known) {
                (Reference::Last, Some([last, _])) => Some(&last.picture),
                (Reference::Golden, Some([_, golden])) => Some(&golden.picture),
                _ => None,
            };
            for (index, block) in blocks.iter_mut().enumerate() {
                block.values[0] = block.values[0].wrapping_mul(dc_factor);
                let plane = index.saturating_sub(3);
                let Some(target) = picture.planes.get_mut(plane) else {
                    // There is no color in the video for transparency.
                    block.values = [0; 64];
                    continue;
                };
                let place = place(index, column, row, has_fields);
                let vector = prediction.vectors[index];
                let samples = reference.map(|reference| {
                    predictor.predict(&reference.planes[plane], place, vector, plane == 0)
                });
                let last = last_places[block.count];
                render::write(block, last, samples.as_ref(), target, place);
            }
        }
    }
    Ok(())
}

/// Where a block of a macroblock is. Those of luma can have the rows of one field each.
fn place(index: usize, column: usize, row: usize, has_fields: bool) -> Place {
    let (right, below) = (index % 2, index / 2);
    match index {
        4.. => Place {
            x: 8 * column,
            y: 8 * row,
            step: 1,
            // FFmpeg does it so. It could be a mistake there, but nothing else tells.
            above: if has_fields { 4 } else { 2 },
        },
        _ if has_fields => Place {
            x: 16 * column + 8 * right,
            y: 16 * row + below,
            step: 2,
            above: 2,
        },
        _ => Place {
            x: 16 * column + 8 * right,
            y: 16 * row + 8 * below,
            step: 1,
            above: 2,
        },
    }
}

/// How far the coefficients of a block can go in the zigzag, for each count of them.
fn last_places(models: &Models, settings: &Settings) -> [u8; 64] {
    let mut last = 0;
    models.places.map(|place| {
        last = last.max(place);
        last + u8::from(!settings.is_old())
    })
}

impl Decoder {
    pub fn new(container: Container, threads: usize) -> Decoder {
        let mut layers = vec![Layer::new(3)];
        if container == Container::FlashAlpha {
            layers.push(Layer::new(1));
        }
        Decoder {
            container,
            threads,
            size: None,
            hidden: None,
            layers,
        }
    }

    /// The size to show. The one in the container is right if it fits.
    fn visible_size(&self, width: usize, height: usize) -> (usize, usize) {
        match (self.hidden, self.size) {
            (Some((columns, rows)), _) => (width - columns, height - rows),
            (None, Some(size))
                if [size.0, size.1].map(|n| n.next_multiple_of(16)) == [width, height] =>
            {
                size
            }
            _ => (width, height),
        }
    }

    /// Splits a packet into those for each video.
    fn split<'a>(&self, data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        if self.layers.len() == 1 {
            return Ok(vec![data]);
        }
        let (&[a, b, c], rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let size = u32::from_be_bytes([0, a, b, c]) as usize;
        let (video, alpha) = rest.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        Ok(vec![video, alpha])
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = (width > 0 && height > 0).then_some((width, height));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // Flash has one byte. In other files there can be something else.
        if let (&[hidden], true) = (config, self.container != Container::Avi) {
            self.hidden = Some((usize::from(hidden >> 4), usize::from(hidden & 15)));
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            // The last picture is shown for longer.
            return Ok(());
        }
        let parts = self.split(data)?;
        let mut results: Vec<Option<Result<Decoded>>> = parts.iter().map(|_| None).collect();
        let jobs = self
            .layers
            .iter_mut()
            .zip(parts)
            .zip(&mut results)
            .collect();
        parallel::for_each(self.threads, jobs, |((layer, data), result)| {
            let decoded = layer.decode(data);
            if let (Err(_), Some([last, _])) = (&decoded, &mut layer.known) {
                // The next ones miss what was in this one.
                last.is_damaged = true;
            }
            *result = Some(decoded);
        });
        let decoded: Vec<Decoded> = results.into_iter().flatten().collect::<Result<_>>()?;

        let known = self.layers.iter().filter_map(|layer| layer.known.as_ref());
        let last: Vec<&Known> = known.map(|[last, _]| last).collect();
        let [first, others @ ..] = &last[..] else {
            return Err(Error::Missing("the key frame"));
        };
        let coded = &first.picture.planes[0];
        let is_same = |other: &&Known| {
            let plane = &other.picture.planes[0];
            (plane.width, plane.height) == (coded.width, coded.height)
        };
        if !others.iter().all(is_same) {
            return Err(Error::Invalid("the size of the transparency"));
        }
        let (width, height) = self.visible_size(coded.width, coded.height);
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = decoded.iter().all(|decoded| decoded.is_key);
        info.missing_macroblocks = decoded.iter().map(|decoded| decoded.missing).sum();
        info.is_damaged = last.iter().any(|known| known.is_damaged);
        info.alpha_depth = if others.is_empty() { 0 } else { 8 };
        let settings = self.layers[0].settings.as_ref();
        if settings.is_some_and(|settings| settings.is_interlaced) {
            // The file does not say which field comes first.
            info.interlaced = Some(FieldOrder::TopFirst);
        }
        let mut picture = first.picture.clone();
        if self.container == Container::Avi || !others.is_empty() {
            let planes = last.iter().flat_map(|known| &known.picture.planes);
            picture = Arc::new(Picture {
                chroma: ChromaFormat::Yuv420,
                planes: planes.map(|plane| self.turn(plane)).collect(),
            });
        }
        output.show(Frame {
            samples: Samples::Bytes(picture),
            info,
        });
        decoded.into_iter().try_for_each(|decoded| decoded.result)
    }

    fn reset(&mut self) {
        for layer in &mut self.layers {
            layer.known = None;
        }
    }
}

impl Decoder {
    /// A plane with the first row at the top.
    fn turn(&self, plane: &Plane<u8>) -> Plane<u8> {
        if self.container != Container::Avi {
            return plane.clone();
        }
        let rows = plane.samples.rchunks_exact(plane.width);
        Plane {
            samples: rows.flatten().copied().collect(),
            ..*plane
        }
    }
}
