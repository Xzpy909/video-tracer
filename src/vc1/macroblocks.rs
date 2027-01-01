//! Decodes the macroblocks of a slice.

use std::sync::OnceLock;

use super::coefficients::{Coefficients, Splits};
use super::filter::{Filter, Lines, smooth_edge};
use super::headers::{Kind, PictureHeader, QuantizerChanges, Sequence, Structure, zero_to_two};
use super::predict::{Position, Predictor, Target, Vector, halve};
use super::tables::{self, FrameMode, Vectors, codes, split};
use super::transform;
use super::vectors::{Difference, Direct, Grid, Place, Scope, middle, part};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::idct::Block;
use crate::vlc::Vlc;

/// What others need to know about a macroblock: its neighbors, the filter, and B
/// pictures that take vectors from it. Fields with six values have one for each block:
/// four for luma, Cb and Cr.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Macroblock {
    pub quantizer: u8,
    /// Whether the quantizer is another one than that of the picture.
    pub has_own_quantizer: bool,
    /// The blocks that are not predicted from other pictures. The first one is bit 0.
    pub intra: u8,
    /// Whether the edges of its intra blocks are smoothed.
    pub is_smooth: bool,
    /// Whether the blocks have the rows of one field each.
    pub field_transform: bool,
    /// In interlaced frames, whether each field has its own vectors.
    pub field_vectors: bool,
    /// The luma blocks that have coefficients in I pictures. The first one is bit 0.
    pattern: u8,
    /// The first coefficients of intra blocks before they are scaled.
    dc: [i16; 6],
    /// Vectors for the luma blocks, forward and backward. P pictures have in the second
    /// ones what B pictures can take from them.
    pub vectors: [[Vector; 4]; 2],
    /// For fields, whether these point to the field with the other parity.
    pub opposite: [u8; 2],
    pub chroma_vector: Vector,
    pub is_chroma_opposite: bool,
    /// The quarters of blocks that have coefficients, with four bits for each block.
    pub coded: u32,
    /// How the blocks are divided.
    pub splits: [u8; 6],
}

const ALL_BLOCKS: u8 = 63;
const ALL_LUMA: u8 = 15;

/// The picture that a B picture can take vectors from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Colocated<'a> {
    /// The macroblocks of a frame, or of its two fields in the order of the stream.
    pub macroblocks: &'a [Vec<Macroblock>; 2],
    pub structure: Structure,
}

/// What is the same for all slices of a picture.
pub(super) struct Context<'a> {
    pub sequence: &'a Sequence,
    pub predictor: Predictor<'a>,
    pub colocated: Option<Colocated<'a>>,
    /// Rows of macroblocks in the picture.
    pub rows: usize,
}

/// A part of a picture that is decoded on its own.
pub(super) struct Slice<'a> {
    pub header: &'a PictureHeader,
    pub bits: BitReader<'a>,
    /// The samples of its rows.
    pub planes: [Lines<'a>; 3],
    pub first_row: usize,
    pub rows: usize,
    /// What came out of it.
    pub macroblocks: Vec<Macroblock>,
    pub missing: usize,
    pub error: Option<Error>,
}

impl Slice<'_> {
    pub fn decode(&mut self, context: &Context) {
        let columns = context.sequence.columns();
        let header = self.header;
        let has_smoothing = header.kind != Kind::B
            && context.sequence.overlap
            && !matches!(header.smooth, super::bitplane::Bitplane::All(false));
        let mut predictor = context.predictor;
        predictor.bicubic = header.bicubic;
        predictor.rounds_down = header.frame.rounds_down;
        let mut decoder = Decoder {
            context,
            predictor,
            header,
            bits: self.bits.clone(),
            planes: &mut self.planes,
            first_row: self.first_row,
            grid: Grid {
                macroblocks: vec![Macroblock::default(); columns * self.rows],
                columns,
            },
            coefficients: Coefficients::new(header),
            edges: [0, 1].map(|_| vec![[[0; 16]; 6]; columns]),
            residuals: has_smoothing.then(|| Residuals::new(columns, self.rows)),
        };
        let count = columns * self.rows;
        #[cfg(test)]
        let is_done = decoder.find_bits(count);
        #[cfg(not(test))]
        let is_done = false;
        for index in (0..count).filter(|_| !is_done) {
            if index % columns == 0 {
                decoder.edges.swap(0, 1);
            }
            let decoded = decoder.macroblock(decoder.place(index));
            if let Err(error) = decoded.and_then(|()| decoder.bits.check()) {
                self.error = Some(error);
                self.missing = count - index;
                for index in index..count {
                    decoder.conceal(decoder.place(index));
                }
                break;
            }
        }
        decoder.finish_smoothing();
        let end = decoder.bits.position();
        self.macroblocks = decoder.grid.macroblocks;
        self.bits.back_to(end);
        if context.sequence.loop_filter {
            let planes = self.planes.each_mut().map(|plane| Lines {
                samples: &mut *plane.samples,
                stride: plane.stride,
            });
            let mut filter = Filter {
                planes,
                macroblocks: &self.macroblocks,
                columns,
                kind: header.kind,
                structure: header.frame.structure,
                quantizer: header.quantizer,
            };
            filter.run();
        }
    }
}

/// What intra blocks add to gray, before their edges are smoothed.
struct Residuals {
    /// By rows of the slice, for each plane.
    planes: [Vec<i16>; 3],
    columns: usize,
}

impl Residuals {
    fn new(columns: usize, rows: usize) -> Residuals {
        let plane = |size: usize| vec![0; size * size * columns * rows];
        Residuals {
            planes: [plane(16), plane(8), plane(8)],
            columns,
        }
    }

    fn stride(&self, plane: usize) -> usize {
        self.columns * size_of(plane)
    }
}

/// Width and height of a macroblock in a plane.
fn size_of(plane: usize) -> usize {
    if plane == 0 { 16 } else { 8 }
}

/// Where a block is: the plane, and its place in the macroblock.
fn block_place(block: usize) -> (usize, usize, usize) {
    match block {
        0..4 => (0, 8 * (block & 1), 8 * (block >> 1)),
        _ => (block - 3, 0, 0),
    }
}

/// Codes for macroblocks.
struct Codes {
    patterns_i: Vlc,
    patterns_p: [Vlc; 4],
    patterns_interlaced: [Vlc; 8],
    motion: [Vlc; 4],
    motion_one_field: [Vlc; 4],
    motion_two_fields: [Vlc; 8],
    four_vectors: [Vlc; 4],
    two_vectors: [Vlc; 4],
    modes_frame: [Vlc; 4],
    modes_frame_four: [Vlc; 4],
    modes_field: [Vlc; 8],
    modes_field_four: [Vlc; 8],
}

fn all_codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    fn all<const M: usize, const N: usize>(lists: &[[(u8, u8); M]; N]) -> [Vlc; N] {
        lists.each_ref().map(|list| Vlc::new(codes(list)))
    }
    CODES.get_or_init(|| Codes {
        patterns_i: Vlc::new(codes(&tables::PATTERNS_I)),
        patterns_p: all(&tables::PATTERNS_P),
        patterns_interlaced: all(&tables::PATTERNS_INTERLACED),
        motion: all(&tables::MOTION),
        motion_one_field: all(&tables::MOTION_ONE_FIELD),
        motion_two_fields: all(&tables::MOTION_TWO_FIELDS),
        four_vectors: all(&tables::FOUR_VECTORS),
        two_vectors: all(&tables::TWO_VECTORS),
        modes_frame: all(&tables::MODES_FRAME),
        modes_frame_four: all(&tables::MODES_FRAME_FOUR),
        modes_field: all(&tables::MODES_FIELD),
        modes_field_four: all(&tables::MODES_FIELD_FOUR),
    })
}

/// What the code for a vector in a progressive picture says.
struct Motion {
    difference: Difference,
    is_intra: bool,
    has_coefficients: bool,
}

/// How a B macroblock is predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Forward,
    Backward,
    Both,
    Direct,
}

const FORWARD: usize = 0;
const BACKWARD: usize = 1;

struct Decoder<'a, 'b> {
    context: &'a Context<'a>,
    predictor: Predictor<'a>,
    header: &'a PictureHeader,
    bits: BitReader<'a>,
    planes: &'a mut [Lines<'b>; 3],
    first_row: usize,
    grid: Grid,
    coefficients: Coefficients,
    /// The first column and the first row of each block, for the row of macroblocks
    /// above and for this one.
    edges: [Vec<[[i16; 16]; 6]>; 2],
    residuals: Option<Residuals>,
}

/// A number that starts with zeros in a shorter code. `size` bits tell the rest, with
/// the sign as the last one.
fn read_signed(bits: &mut BitReader, size: u32, offset: i32) -> i32 {
    let value = bits.take(size) as i32;
    let size = (value >> 1) + offset;
    if value & 1 != 0 { -size } else { size }
}

impl Decoder<'_, '_> {
    /// While a stream is written for tests, tries other bits for each macroblock until
    /// they mean something.
    #[cfg(test)]
    fn find_bits(&mut self, count: usize) -> bool {
        use super::random;
        if !random::is_writing() {
            return false;
        }
        let mut used = Vec::new();
        for index in 0..count {
            let place = self.place(index);
            if place.column == 0 {
                self.edges.swap(0, 1);
            }
            let lengths = self.coefficients.lengths;
            loop {
                let start = self.bits.position();
                self.coefficients.lengths = lengths;
                *self.grid.current(place) = Macroblock::default();
                self.edges[1][place.column] = [[0; 16]; 6];
                let result = self.macroblock(place);
                assert!(self.bits.check().is_ok(), "more random bits are needed");
                if random::is_usable() && result.is_ok() {
                    used.push(start..self.bits.position());
                    break;
                }
            }
        }
        random::keep_used(used);
        true
    }

    fn place(&self, index: usize) -> Place {
        Place {
            column: index % self.grid.columns,
            row: index / self.grid.columns,
            first_row: self.first_row,
            rows: self.context.rows,
        }
    }

    fn position(&self, place: Place) -> Position {
        Position {
            column: place.column,
            row: place.first_row + place.row,
            first_row: place.first_row,
        }
    }

    /// The number of a macroblock in the picture.
    fn number(&self, place: Place) -> usize {
        (place.first_row + place.row) * self.grid.columns + place.column
    }

    fn macroblock(&mut self, place: Place) -> Result<()> {
        match (self.header.kind, self.header.frame.structure) {
            (Kind::I | Kind::BI, _) => self.decode_i(place),
            (Kind::P, Structure::Progressive) => self.decode_p(place),
            (Kind::P, Structure::Interlaced) => self.decode_p_in_frame(place),
            (Kind::B, Structure::Progressive) => self.decode_b(place),
            (Kind::B, Structure::Interlaced) => self.decode_b_in_frame(place),
            (Kind::P | Kind::B, Structure::Fields) => self.decode_in_field(place),
        }
    }

    /// Shows what was there before instead of a macroblock that is missing.
    fn conceal(&mut self, place: Place) {
        *self.grid.current(place) = Macroblock::default();
        for block in 0..4 {
            self.predict_block(place, block, FORWARD, [0; 2], false);
        }
        let position = self.position(place);
        let target = Target {
            direction: FORWARD,
            is_opposite: false,
        };
        self.predictor
            .chroma_of_four(self.planes, position, target, [0; 2]);
    }

    fn predict_block(
        &mut self,
        place: Place,
        block: usize,
        direction: usize,
        vector: Vector,
        is_average: bool,
    ) {
        let macroblock = *self.grid.current(place);
        let target = Target {
            direction,
            is_opposite: macroblock.opposite[direction] >> block & 1 != 0,
        };
        self.predictor.luma_block(
            self.planes,
            self.position(place),
            block,
            target,
            vector,
            macroblock.field_vectors,
            is_average,
        );
    }

    /// Predicts a macroblock that has one vector for each picture it uses.
    fn predict_whole(&mut self, place: Place, directions: &[usize]) {
        let macroblock = *self.grid.current(place);
        for (i, &direction) in directions.iter().enumerate() {
            let target = Target {
                direction,
                is_opposite: macroblock.opposite[direction] & 1 != 0,
            };
            self.predictor.macroblock(
                self.planes,
                self.position(place),
                target,
                macroblock.vectors[direction][0],
                i > 0,
            );
        }
    }

    /// Predicts all four luma blocks and one chroma block from them, and returns the
    /// vector for that.
    fn predict_four(&mut self, place: Place, direction: usize) {
        let macroblock = *self.grid.current(place);
        for block in 0..4 {
            if macroblock.intra >> block & 1 == 0 {
                let vector = macroblock.vectors[direction][block];
                self.predict_block(place, block, direction, vector, false);
            }
        }
        // Chroma comes from the field that most blocks come from.
        let opposite = macroblock.opposite[direction];
        let is_opposite = opposite.count_ones() > 2 || !self.header.two_fields && opposite != 0;
        let vector = middle(&macroblock.vectors[direction], |block| {
            macroblock.intra >> block & 1 == 0 && (opposite >> block & 1 != 0) == is_opposite
        });
        if let Some(vector) = vector {
            let target = Target {
                direction,
                is_opposite,
            };
            let position = self.position(place);
            self.predictor
                .chroma_of_four(self.planes, position, target, vector);
        }
        let macroblock = self.grid.current(place);
        let vector = vector.unwrap_or_default();
        macroblock.chroma_vector = halve(vector);
        macroblock.is_chroma_opposite = is_opposite;
        if self.header.kind == Kind::P {
            macroblock.vectors[BACKWARD] = [vector; 4];
            macroblock.opposite[BACKWARD] = if is_opposite { ALL_LUMA } else { 0 };
        }
    }

    /// Keeps what the filter and B pictures need about the one vector of a P
    /// macroblock.
    fn keep_vector(&mut self, place: Place) {
        let macroblock = self.grid.current(place);
        macroblock.chroma_vector = halve(macroblock.vectors[FORWARD][0]);
        macroblock.is_chroma_opposite = macroblock.opposite[FORWARD] != 0;
        macroblock.vectors[BACKWARD] = macroblock.vectors[FORWARD];
        macroblock.opposite[BACKWARD] = macroblock.opposite[FORWARD];
    }

    /// Reads the quantizer, where macroblocks can have their own.
    fn read_quantizer(&mut self, place: Place) -> Result<()> {
        let quantizer = self.header.quantizer;
        let bits = &mut self.bits;
        let other = match self.header.quantizer_changes {
            QuantizerChanges::None => None,
            QuantizerChanges::Edges(edges, other) => {
                let row = place.first_row + place.row;
                let at_edges = [
                    place.column == 0,
                    row == 0,
                    place.column + 1 == self.grid.columns,
                    row + 1 == place.rows,
                ];
                let is_at_edge = (0..4).any(|i| edges >> i & 1 != 0 && at_edges[i]);
                is_at_edge.then_some(other.into())
            }
            QuantizerChanges::Flag(other) => bits.flag().then_some(other.into()),
            QuantizerChanges::Any => Some(match bits.take(3) {
                7 => bits.take(5) as i32,
                difference => quantizer + difference as i32,
            }),
        };
        let macroblock = self.grid.current(place);
        macroblock.has_own_quantizer = other.is_some();
        let quantizer = other.unwrap_or(quantizer);
        if !(1..32).contains(&quantizer) {
            return Err(Error::Invalid("a quantizer is out of range"));
        }
        macroblock.quantizer = quantizer as u8;
        Ok(())
    }

    /// Reads which blocks have coefficients in P and B pictures. The first one is bit 5.
    fn read_pattern(&mut self) -> Result<u32> {
        let table = self.header.pattern_table;
        let codes = match self.header.frame.structure {
            Structure::Progressive => &all_codes().patterns_p[table],
            _ => &all_codes().patterns_interlaced[table],
        };
        Ok(codes.read(&mut self.bits)?.into())
    }

    fn read_motion(&mut self) -> Result<Motion> {
        const SIZES: [u32; 6] = [0, 2, 3, 4, 5, 8];
        const OFFSETS: [i32; 6] = [0, 1, 3, 7, 15, 31];
        let value = all_codes().motion[self.header.motion_table].read(&mut self.bits)? as usize;
        let (value, has_coefficients) = match value.checked_sub(37) {
            Some(value) => (value, true),
            None => (value, false),
        };
        let quarters = self.header.quarters;
        let mut read = |index: usize| {
            if index == 0 {
                return 0;
            }
            let less = u32::from(!quarters && index == 5);
            read_signed(&mut self.bits, SIZES[index] - less, OFFSETS[index])
        };
        let (x, y) = match value {
            0 | 36 => (0, 0),
            35 => {
                let less = u32::from(!quarters);
                let [x, y] = self.header.range.bits.map(|size| size - less);
                (self.bits.take(x) as i32, self.bits.take(y) as i32)
            }
            _ => (read(value % 6), read(value / 6)),
        };
        Ok(Motion {
            difference: Difference {
                x,
                y,
                is_other: false,
            },
            is_intra: value == 36,
            has_coefficients,
        })
    }

    /// Reads a vector in interlaced pictures.
    fn read_interlaced_motion(&mut self) -> Result<Difference> {
        const OFFSETS: [[i32; 9]; 2] = [
            [0, 1, 2, 4, 8, 16, 32, 64, 128],
            [0, 1, 3, 7, 15, 31, 63, 127, 255],
        ];
        let table = self.header.motion_table;
        let two_fields = self.header.two_fields;
        let codes = match two_fields {
            true => &all_codes().motion_two_fields[table],
            false => &all_codes().motion_one_field[table],
        };
        let bits = &mut self.bits;
        let value = usize::from(codes.read(bits)?);
        if value == if two_fields { 126 } else { 72 } {
            let [x, y] = self.header.range.bits.map(|size| bits.take(size) as i32);
            return Ok(match two_fields {
                true => Difference {
                    x,
                    y: (y + 1) >> 1,
                    is_other: y & 1 != 0,
                },
                false => Difference {
                    x,
                    y,
                    is_other: false,
                },
            });
        }
        let mut read = |size: usize, is_long: bool| match size {
            0 => 0,
            _ => {
                let more = usize::from(is_long);
                read_signed(bits, (size + more) as u32, OFFSETS[more][size])
            }
        };
        let [long_x, long_y] = self.header.range.long_differences;
        let x = read(value % 9, long_x);
        let vertical = value / 9;
        let y = read(vertical >> u32::from(two_fields), long_y);
        Ok(Difference {
            x,
            y,
            is_other: two_fields && vertical & 1 != 0,
        })
    }

    fn read_motion_if(&mut self, is_there: bool) -> Result<Difference> {
        match is_there {
            true => self.read_interlaced_motion(),
            false => Ok(Difference::default()),
        }
    }

    fn set_vector(
        &mut self,
        place: Place,
        block: usize,
        scope: Scope,
        difference: Difference,
        direction: usize,
    ) {
        let is_final = self.context.sequence.is_final;
        match self.header.frame.structure {
            Structure::Interlaced => {
                self.grid
                    .predict_in_frame(self.header, place, block, scope, difference, direction);
            }
            _ => self.grid.predict(
                &mut self.bits,
                self.header,
                is_final,
                place,
                block,
                scope,
                difference,
                direction,
            ),
        }
    }

    // The different kinds of pictures.

    fn decode_i(&mut self, place: Place) -> Result<()> {
        let number = self.number(place);
        let header = self.header;
        let index = place.row * self.grid.columns + place.column;
        let field_transform = header.field_transforms.read(&mut self.bits, number);
        let mut pattern = u32::from(all_codes().patterns_i.read(&mut self.bits)?);
        let ac_prediction = header.ac_prediction.read(&mut self.bits, number);
        let is_smooth = header.smooth.read(&mut self.bits, number);

        // Which luma blocks have coefficients is written as a difference too.
        let of = |index: Option<usize>| index.map_or(0, |i| self.grid.macroblocks[i].pattern);
        let has_left = place.column > 0;
        let above = index.checked_sub(self.grid.columns);
        let left = of(has_left.then(|| index - 1));
        let corner = of(above.filter(|_| has_left).map(|above| above - 1));
        let above = of(above);
        let mut own = 0u8;
        for block in 0..4 {
            let bit = |pattern: u8, block: usize| pattern >> block & 1;
            let (a, b, c) = match block {
                0 => (bit(left, 1), bit(corner, 3), bit(above, 2)),
                1 => (bit(own, 0), bit(above, 2), bit(above, 3)),
                2 => (bit(left, 3), bit(left, 1), bit(own, 0)),
                _ => (bit(own, 2), bit(own, 0), bit(own, 1)),
            };
            let expected = if b == c { a } else { c };
            pattern ^= u32::from(expected) << (5 - block);
            own |= ((pattern >> (5 - block) & 1) as u8) << block;
        }

        let macroblock = self.grid.current(place);
        macroblock.intra = ALL_BLOCKS;
        macroblock.pattern = own;
        macroblock.field_transform = field_transform;
        macroblock.is_smooth = is_smooth;
        self.read_quantizer(place)?;
        self.decode_blocks(place, pattern, ac_prediction, None)
    }

    fn decode_p(&mut self, place: Place) -> Result<()> {
        let number = self.number(place);
        let header = self.header;
        let has_four = header.four_vector_flags.read(&mut self.bits, number);
        let is_skipped = header.skipped.read(&mut self.bits, number);
        if has_four {
            return self.decode_p_with_four(place, is_skipped);
        }
        let mut motion = Motion {
            difference: Difference::default(),
            is_intra: false,
            has_coefficients: false,
        };
        if !is_skipped {
            motion = self.read_motion()?;
        }
        if motion.is_intra {
            return self.decode_intra_after_motion(place, motion.has_coefficients);
        }
        self.set_vector(place, 0, Scope::Macroblock, motion.difference, FORWARD);
        self.keep_vector(place);
        self.predict_whole(place, &[FORWARD]);
        self.decode_inter_blocks(place, motion.has_coefficients)
    }

    /// Decodes an intra macroblock in a progressive P or B picture.
    fn decode_intra_after_motion(&mut self, place: Place, has_coefficients: bool) -> Result<()> {
        self.start_intra(place);
        let (pattern, ac_prediction);
        match has_coefficients {
            true => {
                ac_prediction = self.bits.flag();
                pattern = self.read_pattern()?;
                self.read_quantizer(place)?;
            }
            false => {
                pattern = 0;
                self.read_quantizer(place)?;
                ac_prediction = self.bits.flag();
            }
        }
        self.decode_blocks(place, pattern, ac_prediction, None)
    }

    fn start_intra(&mut self, place: Place) {
        let is_smooth = self.residuals.is_some();
        let macroblock = self.grid.current(place);
        macroblock.intra = ALL_BLOCKS;
        macroblock.is_smooth = is_smooth;
    }

    /// Reads and adds the coefficients of a macroblock that is not intra, in a
    /// progressive picture.
    fn decode_inter_blocks(&mut self, place: Place, has_coefficients: bool) -> Result<()> {
        if !has_coefficients {
            return Ok(());
        }
        let pattern = self.read_pattern()?;
        self.read_quantizer(place)?;
        let splits = Splits::read(&mut self.bits, self.header, true)?;
        self.decode_blocks(place, pattern, false, Some(splits))
    }

    fn decode_p_with_four(&mut self, place: Place, is_skipped: bool) -> Result<()> {
        // For luma blocks, the pattern first tells which ones have a vector.
        let pattern = match is_skipped {
            true => 0,
            false => self.read_pattern()?,
        };
        let mut coded = pattern & 3;
        for block in 0..4 {
            let mut difference = Difference::default();
            if pattern >> (5 - block) & 1 != 0 {
                let motion = self.read_motion()?;
                coded |= u32::from(motion.has_coefficients) << (5 - block);
                if motion.is_intra {
                    self.grid.current(place).intra |= 1 << block;
                    continue;
                }
                difference = motion.difference;
            }
            self.set_vector(place, block, Scope::Block, difference, FORWARD);
        }
        let is_smooth = self.residuals.is_some();
        let macroblock = self.grid.current(place);
        if macroblock.intra.count_ones() >= 3 {
            macroblock.intra |= ALL_BLOCKS & !ALL_LUMA;
        }
        macroblock.is_smooth = is_smooth;
        let intra = macroblock.intra;
        self.predict_four(place, FORWARD);
        let has_inter = (0..6).any(|i| coded >> (5 - i) & 1 != 0 && intra >> i & 1 == 0);
        if intra == 0 && !has_inter {
            return Ok(());
        }
        self.read_quantizer(place)?;
        let can_predict = (0..6).any(|block| {
            intra >> block & 1 != 0
                && self.neighbors(place, block).iter().any(|neighbor| {
                    neighbor.is_some_and(|(index, block)| self.is_intra(index, block))
                })
        });
        let ac_prediction = can_predict && self.bits.flag();
        let splits = Splits::read(&mut self.bits, self.header, has_inter)?;
        self.decode_blocks(place, coded, ac_prediction, Some(splits))
    }

    fn decode_b(&mut self, place: Place) -> Result<()> {
        let number = self.number(place);
        let header = self.header;
        let is_direct = header.direct.read(&mut self.bits, number);
        let is_skipped = header.skipped.read(&mut self.bits, number);
        let mut has_coefficients = !is_skipped;
        let mut differences = [Difference::default(); 2];
        let mut way = Way::Direct;
        if !is_direct {
            if !is_skipped {
                let motion = self.read_motion()?;
                has_coefficients = motion.has_coefficients;
                differences = [motion.difference; 2];
                if motion.is_intra {
                    return self.decode_intra_after_motion(place, has_coefficients);
                }
            }
            way = self.read_way();
            if way == Way::Both {
                differences[FORWARD] = Difference::default();
                if has_coefficients {
                    // There is a second code, and its flag for coefficients counts.
                    let motion = self.read_motion()?;
                    has_coefficients = motion.has_coefficients;
                    differences[FORWARD] = motion.difference;
                    if motion.is_intra {
                        return Err(Error::Invalid("a vector is missing"));
                    }
                }
            }
        }
        // A direction that is not used has the vector of the direct mode for its
        // neighbors.
        let direct = self.direct(place, 0);
        let mut vectors = direct
            .vectors
            .map(|vector| self.grid.pull_back_direct(place, vector));
        let is_advanced = self.context.sequence.is_advanced;
        let directions: &[usize] = match way {
            Way::Forward => &[FORWARD],
            Way::Backward => &[BACKWARD],
            Way::Both | Way::Direct => &[FORWARD, BACKWARD],
        };
        if way != Way::Direct {
            for &direction in directions {
                let difference = differences[direction];
                vectors[direction] =
                    self.grid
                        .predict_b(header, is_advanced, place, difference, direction);
            }
        }
        for (direction, vector) in vectors.into_iter().enumerate() {
            self.grid
                .set(place, direction, 0, Scope::Macroblock, vector, false);
        }
        self.predict_whole(place, directions);
        self.decode_inter_blocks(place, has_coefficients)
    }

    /// Reads how a B macroblock is predicted. The nearer picture has the shorter code.
    fn read_way(&mut self) -> Way {
        let is_late = self.header.frame.fraction >= 128;
        match (zero_to_two(&mut self.bits), is_late) {
            (0, false) | (1, true) => Way::Forward,
            (0, true) | (1, false) => Way::Backward,
            _ => Way::Both,
        }
    }

    /// The vectors that come from the picture after this one.
    fn direct(&self, place: Place, block: usize) -> Direct {
        let none = Direct {
            vectors: [[0; 2]; 2],
            is_opposite: false,
        };
        let Some(colocated) = self.context.colocated else {
            return none;
        };
        // A frame and a pair of fields fit each other only roughly.
        let row = place.first_row + place.row;
        let is_field = self.header.frame.structure == Structure::Fields;
        let (field, row, change): (_, _, fn(i16) -> i16) =
            match (is_field, colocated.structure == Structure::Fields) {
                (false, false) => (0, row, |y| y),
                (true, true) => (usize::from(self.header.is_second_field), row, |y| y),
                (true, false) => (0, 2 * row, |y| y / 2),
                (false, true) => (0, row / 2, |y| y.saturating_mul(2)),
            };
        let index = row * self.grid.columns + place.column;
        let Some(macroblock) = colocated.macroblocks[field].get(index) else {
            return none;
        };
        let [x, y] = macroblock.vectors[BACKWARD][block];
        let header = self.header;
        Direct {
            vectors: part([x, change(y)], header.frame.fraction, header.quarters),
            is_opposite: is_field && macroblock.opposite[BACKWARD].count_ones() > 2,
        }
    }

    /// Decodes an intra macroblock in an interlaced frame that has other ones too.
    fn decode_intra_in_frame(&mut self, place: Place) -> Result<()> {
        self.start_intra(place);
        self.grid.current(place).field_transform = self.bits.flag();
        let pattern = match self.bits.flag() {
            true => self.read_pattern()?,
            false => 0,
        };
        let ac_prediction = self.bits.flag();
        self.read_quantizer(place)?;
        self.decode_blocks(place, pattern, ac_prediction, None)
    }

    fn read_frame_mode(&mut self) -> Result<&'static FrameMode> {
        let table = self.header.mode_table;
        let codes = match self.header.four_vectors {
            true => &all_codes().modes_frame_four[table],
            false => &all_codes().modes_frame[table],
        };
        Ok(&tables::FRAME_MODES[usize::from(codes.read(&mut self.bits)?)])
    }

    /// Reads and adds the coefficients of other macroblocks, in interlaced pictures.
    fn decode_interlaced_blocks(&mut self, place: Place, pattern: u32) -> Result<()> {
        if pattern == 0 {
            return Ok(());
        }
        self.read_quantizer(place)?;
        let splits = Splits::read(&mut self.bits, self.header, true)?;
        self.decode_blocks(place, pattern, false, Some(splits))
    }

    fn read_two_vectors(&mut self) -> Result<u16> {
        all_codes().two_vectors[self.header.two_vector_table].read(&mut self.bits)
    }

    fn read_four_vectors(&mut self) -> Result<u16> {
        all_codes().four_vectors[self.header.four_vector_table].read(&mut self.bits)
    }

    fn decode_p_in_frame(&mut self, place: Place) -> Result<()> {
        let number = self.number(place);
        if self.header.skipped.read(&mut self.bits, number) {
            self.set_vector(place, 0, Scope::Macroblock, Difference::default(), FORWARD);
            self.keep_vector(place);
            self.predict_whole(place, &[FORWARD]);
            return Ok(());
        }
        let mode = self.read_frame_mode()?;
        if mode.vectors == Vectors::Intra {
            return self.decode_intra_in_frame(place);
        }
        let pattern = match mode.has_coefficients {
            true => self.read_pattern()?,
            false => 0,
        };
        let macroblock = self.grid.current(place);
        macroblock.field_transform = mode.fields;
        macroblock.field_vectors = matches!(mode.vectors, Vectors::Two | Vectors::FourInFields);
        match mode.vectors {
            Vectors::One | Vectors::Intra => {
                let difference = self.read_motion_if(mode.has_vector)?;
                self.set_vector(place, 0, Scope::Macroblock, difference, FORWARD);
            }
            Vectors::Two => {
                let written = self.read_two_vectors()?;
                for (bit, block) in [(2, 0), (1, 2)] {
                    let difference = self.read_motion_if(written & bit != 0)?;
                    self.set_vector(place, block, Scope::Half, difference, FORWARD);
                }
            }
            Vectors::Four | Vectors::FourInFields => {
                let written = self.read_four_vectors()?;
                for block in 0..4 {
                    let difference = self.read_motion_if(written & 8 >> block != 0)?;
                    self.set_vector(place, block, Scope::Block, difference, FORWARD);
                }
            }
        }
        self.keep_vector(place);
        match mode.vectors {
            Vectors::One => self.predict_whole(place, &[FORWARD]),
            _ => self.predict_quarters(place, [FORWARD; 4], false),
        }
        self.decode_interlaced_blocks(place, pattern)
    }

    /// Predicts a macroblock of an interlaced frame with a vector for each block.
    fn predict_quarters(&mut self, place: Place, directions: [usize; 4], is_average: bool) {
        let macroblock = *self.grid.current(place);
        let vectors = [0, 1, 2, 3].map(|i| (directions[i], macroblock.vectors[directions[i]][i]));
        for (block, (direction, vector)) in vectors.into_iter().enumerate() {
            self.predict_block(place, block, direction, vector, is_average);
        }
        let position = self.position(place);
        let is_field = macroblock.field_vectors;
        self.predictor
            .chroma_quarters(self.planes, position, vectors, is_field, is_average);
    }

    fn decode_b_in_frame(&mut self, place: Place) -> Result<()> {
        let number = self.number(place);
        let header = self.header;
        let is_skipped = header.skipped.read(&mut self.bits, number);
        let mode = match is_skipped {
            true => None,
            false => Some(self.read_frame_mode()?),
        };
        if mode.is_some_and(|mode| mode.vectors == Vectors::Intra) {
            return self.decode_intra_in_frame(place);
        }
        let has_two = mode.is_some_and(|mode| mode.vectors == Vectors::Two);
        let macroblock = self.grid.current(place);
        macroblock.field_vectors = has_two;
        macroblock.field_transform = mode.is_some_and(|mode| mode.fields);
        let way = match header.direct.read(&mut self.bits, number) {
            true => Way::Direct,
            false => self.read_way(),
        };
        // The second field can have the other direction than the first one.
        let has_switch = has_two && matches!(way, Way::Forward | Way::Backward) && self.bits.flag();
        let pattern = match mode.is_some_and(|mode| mode.has_coefficients) {
            true => self.read_pattern()?,
            false => 0,
        };
        let has_vector = mode.is_some_and(|mode| mode.has_vector);

        let set_half = |decoder: &mut Self, written, block, direction| {
            let difference = decoder.read_motion_if(written)?;
            decoder.set_vector(place, block, Scope::Half, difference, direction);
            Ok(())
        };
        match (way, has_two) {
            (Way::Direct, _) => {
                for block in [0, 2] {
                    let direct = self.direct(place, if has_two { block } else { 0 });
                    for (direction, vector) in direct.vectors.into_iter().enumerate() {
                        self.grid
                            .set(place, direction, block, Scope::Half, vector, false);
                    }
                }
            }
            (Way::Both, true) => {
                let written = self.read_four_vectors()?;
                for (bit, block, direction) in [
                    (8, 0, FORWARD),
                    (4, 0, BACKWARD),
                    (2, 2, FORWARD),
                    (1, 2, BACKWARD),
                ] {
                    set_half(self, written & bit != 0, block, direction)?;
                }
            }
            (Way::Both, false) => {
                let written = match is_skipped {
                    true => 0,
                    false => self.read_two_vectors()?,
                };
                for (bit, direction) in [(2, FORWARD), (1, BACKWARD)] {
                    let difference = self.read_motion_if(written & bit != 0)?;
                    self.set_vector(place, 0, Scope::Macroblock, difference, direction);
                }
            }
            (Way::Forward | Way::Backward, _) => {
                let direction = usize::from(way == Way::Backward);
                let other = 1 - direction;
                if has_two {
                    let written = self.read_two_vectors()?;
                    let second = if has_switch { other } else { direction };
                    set_half(self, written & 2 != 0, 0, direction)?;
                    set_half(self, written & 1 != 0, 2, second)?;
                } else {
                    let difference = self.read_motion_if(has_vector)?;
                    self.set_vector(place, 0, Scope::Macroblock, difference, direction);
                    self.grid.current(place).field_vectors = true;
                }
                // Neighbors can also look for vectors in the direction without any.
                if has_switch {
                    let vectors = &mut self.grid.current(place).vectors;
                    vectors[direction] = [vectors[direction][0]; 4];
                    vectors[other] = [vectors[other][2]; 4];
                } else {
                    set_half(self, false, 0, other)?;
                    if has_two {
                        set_half(self, false, 2, other)?;
                    } else {
                        let vectors = &mut self.grid.current(place).vectors[other];
                        *vectors = [vectors[0]; 4];
                    }
                }
            }
        }

        match (way, has_two) {
            (Way::Direct | Way::Both, false) => self.predict_whole(place, &[FORWARD, BACKWARD]),
            (Way::Direct | Way::Both, true) => {
                self.predict_quarters(place, [FORWARD; 4], false);
                self.predict_quarters(place, [BACKWARD; 4], true);
            }
            (Way::Forward, false) => self.predict_whole(place, &[FORWARD]),
            (Way::Backward, false) => self.predict_whole(place, &[BACKWARD]),
            (Way::Forward | Way::Backward, true) => {
                let first = usize::from(way == Way::Backward);
                let second = first ^ usize::from(has_switch);
                self.predict_quarters(place, [first, first, second, second], false);
            }
        }
        self.decode_interlaced_blocks(place, pattern)
    }

    fn decode_in_field(&mut self, place: Place) -> Result<()> {
        let header = self.header;
        let is_b = header.kind == Kind::B;
        let codes = match header.four_vectors {
            true => &all_codes().modes_field_four[header.mode_table],
            false => &all_codes().modes_field[header.mode_table],
        };
        let mode = codes.read(&mut self.bits)?;
        if mode < 2 {
            self.start_intra(place);
            self.read_quantizer(place)?;
            let ac_prediction = self.bits.flag();
            let pattern = if mode == 1 { self.read_pattern()? } else { 0 };
            return self.decode_blocks(place, pattern, ac_prediction, None);
        }
        let mut way = Way::Forward;
        let number = self.number(place);
        if is_b && !header.forward.read(&mut self.bits, number) {
            way = Way::Backward;
        }
        let has_coefficients;
        if mode < 6 {
            has_coefficients = mode & 2 == 0;
            let has_vector = mode & 1 != 0;
            let mut has_second = false;
            if way == Way::Backward {
                way = match zero_to_two(&mut self.bits) {
                    0 => Way::Backward,
                    1 => Way::Direct,
                    _ => {
                        has_second = self.bits.flag();
                        Way::Both
                    }
                };
            }
            self.decode_field_vectors(place, way, has_vector, has_second)?;
        } else {
            has_coefficients = mode & 1 != 0;
            let direction = usize::from(way == Way::Backward);
            let written = self.read_four_vectors()?;
            for block in 0..4 {
                let difference = self.read_motion_if(written & 8 >> block != 0)?;
                self.set_vector(place, block, Scope::Block, difference, direction);
            }
            if is_b {
                self.set_unused_vector(place, 1 - direction);
            }
            self.predict_four(place, direction);
        }
        let pattern = match has_coefficients {
            true => self.read_pattern()?,
            false => 0,
        };
        self.decode_interlaced_blocks(place, pattern)
    }

    /// Neighbors can also look for vectors in the direction that is not used.
    fn set_unused_vector(&mut self, place: Place, direction: usize) {
        let none = Difference::default();
        self.set_vector(place, 0, Scope::Macroblock, none, direction);
    }

    /// Reads and uses the vectors of a macroblock in a field that has one for each
    /// direction at most.
    fn decode_field_vectors(
        &mut self,
        place: Place,
        way: Way,
        has_vector: bool,
        has_second: bool,
    ) -> Result<()> {
        let directions: &[usize] = match way {
            Way::Forward => &[FORWARD],
            Way::Backward => &[BACKWARD],
            Way::Both | Way::Direct => &[FORWARD, BACKWARD],
        };
        if way == Way::Direct {
            let direct = self.direct(place, 0);
            for direction in [FORWARD, BACKWARD] {
                let vector = direct.vectors[direction];
                let is_opposite = direct.is_opposite;
                self.grid
                    .set(place, direction, 0, Scope::Macroblock, vector, is_opposite);
            }
        } else {
            let first = self.read_motion_if(has_vector)?;
            let second = self.read_motion_if(has_second)?;
            for (&direction, difference) in directions.iter().zip([first, second]) {
                self.set_vector(place, 0, Scope::Macroblock, difference, direction);
            }
        }
        match (self.header.kind, way) {
            (Kind::P, _) => self.keep_vector(place),
            (_, Way::Forward) => self.set_unused_vector(place, BACKWARD),
            (_, Way::Backward) => self.set_unused_vector(place, FORWARD),
            _ => {}
        }
        self.predict_whole(place, directions);
        Ok(())
    }

    // Coefficients.

    /// The blocks above and to the left of a block: the numbers of their macroblocks
    /// in the slice, and their own ones there.
    fn neighbors(&self, place: Place, block: usize) -> [Option<(usize, usize)>; 2] {
        let index = place.row * self.grid.columns + place.column;
        let above = index.checked_sub(self.grid.columns);
        let left = (place.column > 0).then(|| index - 1);
        match block {
            0 | 1 => [
                above.map(|index| (index, block + 2)),
                match block {
                    0 => left.map(|index| (index, 1)),
                    _ => Some((index, 0)),
                },
            ],
            2 | 3 => [
                Some((index, block - 2)),
                match block {
                    2 => left.map(|index| (index, 3)),
                    _ => Some((index, 2)),
                },
            ],
            _ => [above, left].map(|index| Some((index?, block))),
        }
    }

    fn is_intra(&self, index: usize, block: usize) -> bool {
        self.grid.macroblocks[index].intra >> block & 1 != 0
    }

    /// Reads the coefficients of all blocks, and puts or adds what they stand for. The
    /// first block is bit 5 of `pattern`. `splits` is there if any blocks are not
    /// intra.
    fn decode_blocks(
        &mut self,
        place: Place,
        pattern: u32,
        ac_prediction: bool,
        mut splits: Option<Splits>,
    ) -> Result<()> {
        let intra = self.grid.current(place).intra;
        for block in 0..6 {
            let is_coded = pattern >> (5 - block) & 1 != 0;
            if intra >> block & 1 != 0 {
                self.decode_intra_block(place, block, is_coded, ac_prediction)?;
            } else if let Some(splits) = splits.as_mut().filter(|_| is_coded) {
                self.decode_inter_block(place, block, splits)?;
            }
        }
        Ok(())
    }

    /// Twice the quantizer, and one more for some pictures.
    fn step(&self, macroblock: &Macroblock) -> i32 {
        let more = match macroblock.has_own_quantizer {
            true => 0,
            false => self.header.half_step,
        };
        2 * i32::from(macroblock.quantizer) + more
    }

    /// Where a block of samples starts, and the distance between its rows.
    fn target(&self, place: Place, block: usize, stride: usize) -> (usize, usize) {
        let (plane, x, y) = block_place(block);
        let start = (place.row * stride + place.column) * size_of(plane) + x;
        let macroblock = &self.grid.macroblocks[place.row * self.grid.columns + place.column];
        match plane == 0 && macroblock.field_transform {
            true => (start + y / 8 * stride, 2 * stride),
            false => (start + y * stride, stride),
        }
    }

    fn decode_intra_block(
        &mut self,
        place: Place,
        block: usize,
        is_coded: bool,
        ac_prediction: bool,
    ) -> Result<()> {
        let header = self.header;
        let is_i = header.kind.is_intra();
        let is_main_i = is_i && !self.context.sequence.is_advanced;
        let index = place.row * self.grid.columns + place.column;
        let macroblock = self.grid.macroblocks[index];
        let quantizer = i32::from(macroblock.quantizer);
        let scale = tables::DC_SCALES[usize::from(macroblock.quantizer)];
        let difference = self
            .coefficients
            .read_dc(&mut self.bits, block >= 4, quantizer)?;

        // The first coefficient is predicted from a neighbor, and so are those of the
        // first row or column if the picture asks for it.
        let [above, left] = self
            .neighbors(place, block)
            .map(|place| place.filter(|&(index, block)| self.is_intra(index, block)));
        let corner = match (above, left) {
            // One of both is in the same macroblock, or else it is above the left one.
            (Some((above, _)), Some((left, _))) => Some(match block {
                1 => (above, 2),
                2 => (left, 1),
                3 => (index, 0),
                0 => (above - 1, 3),
                _ => (above - 1, block),
            }),
            _ => None,
        };
        // Outside of the picture there is gray, but only for the older profiles.
        let outside = match is_main_i && self.residuals.is_none() {
            true => (1024 + scale / 2) / scale,
            false => 0,
        };
        let dc = |neighbor: Option<(usize, usize)>| {
            let Some((at, block)) = neighbor else {
                return outside;
            };
            let other = &self.grid.macroblocks[at];
            let value = i32::from(other.dc[block]);
            if at == index || other.quantizer == macroblock.quantizer || other.quantizer == 0 {
                return value;
            }
            let other_scale = tables::DC_SCALES[usize::from(other.quantizer)];
            rescale(value, other_scale, scale)
        };
        let (a, b, c) = (dc(above), dc(corner), dc(left));
        let from_left = match (above, left) {
            _ if is_main_i => (a - b).abs() <= (b - c).abs(),
            (Some(_), Some(_)) => (a - b).abs() <= (b - c).abs(),
            (Some(_), None) => false,
            _ => true,
        };
        let value = difference + if from_left { c } else { a };
        self.grid.macroblocks[index].dc[block] = value as i16;

        let mut coefficients: Block = [0; 64];
        let neighbor = if from_left { left } else { above };
        let has_neighbor = neighbor.is_some() || is_main_i;
        let is_frame = header.frame.structure == Structure::Interlaced;
        if is_coded {
            let use_direction = match (is_i, is_frame) {
                (true, true) | (false, true) => ac_prediction && has_neighbor,
                (true, false) => ac_prediction,
                (false, false) => false,
            };
            let scan = if use_direction {
                &tables::SCANS[if from_left { 3 } else { 2 }]
            } else if is_frame || !is_i && header.frame.structure == Structure::Fields {
                &tables::SCAN_INTERLACED
            } else {
                &tables::SCANS[usize::from(is_i)]
            };
            let set = usize::from(block >= 4);
            self.coefficients
                .read_block(&mut self.bits, set, 1, scan, |place, value| {
                    coefficients[place] = value as i16;
                })?;
        }
        // From one coefficient to the next in the first row or column.
        let (part, distance) = if from_left { (0, 8) } else { (8, 1) };
        if ac_prediction && let Some((at, from)) = neighbor {
            let row = usize::from(at + self.grid.columns != index);
            let edge = self.edges[row][at % self.grid.columns][from];
            let step = self.step(&macroblock) - 1;
            let other_step = self.step(&self.grid.macroblocks[at]) - 1;
            for i in 1..8 {
                let mut value = i32::from(edge[part + i]);
                if other_step != step && at != index {
                    value = rescale(value, other_step, step);
                }
                let target = &mut coefficients[i * distance];
                *target = target.wrapping_add(value as i16);
            }
        }
        let edge = &mut self.edges[1][place.column][block];
        for i in 1..8 {
            (edge[i], edge[8 + i]) = (coefficients[8 * i], coefficients[i]);
        }
        let step = self.step(&macroblock);
        let gap = if header.has_gap { quantizer } else { 0 };
        for value in &mut coefficients[1..] {
            let whole = i32::from(*value);
            #[cfg(test)]
            super::random::note_coefficient(whole * step + whole.signum() * gap);
            *value = (whole * step + whole.signum() * gap) as i16;
        }
        #[cfg(test)]
        super::random::note_coefficient(value * scale);
        coefficients[0] = value.wrapping_mul(scale) as i16;

        match self.context.sequence.exact_transform {
            true => transform::exact(&mut coefficients, 8, 8),
            false => transform::early(&mut coefficients, 8, 8),
        }
        self.store_intra(
            place,
            block,
            &coefficients,
            if outside != 0 { 0 } else { 128 },
        );
        let macroblock = &mut self.grid.macroblocks[index];
        macroblock.coded |= 15 << (4 * block);
        Ok(())
    }

    /// Puts an intra block where it belongs, or keeps it until its edges are smoothed.
    fn store_intra(&mut self, place: Place, block: usize, values: &Block, gray: i16) {
        let plane = block_place(block).0;
        let rows = values.as_chunks::<8>().0;
        if let Some(residuals) = &self.residuals {
            let (start, stride) = self.target(place, block, residuals.stride(plane));
            let residuals = &mut self.residuals.as_mut().unwrap().planes[plane][start..];
            for (row, values) in residuals.chunks_mut(stride).zip(rows) {
                row[..8].copy_from_slice(values);
            }
            return;
        }
        let (start, stride) = self.target(place, block, self.planes[plane].stride);
        let samples = &mut self.planes[plane].samples[start..];
        for (row, values) in samples.chunks_mut(stride).zip(rows) {
            put_row(&mut row[..8], values, gray);
        }
    }

    fn decode_inter_block(
        &mut self,
        place: Place,
        block: usize,
        splits: &mut Splits,
    ) -> Result<()> {
        let header = self.header;
        let sequence = self.context.sequence;
        let (way, quarters) = splits.next(&mut self.bits, header, sequence.is_final)?;
        let macroblock = self.grid.current(place);
        macroblock.splits[block] = way;
        macroblock.coded |= quarters << (4 * block);
        let macroblock = *macroblock;
        let step = self.step(&macroblock);
        let gap = match header.has_gap {
            true => i32::from(macroblock.quantizer),
            false => 0,
        };
        let is_progressive = header.frame.structure == Structure::Progressive;
        let scan: &[u8] = match (way, is_progressive, sequence.is_advanced) {
            (split::WHOLE, true, _) => &tables::SCANS[0],
            (split::WHOLE, ..) => &tables::SCAN_INTERLACED,
            (split::ROWS, true, true) => &tables::SCAN_ROWS,
            (split::ROWS, true, false) => &tables::SCAN_ROWS_MAIN,
            (split::ROWS, ..) => &tables::SCAN_ROWS_INTERLACED,
            (split::COLUMNS, true, true) => &tables::SCAN_COLUMNS,
            (split::COLUMNS, true, false) => &tables::SCAN_COLUMNS_MAIN,
            (split::COLUMNS, ..) => &tables::SCAN_COLUMNS_INTERLACED,
            (_, true, _) => &tables::SCAN_QUARTERS,
            _ => &tables::SCAN_QUARTERS_INTERLACED,
        };
        let (width, height) = match way {
            split::WHOLE => (8, 8),
            split::ROWS => (8, 4),
            split::COLUMNS => (4, 8),
            _ => (4, 4),
        };
        let plane = block_place(block).0;
        let (start, stride) = self.target(place, block, self.planes[plane].stride);
        for y in (0..8).step_by(height) {
            for x in (0..8).step_by(width) {
                if quarters & 8 >> (y / 4 * 2 + x / 4) == 0 {
                    continue;
                }
                let mut coefficients = [0; 64];
                self.coefficients
                    .read_block(&mut self.bits, 1, 0, scan, |place, value| {
                        let value = value * step + value.signum() * gap;
                        #[cfg(test)]
                        super::random::note_coefficient(value);
                        coefficients[place] = value as i16;
                    })?;
                match sequence.exact_transform {
                    true => transform::exact(&mut coefficients, width, height),
                    false => transform::early(&mut coefficients, width, height),
                }
                let samples = &mut self.planes[plane].samples[start + y * stride + x..];
                let rows = coefficients.as_chunks::<8>().0.iter().take(height);
                for (row, values) in samples.chunks_mut(stride).zip(rows) {
                    for (sample, &value) in row[..width].iter_mut().zip(values) {
                        let sum = value.saturating_add(i16::from(*sample));
                        *sample = sum.clamp(0, 255) as u8;
                    }
                }
            }
        }
        Ok(())
    }

    /// Smooths the edges between intra blocks, and then puts these blocks where they
    /// belong.
    fn finish_smoothing(&mut self) {
        let Some(mut residuals) = self.residuals.take() else {
            return;
        };
        let is_frame = self.header.frame.structure == Structure::Interlaced;
        let count = self.grid.macroblocks.len();
        for across in [true, false] {
            if is_frame && !across {
                continue;
            }
            for index in 0..count {
                let place = self.place(index);
                for block in 0..6 {
                    let [above, left] = self.neighbors(place, block);
                    let neighbor = if across { left } else { above };
                    let is_smooth = |&(at, block): &(usize, usize)| {
                        self.is_intra(at, block) && self.grid.macroblocks[at].is_smooth
                    };
                    if neighbor.filter(is_smooth).is_none() || !is_smooth(&(index, block)) {
                        continue;
                    }
                    let (plane, x, y) = block_place(block);
                    let stride = residuals.stride(plane);
                    let start = (place.row * stride + place.column) * size_of(plane);
                    let start = start + y * stride + x;
                    let (step, along) = if across { (1, stride) } else { (stride, 1) };
                    smooth_edge(&mut residuals.planes[plane], start, step, along, 8);
                }
            }
        }
        for index in 0..count {
            let place = self.place(index);
            for block in 0..6 {
                if !self.is_intra(index, block) {
                    continue;
                }
                let (plane, x, y) = block_place(block);
                let start_with = |stride: usize| {
                    (place.row * stride + place.column) * size_of(plane) + y * stride + x
                };
                let stride = residuals.stride(plane);
                let source = residuals.planes[plane][start_with(stride)..].chunks(stride);
                let stride = self.planes[plane].stride;
                let samples = &mut self.planes[plane].samples[start_with(stride)..];
                for (row, values) in samples.chunks_mut(stride).zip(source).take(8) {
                    put_row(&mut row[..8], &values[..8], 128);
                }
            }
        }
    }
}

fn put_row(row: &mut [u8], values: &[i16], gray: i16) {
    for (sample, &value) in row.iter_mut().zip(values) {
        *sample = value.saturating_add(gray).clamp(0, 255) as u8;
    }
}

/// Changes a coefficient that was divided by one number so that it fits another one.
fn rescale(value: i32, from: i32, to: i32) -> i32 {
    let inverse = ((1 << 18) + to / 2) / to;
    let product = value.wrapping_mul(from).wrapping_mul(inverse);
    product.wrapping_add(1 << 17) >> 18
}
