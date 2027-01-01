//! AVS3 (IEEE 1857.10), the third video format of the Chinese Audio Video Standard.

mod arithmetic;
mod block;
mod filter;
mod intra;
mod motion;
#[cfg(test)]
mod random;
mod residue;
mod transform;
mod vectors;

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::avs::residue::{read_number, read_signed};
use crate::avs::unescape;
use crate::avs2::{read_factors, read_luma_factors, unescape_slice};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};
use crate::startcode::sections;
use arithmetic::{Arithmetic, Contexts};
use block::{Canvas, Patch, Reference, Room, Scene};
use filter::Settings;
use residue::Matrices;

// Start codes. Patches have their number.
const LAST_PATCH: u8 = 0x8e;
const SEQUENCE: u8 = 0xb0;
const END: u8 = 0xb1;
const INTRA_PICTURE: u8 = 0xb3;
const EXTENSION: u8 = 0xb5;
const INTER_PICTURE: u8 = 0xb6;

/// How many pictures before this one others are in the stream.
type Distances = Vec<i32>;

fn read_distances(bits: &mut BitReader, most: u32) -> Result<Distances> {
    let count = read_number(bits)?;
    if count > most {
        return Err(Error::Invalid("the references"));
    }
    let mut last = 0;
    (0..count)
        .map(|index| {
            let more = read_number(bits)?;
            if more > 255 {
                return Err(Error::Invalid("the references"));
            }
            let is_negative = (more > 0 || index == 0) && bits.flag();
            last += if is_negative {
                -(more as i32)
            } else {
                more as i32
            };
            Ok(last)
        })
        .collect()
}

/// What applies to the whole video.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    width: usize,
    height: usize,
    /// For each sample.
    bits: u32,
    /// The same for samples that are in the stream as they are.
    raw_bits: u32,
    /// The logarithm of the size of the largest blocks.
    tree_size: u32,
    is_progressive: bool,
    has_fields: bool,
    /// Whether all pictures are shown in the order of the stream.
    low_delay: bool,
    /// How many pictures later than in the stream they are shown.
    delay: u32,
    aspect_code: u32,
    /// The part that should be shown, which only matters for the shape of the pixels.
    display_size: Option<(u32, u32)>,
    color: Color,
    has_layers: bool,
    most_references: u32,
    /// Whether the second list of references has its own number.
    has_second_index: bool,
    /// Lists of references that pictures can name by their number.
    lists: [Vec<Distances>; 2],
    /// How many references are used if the picture does not say it.
    reference_counts: [u32; 2],
    /// The logarithm of how much longer than wide blocks can be.
    most_ratio: u32,
    most_splits: u32,
    // Logarithms of sizes: of blocks that are not divided into quarters, and the largest ones
    // that are divided into two parts and into four others.
    least_quarters: u32,
    most_halves: u32,
    most_sides: u32,
    /// Weights for the quantizer, if it has some.
    matrices: Option<Matrices>,
    has_second_transform: bool,
    has_offsets: bool,
    has_adaptive_filter: bool,
    has_affine: bool,
    /// Whether two vectors can be opposites.
    has_symmetric: bool,
    /// Whether samples can be in the stream as they are.
    has_raw: bool,
    has_precision: bool,
    /// How many earlier motions are kept.
    history_size: usize,
    /// Whether blocks can have nearly the motion of their neighbours.
    has_near_motion: bool,
    has_history_vectors: bool,
    has_edge_filter: bool,
    has_chroma_from_luma: bool,
    /// The logarithm of the largest intra blocks that have parts.
    most_parts: u32,
    has_split_transforms: bool,
    crosses_patches: bool,
    /// How many rows of the largest blocks a patch has.
    patch_rows: usize,
}

impl Sequence {
    fn parse(bits: &mut BitReader) -> Result<Sequence> {
        let profile = bits.take(8);
        if !matches!(profile, 0x20 | 0x22) {
            return Err(Error::Unsupported("AVS3 with other profiles than Baseline"));
        }
        bits.skip(8); // Level.
        let is_progressive = bits.flag();
        let has_fields = bits.flag();
        if bits.take(2) != 0 {
            return Err(Error::Unsupported("AVS3 with library pictures"));
        }
        bits.skip(1);
        let width = bits.take(14) as usize;
        bits.skip(1);
        let height = bits.take(14) as usize;
        let chroma = bits.take(2);
        let raw_precision = bits.take(3);
        let precision = if profile == 0x22 { bits.take(3) } else { 1 };
        bits.skip(1);
        let aspect_code = bits.take(4);
        // Frame rate and bit rate, with markers around their parts.
        bits.skip(4 + 1 + 18 + 1 + 12);
        let low_delay = bits.flag();
        let has_layers = bits.flag();
        bits.skip(1 + 18 + 1); // The size of the buffer.
        let most_references = bits.take(4) + 1;
        let has_second_index = bits.flag();
        let is_same = bits.flag();
        bits.skip(1);
        let mut read_lists = || {
            let count = read_number(bits)?;
            if count > 64 {
                return Err(Error::Invalid("the references"));
            }
            (0..count)
                .map(|_| read_distances(bits, most_references))
                .collect::<Result<Vec<_>>>()
        };
        let first = read_lists()?;
        let second = match is_same {
            true => first.clone(),
            false => read_lists()?,
        };
        let reference_counts = [read_number(bits)? + 1, read_number(bits)? + 1];
        let tree_size = bits.take(3) + 2;
        let least_size = bits.take(2);
        let most_ratio = bits.take(2) + 2;
        let most_splits = bits.take(3) + 6;
        let least_quarters = bits.take(3) + 2;
        let most_halves = bits.take(3) + 2;
        let most_sides = bits.take(2) + 3;
        bits.skip(1);
        let matrices = match bits.flag() {
            true if bits.flag() => Some(read_matrices(bits)?),
            true => Some(DEFAULT_MATRICES),
            false => None,
        };
        let [
            has_second_transform,
            has_offsets,
            has_adaptive_filter,
            has_affine,
            has_symmetric,
            has_raw,
            has_precision,
        ] = [(); 7].map(|()| bits.flag());
        let history_size = bits.take(4) as usize;
        let has_near_motion = bits.flag();
        let has_history_vectors = has_precision && history_size > 0 && bits.flag();
        let has_edge_filter = bits.flag();
        let has_chroma_from_luma = bits.flag();
        bits.skip(1);
        let most_parts = if bits.flag() { bits.take(2) + 4 } else { 0 };
        let has_split_transforms = bits.flag();
        let delay = if low_delay { 0 } else { bits.take(5) };
        let crosses_patches = bits.flag();
        bits.skip(1); // Whether vectors of other pictures stay in the patch.
        let is_uniform = bits.take(2) == 3;
        bits.skip(1);
        let patch_columns = read_number(bits)? as usize + 1;
        let patch_rows = read_number(bits)? as usize + 1;
        bits.check()?;
        check_size(width, height)?;
        if least_size != 0
            || !(5..=7).contains(&tree_size)
            || history_size > 8
            || reference_counts.iter().any(|&count| count > 15)
            || (has_raw && raw_precision > precision)
        {
            return Err(Error::Invalid("the sequence header"));
        }
        if chroma != 1 {
            return Err(Error::Unsupported("AVS3 with other than 4:2:0"));
        }
        if !(1..=2).contains(&precision) || raw_precision == 0 {
            return Err(Error::Unsupported("AVS3 with more than 10 bits"));
        }
        if !is_uniform || patch_columns < width.next_multiple_of(8).div_ceil(1 << tree_size) {
            return Err(Error::Unsupported("AVS3 with patches side by side"));
        }
        Ok(Sequence {
            width,
            height,
            bits: 6 + 2 * precision,
            raw_bits: 6 + 2 * raw_precision,
            tree_size,
            is_progressive,
            has_fields,
            low_delay,
            delay,
            aspect_code,
            display_size: None,
            color: Color::default(),
            has_layers,
            most_references,
            has_second_index,
            lists: [first, second],
            reference_counts,
            most_ratio,
            most_splits,
            least_quarters,
            most_halves,
            most_sides,
            matrices,
            has_second_transform,
            has_offsets,
            has_adaptive_filter,
            has_affine,
            has_symmetric,
            has_raw,
            has_precision,
            history_size,
            has_near_motion,
            has_history_vectors,
            has_edge_filter,
            has_chroma_from_luma,
            most_parts,
            has_split_transforms,
            crosses_patches,
            patch_rows,
        })
    }

    /// Reads what follows the sequence header.
    fn extend(&mut self, bits: &mut BitReader) {
        if let Some((color, size)) = crate::avs::read_display(bits) {
            self.color = color;
            self.display_size = size;
        }
    }

    fn pixel_aspect(&self) -> Option<(u32, u32)> {
        let whole = (self.width as u32, self.height as u32);
        crate::avs::pixel_aspect(self.aspect_code, self.display_size.unwrap_or(whole))
    }

    /// The size of whole blocks, in samples.
    fn whole_size(&self) -> (usize, usize) {
        (
            self.width.next_multiple_of(8),
            self.height.next_multiple_of(8),
        )
    }
}

/// Weights for the quantizer if the stream has none of its own.
#[rustfmt::skip]
const DEFAULT_MATRICES: Matrices = Matrices {
    small: [64, 64, 64, 68, 64, 64, 68, 72, 64, 68, 76, 80, 72, 76, 84, 96],
    large: [
        64, 64, 64, 64, 68, 68, 72, 76, 64, 64, 64, 68, 72, 76, 84, 92,
        64, 64, 68, 72, 76, 80, 88, 100, 64, 68, 72, 80, 84, 92, 100, 112,
        68, 72, 80, 84, 92, 104, 112, 128, 76, 80, 84, 92, 104, 116, 132, 152,
        96, 100, 104, 116, 124, 140, 164, 188, 104, 108, 116, 128, 152, 172, 192, 216,
    ],
};

/// Six weights, and where each of them is used in the four models.
const DEFAULT_WEIGHTS: [[i32; 6]; 2] = [[67, 71, 71, 80, 80, 106], [64, 49, 53, 58, 58, 64]];
#[rustfmt::skip]
const LARGE_MODELS: [[u8; 64]; 4] = [
    [
        0, 0, 0, 4, 4, 4, 5, 5, 0, 0, 3, 3, 3, 3, 5, 5, 0, 3, 2, 2, 1, 1, 5, 5, 4, 3, 2, 2, 1, 5, 5, 5,
        4, 3, 1, 1, 5, 5, 5, 5, 4, 3, 1, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    ],
    [
        0, 0, 0, 4, 4, 4, 5, 5, 0, 0, 4, 4, 4, 4, 5, 5, 0, 3, 2, 2, 2, 1, 5, 5, 3, 3, 2, 2, 1, 5, 5, 5,
        3, 3, 2, 1, 5, 5, 5, 5, 3, 3, 1, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    ],
    [
        0, 0, 0, 4, 4, 3, 5, 5, 0, 0, 4, 4, 3, 2, 5, 5, 0, 4, 4, 3, 2, 1, 5, 5, 4, 4, 3, 2, 1, 5, 5, 5,
        4, 3, 2, 1, 5, 5, 5, 5, 3, 2, 1, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    ],
    [
        0, 0, 0, 3, 2, 1, 5, 5, 0, 0, 4, 3, 2, 1, 5, 5, 0, 4, 4, 3, 2, 1, 5, 5, 3, 3, 3, 3, 2, 5, 5, 5,
        2, 2, 2, 2, 5, 5, 5, 5, 1, 1, 1, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    ],
];
const SMALL_MODELS: [[u8; 16]; 4] = [
    [0, 4, 3, 5, 4, 2, 1, 5, 3, 1, 1, 5, 5, 5, 5, 5],
    [0, 4, 4, 5, 3, 2, 2, 5, 3, 2, 1, 5, 5, 5, 5, 5],
    [0, 4, 3, 5, 4, 3, 2, 5, 3, 2, 1, 5, 5, 5, 5, 5],
    [0, 3, 1, 5, 3, 4, 2, 5, 1, 2, 2, 5, 5, 5, 5, 5],
];

fn read_matrices(bits: &mut BitReader) -> Result<Matrices> {
    let mut matrices = DEFAULT_MATRICES;
    for weight in matrices.small.iter_mut().chain(&mut matrices.large) {
        let number = read_number(bits)?;
        *weight = check_weight(i64::from(number))?;
    }
    Ok(matrices)
}

fn check_weight(number: i64) -> Result<u8> {
    match u8::try_from(number) {
        Ok(number @ 1..) => Ok(number),
        _ => Err(Error::Invalid("the weights of the quantizer")),
    }
}

/// Reads the weights of a picture.
fn read_picture_matrices(bits: &mut BitReader, sequence: &Matrices) -> Result<Matrices> {
    match bits.take(2) {
        0 => Ok(sequence.clone()),
        1 => {
            bits.skip(1);
            let kind = bits.take(2);
            let model = bits.take(2) as usize;
            let mut weights = [0; 6];
            let defaults = DEFAULT_WEIGHTS[usize::from(kind != 1)];
            for (weight, default) in weights.iter_mut().zip(defaults) {
                let difference = if kind == 0 { 0 } else { read_signed(bits)? };
                *weight = check_weight(i64::from(default) + i64::from(difference))?;
            }
            Ok(Matrices {
                small: SMALL_MODELS[model].map(|at| weights[usize::from(at)]),
                large: LARGE_MODELS[model].map(|at| weights[usize::from(at)]),
            })
        }
        2 => read_matrices(bits),
        _ => Err(Error::Invalid("the weights of the quantizer")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureKind {
    Intra,
    P,
    B,
}

/// What applies to one picture.
#[derive(Debug, Clone)]
struct Header {
    kind: PictureKind,
    /// Its number in the stream. It starts again after 255.
    number: u8,
    /// How much later it is shown than it could be.
    delay: u32,
    /// The pictures that are still needed, and how many of them this picture uses.
    lists: [Distances; 2],
    used: [usize; 2],
    is_progressive: bool,
    top_first: bool,
    repeats_field: bool,
    /// Whether the quantizer stays the same everywhere.
    has_fixed_quantizer: bool,
    quantizer: u8,
    matrices: Option<Matrices>,
    has_large_parts: bool,
    settings: Settings,
}

impl Header {
    fn parse(bits: &mut BitReader, code: u8, sequence: &Sequence) -> Result<Header> {
        if code == INTER_PICTURE {
            bits.skip(1); // Whether decoding could start before this picture.
        }
        bits.skip(32); // How full the buffer is.
        let kind = if code == INTER_PICTURE {
            match bits.take(2) {
                1 => PictureKind::P,
                2 => PictureKind::B,
                _ => return Err(Error::Invalid("the kind of a picture")),
            }
        } else {
            if bits.flag() {
                bits.skip(24); // The time of day.
            }
            PictureKind::Intra
        };
        let number = bits.take(8) as u8;
        if sequence.has_layers {
            bits.skip(3);
        }
        // With a low delay it says how often the buffer is checked.
        let delay = read_number(bits)?;
        let delay = if sequence.low_delay { 0 } else { delay };
        let is_progressive = bits.flag();
        let is_frame = is_progressive || bits.flag();
        let (top_first, repeats_field) = (bits.flag(), bits.flag());
        if sequence.has_fields {
            bits.skip(2);
        }
        let (lists, used) = Self::read_lists(bits, kind, sequence)?;
        let has_fixed_quantizer = bits.flag();
        let quantizer = bits.take(7) as u8;
        if kind == PictureKind::P || (kind == PictureKind::B && !is_frame) {
            bits.skip(1);
        }
        let edges = match bits.flag() {
            true => None,
            false if bits.flag() => Some([read_signed(bits)?, read_signed(bits)?]),
            false => Some([0; 2]),
        };
        let chroma_quantizers = match bits.flag() {
            true => [0; 2],
            false => [read_signed(bits)?, read_signed(bits)?],
        };
        let mut numbers = edges.iter().flatten().chain(&chroma_quantizers);
        if delay > 63 || numbers.any(|number| number.abs() > 64) {
            return Err(Error::Invalid("the picture header"));
        }
        let matrices = match &sequence.matrices {
            Some(matrices) if bits.flag() => Some(read_picture_matrices(bits, matrices)?),
            _ => None,
        };
        let (mut luma, mut chroma) = (None, [None; 2]);
        if sequence.has_adaptive_filter {
            let [has_luma, has_cb, has_cr] = [(); 3].map(|()| bits.flag());
            if has_luma {
                luma = Some(read_luma_factors(bits)?);
            }
            for (factors, has) in chroma.iter_mut().zip([has_cb, has_cr]) {
                if has {
                    *factors = Some(read_factors(bits)?);
                }
            }
        }
        let has_large_parts = kind != PictureKind::Intra && sequence.has_affine && bits.flag();
        bits.check()?;
        check_quantizer(quantizer, sequence)?;
        Ok(Header {
            kind,
            number,
            delay,
            lists,
            used,
            is_progressive,
            top_first,
            repeats_field,
            has_fixed_quantizer,
            quantizer,
            matrices,
            has_large_parts,
            settings: Settings {
                edges,
                luma,
                chroma,
                crosses_patches: sequence.crosses_patches,
                chroma_quantizers,
                tree_size: sequence.tree_size,
                bits: sequence.bits,
            },
        })
    }

    /// Reads which pictures are needed, and how many of both lists are used.
    fn read_lists(
        bits: &mut BitReader,
        kind: PictureKind,
        sequence: &Sequence,
    ) -> Result<([Distances; 2], [usize; 2])> {
        let mut lists = [Vec::new(), Vec::new()];
        let (mut is_known, mut index) = (false, 0);
        for (number, list) in lists.iter_mut().enumerate() {
            let known = &sequence.lists[number];
            let has_index = number == 0 || sequence.has_second_index;
            if has_index {
                is_known = bits.flag();
            }
            if !is_known {
                *list = read_distances(bits, sequence.most_references)?;
                continue;
            }
            if has_index {
                index = if known.len() > 1 {
                    read_number(bits)?
                } else {
                    0
                };
            }
            let known = known.get(index as usize);
            *list = known.ok_or(Error::Invalid("the references"))?.clone();
        }
        let mut used = [0; 2];
        if kind != PictureKind::Intra {
            used = sequence.reference_counts.map(|count| count as usize);
            let count = if kind == PictureKind::B { 2 } else { 1 };
            used[count..].fill(0);
            if bits.flag() {
                for used in &mut used[..count] {
                    *used = read_number(bits)? as usize + 1;
                }
            }
        }
        match lists
            .iter()
            .zip(used)
            .all(|(list, used)| used <= list.len())
        {
            true => Ok((lists, used)),
            false => Err(Error::Invalid("the references")),
        }
    }
}

fn check_quantizer(quantizer: u8, sequence: &Sequence) -> Result<()> {
    match u32::from(quantizer) < 64 + 8 * (sequence.bits - 8) {
        true => Ok(()),
        false => Err(Error::Invalid("a quantizer")),
    }
}

/// Pictures for one kind of samples.
#[derive(Clone)]
struct Pictures<S> {
    /// With their numbers.
    references: Vec<(i64, Arc<Reference<S>>)>,
    is_damaged: Vec<i64>,
}

/// The references of one picture, for both lists.
type References<S> = [Vec<Arc<Reference<S>>>; 2];

impl<S: Sample + Send + Sync> Pictures<S> {
    const fn new() -> Pictures<S> {
        Pictures {
            references: Vec::new(),
            is_damaged: Vec::new(),
        }
    }

    /// Finds the pictures that are used. Returns also whether all are there.
    fn find(&self, header: &Header, number: i64) -> Result<(References<S>, bool)> {
        let mut is_fine = true;
        let mut lists = [Vec::new(), Vec::new()];
        for ((found, list), used) in lists.iter_mut().zip(&header.lists).zip(header.used) {
            for &distance in &list[..used] {
                let wanted = number - i64::from(distance);
                let (other, reference) = self
                    .references
                    .iter()
                    .min_by_key(|(other, _)| (other - wanted).abs())
                    .ok_or(Error::Missing("a picture to predict from"))?;
                is_fine &= *other == wanted && !self.is_damaged.contains(other);
                found.push(Arc::clone(reference));
            }
        }
        Ok((lists, is_fine))
    }

    /// Forgets the pictures that the lists do not have.
    fn clean(&mut self, header: &Header, number: i64) {
        let is_needed = |other: i64| {
            let mut distances = header.lists.iter().flatten();
            distances.any(|&distance| number - i64::from(distance) == other)
        };
        // In a damaged stream the last one may take the place of others.
        let last = self.references.last().map(|(number, _)| *number);
        self.references
            .retain(|(other, _)| is_needed(*other) || Some(*other) == last);
        self.is_damaged
            .retain(|other| is_needed(*other) || Some(*other) == last);
    }
}

#[derive(Clone)]
pub(crate) struct Decoder {
    sequence: Option<Sequence>,
    bytes: Pictures<u8>,
    words: Pictures<u16>,
    /// The number of the last picture.
    last: Option<i64>,
    /// Frames that are not shown yet, by their place in time.
    waiting: BTreeMap<i64, Frame>,
    threads: usize,
}

/// A picture with its patches.
struct Parts<'a> {
    code: u8,
    header: &'a [u8],
    patches: Vec<(u8, &'a [u8])>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            sequence: None,
            bytes: Pictures::new(),
            words: Pictures::new(),
            last: None,
            waiting: BTreeMap::new(),
            threads,
        }
    }

    fn read_sequence(&mut self, data: &[u8], output: &mut Output) -> Result<()> {
        let data = unescape(data);
        let mut sequence = Sequence::parse(&mut BitReader::new(&data))?;
        if let Some(old) = &self.sequence {
            if (old.width, old.height, old.bits) == (sequence.width, sequence.height, sequence.bits)
            {
                // The extension may follow only once.
                (sequence.color, sequence.display_size) = (old.color, old.display_size);
            } else {
                self.finish(output);
                self.reset();
            }
        }
        self.sequence = Some(sequence);
        Ok(())
    }

    /// Decodes a picture from its header and its patches.
    fn decode_picture(
        &mut self,
        parts: &Parts,
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let sequence = self.sequence.as_ref();
        let sequence = sequence.ok_or(Error::Missing("a sequence header"))?;
        let data = unescape(parts.header);
        let header = Header::parse(&mut BitReader::new(&data), parts.code, sequence)?;
        // The numbers go on after 255.
        let mut number = i64::from(header.number);
        if let Some(last) = self.last {
            number += last & !255;
            number += if number < last { 256 } else { 0 };
        }
        self.last = Some(number);
        let time = number + i64::from(header.delay) - i64::from(sequence.delay);
        let mut info = FrameInfo::new(sequence.width, sequence.height, timestamp);
        info.bit_depth = sequence.bits as u8;
        info.pixel_aspect = sequence.pixel_aspect();
        info.color = sequence.color;
        info.is_key = header.kind == PictureKind::Intra;
        info.interlaced = (!header.is_progressive).then_some(match header.top_first {
            true => FieldOrder::TopFirst,
            false => FieldOrder::BottomFirst,
        });
        info.extra_fields = match (header.repeats_field, sequence.is_progressive) {
            (false, _) => 0,
            (true, false) => 1,
            // Then these two say how many whole frames to add.
            (true, true) if header.top_first => 4,
            (true, true) => 2,
        };
        let task = Task {
            sequence,
            header: &header,
            number,
            time,
            threads: self.threads,
        };
        let (samples, result) = if sequence.bits == 8 {
            let (picture, result) = task.run(&mut self.bytes, parts, &mut info)?;
            (Samples::Bytes(picture), result)
        } else {
            let (picture, result) = task.run(&mut self.words, parts, &mut info)?;
            (Samples::Words(picture), result)
        };
        let ready = number - i64::from(sequence.delay);
        self.show(time, Frame { samples, info }, ready, output);
        result
    }

    /// Shows all frames up to a time.
    fn show(&mut self, mut time: i64, frame: Frame, ready: i64, output: &mut Output) {
        // Only damaged streams have two at the same time.
        while self.waiting.contains_key(&time) {
            time += 1;
        }
        self.waiting.insert(time, frame);
        while let Some(entry) = self.waiting.first_entry()
            && *entry.key() <= ready
        {
            let frame = entry.remove();
            self.pass_on(frame, output);
        }
    }

    fn pass_on(&mut self, mut frame: Frame, output: &mut Output) {
        if output.has_decoding_times {
            // The earliest time that is left belongs to this frame.
            for other in self.waiting.values_mut() {
                if other.info.timestamp < frame.info.timestamp {
                    std::mem::swap(&mut other.info.timestamp, &mut frame.info.timestamp);
                }
            }
        }
        output.show(frame);
    }
}

/// Decodes one picture.
struct Task<'a> {
    sequence: &'a Sequence,
    header: &'a Header,
    number: i64,
    time: i64,
    threads: usize,
}

impl Task<'_> {
    fn run<S: Sample + Send + Sync>(
        &self,
        pictures: &mut Pictures<S>,
        parts: &Parts,
        info: &mut FrameInfo,
    ) -> Result<(Arc<Picture<S>>, Result<()>)> {
        let (sequence, header) = (self.sequence, self.header);
        let (references, is_fine) = pictures.find(header, self.number)?;
        pictures.clean(header, self.number);
        let mut distances = [0, 1].map(|list: usize| {
            let distance = |reference: &Arc<Reference<S>>| match i32::from(
                (self.time - reference.time) as i16,
            ) {
                0 => 1,
                distance => distance,
            };
            references[list].iter().map(distance).collect::<Vec<_>>()
        });
        let scene = Scene {
            sequence,
            kind: header.kind,
            references: &references,
            distances: &distances,
            chroma_quantizers: header.settings.chroma_quantizers,
            matrices: header.matrices.as_ref(),
            has_edges: header.settings.edges.is_some(),
            is_filtered: [
                header.settings.luma.is_some(),
                header.settings.chroma[0].is_some(),
                header.settings.chroma[1].is_some(),
            ],
            has_large_parts: header.has_large_parts,
        };
        let (width, height) = sequence.whole_size();
        let gray = S::from_word(1 << (sequence.bits - 1));
        let picture = Picture::new(width, height, ChromaFormat::Yuv420, 3, gray)?;
        let mut canvas = Canvas::new(picture, sequence.tree_size);
        let result = self.decode_patches(&scene, &mut canvas, &parts.patches);
        let last = pictures.references.last().map(|(_, last)| last);
        let source = references[0].first().or(last);
        let missing: Vec<usize> = (0..canvas.trees.len())
            .filter(|&tree| !canvas.is_done[tree])
            .collect();
        for &tree in &missing {
            let source = source.map(|source| &*source.picture);
            canvas.replace(tree, sequence.tree_size, source);
        }
        let size = 1 << (sequence.tree_size - 4);
        info.missing_macroblocks = missing.len() * size * size;
        info.is_damaged = !is_fine || !missing.is_empty();
        filter::filter(&mut canvas, &header.settings, self.threads);

        let picture = Arc::new(canvas.picture);
        let reference = Reference {
            picture: Arc::clone(&picture),
            motion: canvas.map.motion,
            distances: std::mem::take(&mut distances[0]),
            time: self.time,
        };
        pictures.references.push((self.number, Arc::new(reference)));
        if info.is_damaged {
            pictures.is_damaged.push(self.number);
        }
        Ok((picture, result))
    }

    fn decode_patches<S: Sample + Send + Sync>(
        &self,
        scene: &Scene<S>,
        canvas: &mut Canvas<S>,
        patches: &[(u8, &[u8])],
    ) -> Result<()> {
        let mut result = Ok(());
        let sequence = self.sequence;
        let (width, height) = sequence.whole_size();
        let size = 1 << sequence.tree_size;
        let (columns, rows) = (width.div_ceil(size), height.div_ceil(size));
        let mut patches = patches.to_vec();
        patches.sort_by_key(|(number, _)| *number);
        patches.dedup_by_key(|(number, _)| *number);
        let mut room = Room::new();
        for (number, data) in patches {
            let first = usize::from(number) * sequence.patch_rows;
            if first >= rows {
                result = result.and(Err(Error::Invalid("the place of a patch")));
                continue;
            }
            let data = unescape_slice(number, data);
            let mut bits = BitReader::new(&data);
            let (mut quantizer, mut has_differences) = (self.header.quantizer, false);
            if !self.header.has_fixed_quantizer {
                has_differences = !bits.flag();
                quantizer = bits.take(7) as u8;
            }
            let has_offsets = [(); 3].map(|()| sequence.has_offsets && bits.flag());
            if let Err(error) = bits.check().and(check_quantizer(quantizer, sequence)) {
                result = result.and(Err(error));
                continue;
            }
            // What is known about other patches does not count.
            canvas.map.units.fill(vectors::MISSING);
            let start = bits.position().div_ceil(8);
            #[cfg(test)]
            random::REACHED.set(start);
            let coder = match Arithmetic::new(&data, start) {
                Ok(coder) => coder,
                Err(error) => {
                    result = result.and(Err(error));
                    continue;
                }
            };
            let mut patch = Patch {
                scene,
                canvas: &mut *canvas,
                coder,
                contexts: Box::new(Contexts::new()),
                number,
                quantizer: quantizer.into(),
                has_differences,
                had_difference: false,
                has_offsets,
                history: Vec::new(),
                room,
            };
            let end = (first + sequence.patch_rows).min(rows);
            for tree in first * columns..end * columns {
                if let Err(error) = patch.read_tree(tree % columns, tree / columns) {
                    result = result.and(Err(error));
                    break;
                }
                let is_last = patch.coder.rare_bit();
                if is_last != (tree + 1 == end * columns) {
                    // Some streams do not say it at the end of the picture.
                    if is_last || end < rows {
                        result = result.and(Err(Error::Invalid("the end of a patch")));
                    }
                    break;
                }
            }
            #[cfg(test)]
            random::REACHED.set(patch.coder.next_byte());
            room = patch.room;
        }
        match canvas.is_done.iter().all(|is_done| *is_done) {
            true => result,
            false => result.and(Err(Error::Missing("a part of a picture"))),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // Only the headers are needed, and some containers have other data here.
        self.decode(config, None, &mut Output::default())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        let mut picture: Option<Parts> = None;
        for section in sections(data) {
            if let (0..=LAST_PATCH, Some(picture)) = (section.code, &mut picture) {
                picture.patches.push((section.code, section.data));
            }
            if matches!(section.code, SEQUENCE | END | INTRA_PICTURE | INTER_PICTURE)
                && let Some(picture) = picture.take()
            {
                result = result.and(self.decode_picture(&picture, timestamp, output));
            }
            match section.code {
                SEQUENCE => result = result.and(self.read_sequence(section.data, output)),
                EXTENSION if picture.is_none() => {
                    if let Some(sequence) = &mut self.sequence {
                        sequence.extend(&mut BitReader::new(section.data));
                    }
                }
                INTRA_PICTURE | INTER_PICTURE => {
                    picture = Some(Parts {
                        code: section.code,
                        header: section.data,
                        patches: Vec::new(),
                    });
                }
                _ => {}
            }
        }
        match picture {
            Some(picture) => result.and(self.decode_picture(&picture, timestamp, output)),
            None => result,
        }
    }

    fn finish(&mut self, output: &mut Output) {
        while let Some((_, frame)) = self.waiting.pop_first() {
            self.pass_on(frame, output);
        }
    }

    fn reset(&mut self) {
        self.bytes = Pictures::new();
        self.words = Pictures::new();
        self.last = None;
        self.waiting.clear();
    }
}

/// Where the packets of a raw stream start.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    crate::avs::packet_starts(stream)
}
