//! VP7, which a few AVI files have. It is the one that VP8 was made out of.
//!
//! All data is stored with the arithmetic coder of VP6, but blocks have only 4x4 samples.

mod header;
mod intra;
mod modes;
#[cfg(test)]
mod random;
mod render;
mod tables;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::vp6::coefficients::{Ends, LARGE_TREE, LEAST};
use crate::vp6::range::RangeReader;

use header::{Factors, Header, Probabilities, Tokens, ZIGZAG};
use modes::{ModeReader, Prediction, Reference};
use tables::{BANDS, EXTRA_BITS};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    crate::vp6::packet_starts(stream)
}

/// A picture that others are predicted from.
#[derive(Clone)]
struct Known {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

#[derive(Default)]
pub(crate) struct Decoder {
    /// The size from the last key frame.
    size: (usize, usize),
    probabilities: Option<Probabilities>,
    /// The last picture, and the last one that was kept for longer.
    known: Option<[Known; 2]>,
    /// What the first coefficients of the last macroblocks were, for both references.
    last_means: [LastMean; 2],
}

/// The mean of the last macroblock with the same reference.
#[derive(Debug, Clone, Copy, Default)]
struct LastMean {
    value: i16,
    /// How often it was the same. After a few times, it is taken as the prediction.
    count: u32,
}

impl LastMean {
    /// Adds the prediction to a mean. Returns whether there was one.
    fn add(&mut self, mean: &mut i16) -> bool {
        let is_predicted = self.count > 3;
        if is_predicted {
            *mean = mean.wrapping_add(self.value);
        }
        if self.value == 0 || *mean == 0 || (self.value < 0) != (*mean < 0) {
            self.count = 0;
        } else if self.value == *mean {
            self.count += 1;
        }
        self.value = *mean;
        is_predicted
    }
}

/// The kinds of blocks, which have probabilities of their own.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// Luma without the first coefficient, which is among the means.
    LumaRest,
    Means,
    Chroma,
    Luma,
}

/// Whether the blocks next to a macroblock have coefficients: four of luma, two each of Cb and
/// Cr, and the one with the means.
type HasAny = [bool; 9];

/// Reads the coefficients of a picture.
struct CoefficientReader<'a> {
    range: RangeReader<'a>,
    ends: Ends,
    tokens: &'a Tokens,
    scan: &'a [u8; 16],
    luma: Factors,
    means: Factors,
    chroma: Factors,
    above: Vec<HasAny>,
    /// The one to the left. At the start of a row, it is the last one of the row before.
    left: HasAny,
}

/// The coefficients of a macroblock, or nothing for blocks without any.
struct Blocks {
    luma: [Option<[i16; 16]>; 16],
    /// Four for Cb and four for Cr.
    chroma: [Option<[i16; 16]>; 8],
}

impl CoefficientReader<'_> {
    /// Reads a block from the coefficient `first` on.
    fn read_block(
        &mut self,
        kind: Kind,
        nearby: usize,
        factors: Factors,
        scan: &[u8; 16],
    ) -> Option<[i16; 16]> {
        let range = &mut self.range;
        let tokens = &self.tokens[kind as usize];
        let mut index = usize::from(matches!(kind, Kind::LumaRest));
        let mut nodes = &tokens[usize::from(BANDS[index])][nearby];
        if !range.read(nodes[0]) {
            return None;
        }
        let mut block = [0; 16];
        loop {
            let before = if range.read(nodes[1]) {
                let value = read_value(range, nodes);
                let before = if value == 1 { 1 } else { 2 };
                let value = if range.flag() { -value } else { value };
                let factor = factors[usize::from(index > 0)];
                block[usize::from(scan[index])] = value.wrapping_mul(factor);
                before
            } else {
                0
            };
            index += 1;
            if index == 16 {
                break;
            }
            nodes = &tokens[usize::from(BANDS[index])][before];
            if !range.read(nodes[0]) {
                break;
            }
        }
        Some(block)
    }

    /// Reads a macroblock. `last_mean` is there if it is predicted from another picture.
    fn read(
        &mut self,
        column: usize,
        prediction: &Prediction,
        last_mean: Option<&mut LastMean>,
    ) -> Result<Blocks> {
        self.ends.check(&self.range)?;
        let mut above = self.above[column];
        let mut left = self.left;
        let scan = self.scan;
        let mut means = None;
        let mut kind = Kind::Luma;
        if !matches!(prediction, Prediction::Small { .. }) {
            kind = Kind::LumaRest;
            let nearby = usize::from(above[8]) + usize::from(left[8]);
            means = self.read_block(Kind::Means, nearby, self.means, &ZIGZAG);
            above[8] = means.is_some();
            left[8] = above[8];
            if let Some(last) = last_mean {
                let mut block = means.unwrap_or([0; 16]);
                let is_predicted = last.add(&mut block[0]);
                if means.is_some() || is_predicted {
                    means = Some(block);
                }
            }
        }
        let means = means.map(|means| render::transform(&means));
        let luma = std::array::from_fn(|index| {
            let (above, left) = (&mut above[index % 4], &mut left[index / 4]);
            let nearby = usize::from(*above) + usize::from(*left);
            let block = self.read_block(kind, nearby, self.luma, scan);
            *above = block.is_some();
            *left = *above;
            match means {
                Some(means) => {
                    let mut block = block.unwrap_or([0; 16]);
                    block[0] = means[index];
                    Some(block)
                }
                None => block,
            }
        });
        let chroma = std::array::from_fn(|index| {
            let plane = 4 + index / 4 * 2;
            let (above, left) = (
                &mut above[plane + index % 2],
                &mut left[plane + index % 4 / 2],
            );
            let nearby = usize::from(*above) + usize::from(*left);
            let block = self.read_block(Kind::Chroma, nearby, self.chroma, scan);
            *above = block.is_some();
            *left = *above;
            block
        });
        self.above[column] = above;
        self.left = left;
        Ok(Blocks { luma, chroma })
    }
}

/// Reads an absolute value that is not 0.
#[inline(always)]
fn read_value(range: &mut RangeReader, nodes: &[u8; 11]) -> i16 {
    if !range.read(nodes[2]) {
        return 1;
    }
    if !range.read(nodes[3]) {
        return match range.read(nodes[4]) {
            true => 3 + i16::from(range.read(nodes[5])),
            false => 2,
        };
    }
    let size = range.tree(LARGE_TREE, &nodes[6..]);
    let more = EXTRA_BITS[size].iter().fold(0, |more, &probability| {
        more << 1 | i16::from(range.read(probability))
    });
    LEAST[size + 5] + more
}

/// Predicts a macroblock, and adds its coefficients.
fn write(
    picture: &mut Picture<u8>,
    (column, row): (usize, usize),
    prediction: &Prediction,
    known: Option<&[Known; 2]>,
    blocks: &Blocks,
) {
    let chroma_place = |index: usize| {
        let (x, y) = (index % 2, index % 4 / 2);
        (8 * column + 4 * x, 8 * row + 4 * y)
    };
    let place = |index: usize| (16 * column + index % 4 * 4, 16 * row + index / 4 * 4);
    let mut is_luma_ready = false;
    match *prediction {
        Prediction::Inter {
            reference,
            ref vectors,
            is_split,
        } => {
            if let Some([last, golden]) = known {
                let source = match reference {
                    Reference::Last => last,
                    Reference::Golden => golden,
                };
                render::predict_all(&source.picture, picture, (column, row), vectors, is_split);
            }
        }
        Prediction::Intra { luma, .. } => {
            intra::predict::<16>(&mut picture.planes[0], 16 * column, 16 * row, luma);
        }
        Prediction::Small { luma, .. } => {
            let plane = &mut picture.planes[0];
            let right = samples_to_the_right(plane, column, row);
            for (index, (mode, block)) in luma.into_iter().zip(&blocks.luma).enumerate() {
                let (x, y) = place(index);
                let right = match index {
                    _ if index % 4 == 3 || y == 0 => right,
                    _ => {
                        let start = (y - 1) * plane.width + x + 4;
                        *plane.samples[start..].first_chunk().unwrap()
                    }
                };
                intra::predict_small(plane, x, y, mode, right);
                if let Some(block) = block {
                    render::add(plane, x, y, block);
                }
            }
            is_luma_ready = true;
        }
    }
    if let Prediction::Intra { chroma, .. } | Prediction::Small { chroma, .. } = *prediction {
        for plane in &mut picture.planes[1..] {
            intra::predict::<8>(plane, 8 * column, 8 * row, chroma);
        }
    }
    if !is_luma_ready {
        for (index, block) in blocks.luma.iter().enumerate() {
            if let Some(block) = block {
                let (x, y) = place(index);
                render::add(&mut picture.planes[0], x, y, block);
            }
        }
    }
    for (index, block) in blocks.chroma.iter().enumerate() {
        if let Some(block) = block {
            let (x, y) = chroma_place(index);
            render::add(&mut picture.planes[1 + index / 4], x, y, block);
        }
    }
}

/// The samples above, but to the right of a macroblock. All 4x4 blocks at its right edge take
/// them.
fn samples_to_the_right(plane: &Plane<u8>, column: usize, row: usize) -> [u8; 4] {
    if row == 0 {
        return [128; 4];
    }
    let start = (16 * row - 1) * plane.width + 16 * column + 16;
    match 16 * column + 16 < plane.width {
        true => *plane.samples[start..].first_chunk().unwrap(),
        false => [plane.samples[start - 1]; 4],
    }
}

impl Decoder {
    /// Decodes everything after the header into `picture`. An error comes with the number of
    /// macroblocks before it.
    fn decode_macroblocks(
        &mut self,
        header: &mut Header,
        probabilities: &Probabilities,
        picture: &mut Picture<u8>,
    ) -> std::result::Result<(), (usize, Error)> {
        let columns = picture.planes[0].width / 16;
        let count = columns * picture.planes[0].height / 16;
        let start = (header.is_key, header.profile);
        let mut modes = ModeReader::new(start, columns, probabilities, &header.features);
        let mut ends = Ends::default();
        let mut result = Ok(());
        for _ in 0..count {
            let range = &mut header.range;
            result = ends.check(range).and_then(|()| modes.read(range));
            if result.is_err() {
                break;
            }
        }
        if header.is_key || header.profile > 0 {
            self.last_means = Default::default();
        }
        let mut reader = CoefficientReader {
            range: header.coefficients.clone(),
            ends: Ends::default(),
            tokens: &probabilities.tokens,
            scan: &probabilities.scan,
            luma: header.luma,
            means: header.means,
            chroma: header.chroma,
            above: vec![[false; 9]; columns],
            left: [false; 9],
        };
        for (index, prediction) in modes.before.iter().enumerate() {
            let last_mean = match prediction {
                Prediction::Inter { reference, .. } => {
                    Some(&mut self.last_means[*reference as usize])
                }
                _ => None,
            };
            let blocks = reader
                .read(index % columns, prediction, last_mean)
                .map_err(|error| (index, error))?;
            let place = (index % columns, index / columns);
            write(picture, place, prediction, self.known.as_ref(), &blocks);
        }
        result.map_err(|error| (modes.before.len(), error))
    }
}

/// Takes all macroblocks after the first `done` ones from another picture.
fn fill_in(picture: &mut Picture<u8>, other: &Picture<u8>, done: usize) {
    crate::vp6::fill_in(picture, other, picture.planes[0].width / 16, done);
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            // The last picture is shown for longer.
            return Ok(());
        }
        if self.known.is_none() {
            // Then only a key frame helps.
            self.probabilities = None;
        }
        let header = Header::read(data, &mut self.probabilities);
        let mut header = match header {
            Ok(header) => header,
            Err(error) => {
                if let Some([last, _]) = &mut self.known {
                    // The next ones miss what was in this one.
                    last.is_damaged = true;
                }
                return Err(error);
            }
        };
        let (width, height) = header.size.unwrap_or(self.size);
        if width == 0 || height == 0 {
            return Err(Error::Invalid("the picture has no size"));
        }
        let (columns, rows) = (width.div_ceil(16), height.div_ceil(16));
        let chroma = ChromaFormat::Yuv420;
        let mut picture = Picture::new(16 * columns, 16 * rows, chroma, 3, 128)?;
        self.size = (width, height);
        self.known = self.known.take().filter(|[last, _]| {
            let plane = &last.picture.planes[0];
            (plane.width, plane.height) == (16 * columns, 16 * rows)
        });
        if let (Some([last, _]), false) = (&mut self.known, header.is_key || header.fade == [0; 2])
        {
            render::fade(&mut Arc::make_mut(&mut last.picture).planes[0], header.fade);
        }
        let probabilities = self.probabilities.take();
        let probabilities = probabilities.ok_or(Error::Missing("the key frame"))?;
        let result = self.decode_macroblocks(&mut header, &probabilities, &mut picture);
        self.probabilities = Some(header.later.take().unwrap_or(probabilities));
        render::smooth(&mut picture, header.filter, header.is_key);

        let mut missing = 0;
        let mut was_damaged = false;
        if let Some(known) = &self.known {
            was_damaged = !header.is_key && known.iter().any(|known| known.is_damaged);
        }
        let result = result.map_err(|(done, error)| {
            missing = columns * rows - done;
            if let Some([last, _]) = &self.known {
                fill_in(&mut picture, &last.picture, done);
            }
            error
        });
        let last = Known {
            picture: Arc::new(picture),
            is_damaged: was_damaged || missing > 0,
        };
        let golden = match self.known.take() {
            Some([_, golden]) if !header.is_golden => golden,
            _ => last.clone(),
        };
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = header.is_key;
        info.missing_macroblocks = missing;
        info.is_damaged = last.is_damaged;
        output.show(Frame {
            samples: Samples::Bytes(last.picture.clone()),
            info,
        });
        self.known = Some([last, golden]);
        result
    }

    fn reset(&mut self) {
        self.known = None;
    }
}
