//! What comes before the macroblocks.

use super::bitplane::Bitplane;
use super::tables::{self, split};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{Color, reduce};
use crate::picture::check_size;

/// How quantizers are written, from `QUANTIZER`.
const TELLS_GAP: u32 = 0;
const HAS_GAP_FLAG: u32 = 1;
const ALWAYS_GAP: u32 = 2;

/// What is the same for a whole video, or from one entry point on.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Sequence {
    pub is_advanced: bool,
    /// Whether the pictures are not video, but material for effects.
    pub is_image: bool,
    /// Size of the pictures in luma samples.
    pub width: usize,
    pub height: usize,
    /// The size that the sequence header has.
    largest: (usize, usize),
    /// Whether pictures can be shown in another order than that of the stream.
    pub has_b_pictures: bool,
    /// Whether pictures can be interlaced.
    pub interlace: bool,
    pub loop_filter: bool,
    /// Whether vectors for chroma are only in halves of a sample.
    pub fast_chroma: bool,
    pub overlap: bool,
    /// Set if the exact transform of the final format is used, not that of early
    /// encoders.
    pub exact_transform: bool,
    /// Cleared by early encoders, which did a few details in another way.
    pub is_final: bool,
    /// `RANGE_MAPY` and `RANGE_MAPUV`: how to stretch samples after decoding.
    pub stretch: [Option<u8>; 2],
    pub pixel_aspect: Option<(u32, u32)>,
    pub color: Color,

    has_range_reduction: bool,
    has_sizes: bool,
    has_x8: bool,
    long_vectors: bool,
    long_differences: bool,
    quantizer_changes: u32,
    split_transform: bool,
    quantizer_mode: u32,
    has_interpolation_flag: bool,
    has_postprocessing: bool,
    has_pulldown: bool,
    has_frame_counter: bool,
    is_segmented: bool,
    has_pan_scan: bool,
    has_distances: bool,
    leaky_buckets: u32,
    has_entry_point: bool,
}

impl Sequence {
    /// Reads the header for the Simple and Main profiles, which only containers
    /// have.
    pub fn parse_main(bits: &mut BitReader, width: usize, height: usize) -> Result<Sequence> {
        let profile = bits.take(2);
        if profile == 3 {
            return Err(Error::Invalid("the header has no start code"));
        }
        if bits.flag() {
            return Err(Error::Unsupported("the old interlaced mode"));
        }
        let is_image = bits.flag();
        // Frame rate and bitrate, only for postprocessing.
        bits.skip(3 + 5);
        let mut sequence = Sequence {
            is_advanced: false,
            is_image,
            width,
            height,
            largest: (width, height),
            interlace: false,
            loop_filter: bits.flag(),
            has_x8: bits.flag(),
            has_sizes: bits.flag(),
            exact_transform: bits.flag(),
            fast_chroma: bits.flag(),
            long_vectors: bits.flag(),
            quantizer_changes: bits.take(2),
            split_transform: bits.flag(),
            overlap: {
                if bits.flag() {
                    return Err(Error::Unsupported("other tables for coefficients"));
                }
                bits.flag()
            },
            has_range_reduction: {
                bits.skip(1); // Whether there are markers in the data.
                bits.flag()
            },
            has_b_pictures: bits.take(3) != 0,
            quantizer_mode: bits.take(2),
            has_interpolation_flag: bits.flag(),
            is_final: !is_image && bits.flag(),
            stretch: [None; 2],
            pixel_aspect: None,
            color: Color::default(),
            long_differences: false,
            has_postprocessing: false,
            has_pulldown: false,
            has_frame_counter: false,
            is_segmented: false,
            has_pan_scan: false,
            has_distances: false,
            leaky_buckets: 0,
            has_entry_point: true,
        };
        if is_image {
            sequence.width = bits.take(11) as usize;
            sequence.height = bits.take(11) as usize;
            sequence.largest = (sequence.width, sequence.height);
            bits.skip(5); // The frame rate.
            sequence.has_x8 = bits.flag();
            if bits.flag() {
                return Err(Error::Unsupported("other codes for first coefficients"));
            }
            check_size(sequence.width, sequence.height)?;
        }
        bits.check()?;
        Ok(sequence)
    }

    /// What applies to pictures in MSS2, which has no header for it. `is_special` is set if a
    /// picture can have another size and less contrast.
    pub fn for_screen(width: usize, height: usize, is_special: bool) -> Result<Sequence> {
        // The Main profile with the loop filter and all kinds of transforms, and no B pictures.
        let bytes = [0x40, 0x09, 0x18, 0x01];
        let mut sequence = Sequence::parse_main(&mut BitReader::new(&bytes), width, height)?;
        sequence.has_range_reduction = is_special;
        sequence.has_sizes = is_special;
        Ok(sequence)
    }

    /// Reads the header for the Advanced profile.
    pub fn parse_advanced(bits: &mut BitReader) -> Result<Sequence> {
        if bits.take(2) != 3 {
            return Err(Error::Invalid(
                "start codes are only for the Advanced profile",
            ));
        }
        bits.skip(3); // Level
        if bits.take(2) != 1 {
            return Err(Error::Unsupported("other chroma formats than 4:2:0"));
        }
        bits.skip(3 + 5);
        let has_postprocessing = bits.flag();
        let width = 2 * (bits.take(12) as usize + 1);
        let height = 2 * (bits.take(12) as usize + 1);
        let has_pulldown = bits.flag();
        let interlace = bits.flag();
        let has_frame_counter = bits.flag();
        let has_interpolation_flag = bits.flag();
        bits.skip(1);
        let is_segmented = bits.flag();
        let mut pixel_aspect = None;
        let mut color = Color::default();
        if bits.flag() {
            let shown = [bits.take(14) + 1, bits.take(14) + 1];
            let aspect = if bits.flag() { bits.take(4) } else { 0 };
            pixel_aspect = Some(match aspect {
                15 => (bits.take(8) + 1, bits.take(8) + 1),
                1..=13 => tables::ASPECTS[aspect as usize],
                _ => reduce(height as u32 * shown[0], width as u32 * shown[1]),
            });
            if bits.flag() {
                // The frame rate, as a number or a ratio.
                let size = if bits.flag() { 16 } else { 12 };
                bits.skip(size);
            }
            if bits.flag() {
                color.primaries = bits.take(8) as u8;
                color.transfer = bits.take(8) as u8;
                color.matrix = bits.take(8) as u8;
            }
        }
        let mut leaky_buckets = 0;
        if bits.flag() {
            leaky_buckets = bits.take(5);
            bits.skip(8 + 32 * leaky_buckets);
        }
        bits.check()?;
        Ok(Sequence {
            is_advanced: true,
            is_image: false,
            width,
            height,
            largest: (width, height),
            has_b_pictures: true,
            interlace,
            loop_filter: false,
            fast_chroma: false,
            overlap: false,
            exact_transform: true,
            is_final: true,
            stretch: [None; 2],
            pixel_aspect,
            color,
            has_range_reduction: false,
            has_sizes: false,
            has_x8: false,
            long_vectors: false,
            long_differences: false,
            quantizer_changes: 0,
            split_transform: false,
            quantizer_mode: 0,
            has_interpolation_flag,
            has_postprocessing,
            has_pulldown,
            has_frame_counter,
            is_segmented,
            has_pan_scan: false,
            has_distances: false,
            leaky_buckets,
            has_entry_point: false,
        })
    }

    /// Reads an entry point, which completes the header.
    pub fn read_entry_point(&mut self, bits: &mut BitReader) -> Result<()> {
        let mut new = self.clone();
        bits.skip(2); // Whether B pictures that follow can be decoded.
        new.has_pan_scan = bits.flag();
        new.has_distances = bits.flag();
        new.loop_filter = bits.flag();
        new.fast_chroma = bits.flag();
        new.long_vectors = bits.flag();
        new.quantizer_changes = bits.take(2);
        new.split_transform = bits.flag();
        new.overlap = bits.flag();
        new.quantizer_mode = bits.take(2);
        bits.skip(8 * self.leaky_buckets);
        (new.width, new.height) = self.largest;
        if bits.flag() {
            new.width = 2 * (bits.take(12) as usize + 1);
            new.height = 2 * (bits.take(12) as usize + 1);
        }
        new.long_differences = new.long_vectors && bits.flag();
        for stretch in &mut new.stretch {
            *stretch = bits.flag().then(|| bits.take(3) as u8);
        }
        new.has_entry_point = true;
        bits.check()?;
        *self = new;
        Ok(())
    }

    pub fn is_complete(&self) -> bool {
        self.has_entry_point
    }

    /// Macroblocks in a row.
    pub fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    /// Rows of macroblocks in a frame or a field.
    pub fn rows(&self, structure: Structure) -> usize {
        match structure {
            Structure::Fields => self.height.div_ceil(32),
            _ => self.height.div_ceil(16),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    I,
    P,
    B,
    /// Without prediction from other pictures, but not used for any others
    /// either.
    BI,
}

impl Kind {
    pub fn is_intra(self) -> bool {
        matches!(self, Kind::I | Kind::BI)
    }

    /// Whether other pictures can be predicted from it.
    pub fn is_reference(self) -> bool {
        matches!(self, Kind::I | Kind::P)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Structure {
    Progressive,
    /// Both fields together, where each macroblock can treat them apart.
    Interlaced,
    /// One field after the other.
    Fields,
}

/// How far vectors go, for x and y.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct VectorRange {
    /// Bits of a vector that is written as it is.
    pub bits: [u32; 2],
    /// Vectors are from `-limit` to `limit - 1`, in quarters of a sample.
    pub limit: [i32; 2],
    /// Whether differences are longer than usual.
    pub long_differences: [bool; 2],
}

/// Which macroblocks have another quantizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuantizerChanges {
    None,
    /// Those at some edges of the picture. The bits are for left, top, right and
    /// bottom.
    Edges(u8, u8),
    /// Each has a flag for it.
    Flag(u8),
    /// Each has its own quantizer.
    Any,
}

/// Scale and shift for the luma samples of a reference.
pub(super) type Fade = (u8, u8);

/// The first part of the header, which both fields share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FrameHeader {
    pub structure: Structure,
    /// For fields, the kind of each.
    pub kinds: [Kind; 2],
    /// Whether the frame is the same as the one before.
    pub is_skipped: bool,
    pub top_first: bool,
    /// How much longer than usual the frame is shown, in halves of a frame.
    pub extra_fields: u8,
    /// Whether samples are only from 64 to 191 until they are shown.
    pub is_reduced: bool,
    /// Whether halves between samples are rounded down.
    pub rounds_down: bool,
    /// Where a B picture is between the others, in parts of 256.
    pub fraction: i32,
    /// `REFDIST`, and for B pictures the distances forward and backward.
    pub distance: usize,
    pub distances: [usize; 2],
}

/// All that applies to the macroblocks of a frame or a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PictureHeader {
    pub frame: FrameHeader,
    pub kind: Kind,
    pub is_second_field: bool,
    /// 1 for the bottom field.
    pub parity: usize,

    pub quantizer: i32,
    /// Added to twice the quantizer.
    pub half_step: i32,
    /// Whether there is a larger gap around zero.
    pub has_gap: bool,
    pub quantizer_changes: QuantizerChanges,

    pub range: VectorRange,
    /// Whether vectors are in quarters of a sample, not in halves.
    pub quarters: bool,
    /// Whether samples between others come from four of them in each direction.
    pub bicubic: bool,
    /// Whether macroblocks can have a vector for each block.
    pub four_vectors: bool,
    /// How the reference has to be changed: its top and its bottom field.
    pub fades: Option<[Fade; 2]>,
    /// Whether macroblocks in fields choose between two fields.
    pub two_fields: bool,
    /// If not, whether it is the one with the same parity.
    pub same_parity: bool,

    /// Whether it is an I picture of the second kind, which has nothing in common with the
    /// first one. WMV2 has it too.
    pub is_x8: bool,
    /// `ACPRED`
    pub ac_prediction: Bitplane,
    /// `FIELDTX`
    pub field_transforms: Bitplane,
    /// Which edges of intra macroblocks are smoothed in I pictures.
    pub smooth: Bitplane,
    /// `SKIPMB`
    pub skipped: Bitplane,
    /// `MVTYPEMB`
    pub four_vector_flags: Bitplane,
    /// `DIRECTMB`
    pub direct: Bitplane,
    /// `FORWARDMB`
    pub forward: Bitplane,

    /// Which tables are used.
    pub mode_table: usize,
    pub motion_table: usize,
    pub pattern_table: usize,
    pub two_vector_table: usize,
    pub four_vector_table: usize,
    pub transform_table: usize,
    pub dc_table: usize,
    pub coefficient_tables: [usize; 2],
    /// If all blocks are divided in the same way for the transform, how.
    pub split: Option<u8>,
    /// `RESPIC`: a bit for each direction in which the picture has only half of its size.
    pub size: u32,
}

/// Counts bits up to a certain one, or up to some number.
fn count(bits: &mut BitReader, stop: bool, most: u32) -> usize {
    (0..most).take_while(|_| bits.flag() != stop).count()
}

/// Reads `0`, `10` or `11`.
pub(super) fn zero_to_two(bits: &mut BitReader) -> u32 {
    match bits.flag() {
        true => 1 + bits.take(1),
        false => 0,
    }
}

/// Reads `1`, `01` or `00`.
pub(super) fn two_to_zero(bits: &mut BitReader) -> u32 {
    match bits.flag() {
        true => 0,
        false => 2 - bits.take(1),
    }
}

fn read_fraction(bits: &mut BitReader) -> Result<i32> {
    let index = match bits.take(3) {
        7 => 7 + bits.take(4),
        index => index,
    };
    match tables::FRACTIONS[index as usize] {
        -1 => Err(Error::Invalid("the place of a B picture is reserved")),
        fraction => Ok(fraction),
    }
}

/// The ways to predict, from `MVMODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotionMode {
    HalfBilinear,
    Quarter,
    Half,
    Mixed,
    Fade,
}

fn read_motion_mode(bits: &mut BitReader, quantizer: i32, can_fade: bool) -> MotionMode {
    use MotionMode::*;
    let modes = match quantizer > 12 {
        true => [HalfBilinear, Quarter, Half, Mixed],
        false => [Quarter, Mixed, Half, HalfBilinear],
    };
    // The fourth of five codes is for changes of brightness.
    let index = count(bits, true, if can_fade { 4 } else { 3 });
    match index {
        3 if can_fade => Fade,
        4 => modes[3],
        index => modes[index],
    }
}

/// What a header needs from earlier ones.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Memory {
    pub rounds_down: bool,
    pub distance: usize,
}

impl FrameHeader {
    /// Reads the header for the Simple and Main profiles up to the quantizer.
    pub fn parse_main(
        bits: &mut BitReader,
        sequence: &Sequence,
        memory: &mut Memory,
    ) -> Result<FrameHeader> {
        bits.skip(u32::from(sequence.has_interpolation_flag) + 2);
        let is_reduced = sequence.has_range_reduction && bits.flag();
        let mut kind = if bits.flag() {
            Kind::P
        } else if sequence.has_b_pictures && !bits.flag() {
            Kind::B
        } else {
            Kind::I
        };
        let mut fraction = 0;
        if kind == Kind::B {
            fraction = read_fraction(bits)?;
            if fraction == 0 {
                kind = Kind::BI;
            }
        }
        if kind.is_intra() {
            bits.skip(7); // How full the buffer is.
            memory.rounds_down = true;
        } else if kind == Kind::P {
            memory.rounds_down = !memory.rounds_down;
        }
        Ok(FrameHeader {
            structure: Structure::Progressive,
            kinds: [kind; 2],
            is_skipped: false,
            top_first: true,
            extra_fields: 0,
            is_reduced,
            rounds_down: memory.rounds_down,
            fraction,
            distance: 0,
            distances: [0; 2],
        })
    }

    /// Reads the header for the Advanced profile up to the quantizer.
    pub fn parse_advanced(
        bits: &mut BitReader,
        sequence: &Sequence,
        memory: &mut Memory,
    ) -> Result<FrameHeader> {
        let structure = match sequence.interlace {
            true => match zero_to_two(bits) {
                0 => Structure::Progressive,
                1 => Structure::Interlaced,
                _ => Structure::Fields,
            },
            false => Structure::Progressive,
        };
        let mut is_skipped = false;
        let mut kinds = if structure == Structure::Fields {
            let kind = bits.take(3);
            let kinds = if kind & 4 != 0 {
                [Kind::B, Kind::BI]
            } else {
                [Kind::I, Kind::P]
            };
            [kinds[(kind >> 1 & 1) as usize], kinds[(kind & 1) as usize]]
        } else {
            let index = count(bits, false, 4);
            is_skipped = index == 4;
            [[Kind::P, Kind::B, Kind::I, Kind::BI, Kind::P][index]; 2]
        };
        if sequence.has_frame_counter {
            bits.skip(8);
        }
        let (mut top_first, mut extra_fields) = (true, 0);
        let mut windows = 1 + u32::from(sequence.interlace && !sequence.is_segmented);
        if sequence.has_pulldown {
            if sequence.interlace && !sequence.is_segmented {
                top_first = bits.flag();
                extra_fields = bits.take(1);
                windows += extra_fields;
            } else {
                let frames = bits.take(2);
                extra_fields = 2 * frames;
                windows += frames;
            }
        }
        if sequence.has_pan_scan && bits.flag() {
            bits.skip(windows * (18 + 18 + 14 + 14));
        }
        let mut header = FrameHeader {
            structure,
            kinds,
            is_skipped,
            top_first,
            extra_fields: extra_fields as u8,
            is_reduced: false,
            rounds_down: false,
            fraction: 0,
            distance: 0,
            distances: [0; 2],
        };
        if is_skipped {
            return Ok(header);
        }
        header.rounds_down = bits.flag();
        if sequence.interlace {
            bits.skip(1); // How chroma was made from more samples.
        }
        let is_b = !kinds[0].is_reference();
        match structure {
            Structure::Fields => {
                if !sequence.has_distances {
                    memory.distance = 0;
                } else if !is_b {
                    memory.distance = bits.take(2) as usize;
                    if memory.distance == 3 {
                        memory.distance += count(bits, false, 14);
                    }
                }
                header.distance = memory.distance;
                if is_b {
                    header.fraction = read_fraction(bits)?;
                    let forward = (header.fraction as usize * header.distance) >> 8;
                    let backward = (header.distance - forward).saturating_sub(1);
                    header.distances = [forward, backward];
                }
            }
            Structure::Progressive => {
                if sequence.has_interpolation_flag {
                    bits.skip(1);
                }
                if kinds[0] == Kind::B {
                    header.fraction = read_fraction(bits)?;
                    if header.fraction == 0 {
                        kinds = [Kind::BI; 2];
                    }
                }
            }
            // It follows later.
            Structure::Interlaced => {}
        }
        header.kinds = kinds;
        Ok(header)
    }
}

impl PictureHeader {
    /// Reads the rest of the header of a frame, or the header of a field.
    pub fn parse(
        bits: &mut BitReader,
        sequence: &Sequence,
        frame: &FrameHeader,
        is_second_field: bool,
    ) -> Result<PictureHeader> {
        let structure = frame.structure;
        let is_field = structure == Structure::Fields;
        let is_frame = structure == Structure::Interlaced;
        let kind = frame.kinds[usize::from(is_second_field)];
        let (columns, rows) = (sequence.columns(), sequence.rows(structure));

        let index = bits.take(5);
        if index == 0 {
            return Err(Error::Invalid("the quantizer is 0"));
        }
        let quantizer = match sequence.quantizer_mode {
            TELLS_GAP => tables::QUANTIZERS[index as usize].into(),
            _ => index as i32,
        };
        let half_step = i32::from(index < 9 && bits.flag());
        let has_gap = match sequence.quantizer_mode {
            TELLS_GAP => index >= 9,
            HAS_GAP_FLAG => !bits.flag(),
            mode => mode == ALWAYS_GAP,
        };

        let mut header = PictureHeader {
            frame: frame.clone(),
            kind,
            is_second_field,
            parity: usize::from(is_field && frame.top_first == is_second_field),
            quantizer,
            half_step,
            has_gap,
            quantizer_changes: QuantizerChanges::None,
            range: VectorRange::default(),
            quarters: true,
            bicubic: true,
            four_vectors: false,
            fades: None,
            two_fields: false,
            same_parity: false,
            is_x8: false,
            ac_prediction: Bitplane::InMacroblocks,
            field_transforms: Bitplane::All(false),
            smooth: Bitplane::All(sequence.overlap && quantizer >= 9),
            skipped: Bitplane::All(false),
            four_vector_flags: Bitplane::All(false),
            direct: Bitplane::All(false),
            forward: Bitplane::All(false),
            mode_table: 0,
            motion_table: 0,
            pattern_table: 0,
            two_vector_table: 0,
            four_vector_table: 0,
            transform_table: usize::from(quantizer > 4) + usize::from(quantizer > 12),
            dc_table: 0,
            coefficient_tables: [0; 2],
            split: Some(split::WHOLE),
            size: 0,
        };
        let plane = |bits: &mut BitReader| Bitplane::parse(bits, columns, rows);

        if sequence.is_advanced {
            if sequence.has_postprocessing {
                bits.skip(2);
            }
        } else {
            header.read_range(bits, sequence, false);
            if sequence.has_sizes && kind != Kind::B && kind != Kind::BI {
                header.size = bits.take(2);
            }
            header.is_x8 = sequence.has_x8 && kind.is_intra() && bits.flag();
            if header.is_x8 {
                bits.check()?;
                return Ok(header);
            }
        }

        match kind {
            Kind::I | Kind::BI if sequence.is_advanced => {
                if is_frame {
                    header.field_transforms = plane(bits)?;
                }
                header.ac_prediction = plane(bits)?;
                if sequence.overlap && quantizer <= 8 {
                    header.smooth = match zero_to_two(bits) {
                        0 => Bitplane::All(false),
                        1 => Bitplane::All(true),
                        _ => plane(bits)?,
                    };
                }
            }
            Kind::I | Kind::BI => {}
            Kind::P => header.read_p(bits, sequence, plane)?,
            Kind::B => header.read_b(bits, sequence, plane)?,
        }
        if !kind.is_intra() {
            if sequence.quantizer_changes != 0 {
                header.read_quantizer_changes(bits, sequence)?;
            }
            if sequence.split_transform {
                header.split = bits.flag().then(|| {
                    let ways = [split::WHOLE, split::ROWS, split::COLUMNS, split::QUARTERS];
                    ways[bits.take(2) as usize]
                });
            }
        }

        // There are four pairs of tables: one each for intra and other blocks.
        let table = |bits: &mut BitReader| match zero_to_two(bits) {
            0 if index <= 8 => 6,
            0 => 2,
            1 => 0,
            _ => 4,
        };
        let inter = table(bits);
        let intra = if kind.is_intra() { table(bits) } else { inter };
        header.coefficient_tables = [intra, inter + 1];
        if structure != Structure::Progressive && !kind.is_intra() && !header.quarters {
            header.range.limit = header.range.limit.map(|limit| 2 * limit);
        }
        header.dc_table = bits.take(1) as usize;
        if kind.is_intra() && sequence.is_advanced && sequence.quantizer_changes != 0 {
            header.read_quantizer_changes(bits, sequence)?;
        }
        bits.check()?;
        Ok(header)
    }

    fn read_range(&mut self, bits: &mut BitReader, sequence: &Sequence, is_interlaced: bool) {
        let mut size = 0;
        if sequence.long_vectors {
            size = count(bits, false, 3) as u32;
        }
        self.range.bits = [size + 9 + (size >> 1), size + 8];
        self.range.limit = self.range.bits.map(|bits| 1 << (bits - 1));
        if is_interlaced && sequence.long_differences && self.kind == Kind::P {
            self.read_long_differences(bits);
        }
    }

    fn read_long_differences(&mut self, bits: &mut BitReader) {
        let which = count(bits, false, 3);
        self.range.long_differences = [which & 1 != 0, which & 2 != 0];
    }

    fn set_motion_mode(&mut self, mode: MotionMode) {
        self.quarters = matches!(mode, MotionMode::Quarter | MotionMode::Mixed);
        self.bicubic = mode != MotionMode::HalfBilinear;
        self.four_vectors = mode == MotionMode::Mixed;
    }

    fn read_p(
        &mut self,
        bits: &mut BitReader,
        sequence: &Sequence,
        plane: impl Fn(&mut BitReader) -> Result<Bitplane>,
    ) -> Result<()> {
        let structure = self.frame.structure;
        let is_field = structure == Structure::Fields;
        if is_field {
            self.two_fields = bits.flag();
            self.same_parity = !self.two_fields && bits.flag();
        }
        if sequence.is_advanced {
            self.read_range(bits, sequence, sequence.interlace);
        }
        let read_fade = |bits: &mut BitReader| (bits.take(6) as u8, bits.take(6) as u8);
        if structure == Structure::Interlaced {
            self.four_vectors = bits.flag();
            if bits.flag() {
                self.fades = Some([read_fade(bits); 2]);
            }
            self.skipped = plane(bits)?;
            self.mode_table = bits.take(2) as usize;
            self.read_frame_tables(bits);
            if self.four_vectors {
                self.four_vector_table = bits.take(2) as usize;
            }
            return Ok(());
        }

        let mut mode = read_motion_mode(bits, self.quantizer, true);
        if mode == MotionMode::Fade {
            mode = read_motion_mode(bits, self.quantizer, false);
            self.fades = Some(if is_field {
                let which = two_to_zero(bits);
                // A shift of 0 and a scale of 32 change nothing.
                let mut fades = [(32, 0); 2];
                if which != 1 {
                    fades[0] = read_fade(bits);
                }
                if which != 2 {
                    fades[1] = read_fade(bits);
                }
                fades
            } else {
                [read_fade(bits); 2]
            });
        }
        self.set_motion_mode(mode);
        if is_field {
            self.mode_table = bits.take(3) as usize;
            self.motion_table = bits.take(2 + u32::from(self.two_fields)) as usize;
            self.pattern_table = bits.take(3) as usize;
            if self.four_vectors {
                self.four_vector_table = bits.take(2) as usize;
            }
        } else {
            if self.four_vectors {
                self.four_vector_flags = plane(bits)?;
            }
            self.skipped = plane(bits)?;
            self.motion_table = bits.take(2) as usize;
            self.pattern_table = bits.take(2) as usize;
        }
        Ok(())
    }

    fn read_frame_tables(&mut self, bits: &mut BitReader) {
        self.motion_table = bits.take(2) as usize;
        self.pattern_table = bits.take(3) as usize;
        self.two_vector_table = bits.take(2) as usize;
    }

    fn read_b(
        &mut self,
        bits: &mut BitReader,
        sequence: &Sequence,
        plane: impl Fn(&mut BitReader) -> Result<Bitplane>,
    ) -> Result<()> {
        let structure = self.frame.structure;
        if structure == Structure::Interlaced {
            self.frame.fraction = read_fraction(bits)?;
            if self.frame.fraction == 0 {
                return Err(Error::Invalid("the place of a B picture is reserved"));
            }
        }
        if sequence.is_advanced {
            self.read_range(bits, sequence, false);
        }
        if structure != Structure::Progressive && sequence.long_differences {
            self.read_long_differences(bits);
        }
        match structure {
            Structure::Fields => {
                let mode = read_motion_mode(bits, self.quantizer, false);
                self.set_motion_mode(mode);
                self.two_fields = true;
                self.forward = plane(bits)?;
                self.mode_table = bits.take(3) as usize;
                self.motion_table = bits.take(3) as usize;
                self.pattern_table = bits.take(3) as usize;
                if self.four_vectors {
                    self.four_vector_table = bits.take(2) as usize;
                }
            }
            Structure::Interlaced => {
                bits.skip(1); // Brightness cannot change here.
                self.direct = plane(bits)?;
                self.skipped = plane(bits)?;
                self.mode_table = bits.take(2) as usize;
                self.read_frame_tables(bits);
                self.four_vector_table = bits.take(2) as usize;
            }
            Structure::Progressive => {
                self.set_motion_mode(match bits.flag() {
                    true => MotionMode::Quarter,
                    false => MotionMode::HalfBilinear,
                });
                self.direct = plane(bits)?;
                self.skipped = plane(bits)?;
                self.motion_table = bits.take(2) as usize;
                self.pattern_table = bits.take(2) as usize;
            }
        }
        Ok(())
    }

    fn read_quantizer_changes(&mut self, bits: &mut BitReader, sequence: &Sequence) -> Result<()> {
        const ALL_EDGES: u8 = 15;
        let mut edges = Some(ALL_EDGES);
        if sequence.quantizer_changes != 2 {
            if !bits.flag() {
                return Ok(());
            }
            edges = match bits.take(2) {
                0 => Some(ALL_EDGES),
                1 => Some([0b0011, 0b0110, 0b1100, 0b1001][bits.take(2) as usize]),
                2 => Some(1 << bits.take(2)),
                _ if bits.flag() => None,
                _ => {
                    self.half_step = 0;
                    self.quantizer_changes = QuantizerChanges::Any;
                    return Ok(());
                }
            };
        }
        let other = match bits.take(3) {
            7 => bits.take(5),
            difference => self.quantizer as u32 + difference + 1,
        };
        if !(1..32).contains(&other) {
            return Err(Error::Invalid("a quantizer is out of range"));
        }
        self.quantizer_changes = match edges {
            Some(edges) => QuantizerChanges::Edges(edges, other as u8),
            None => QuantizerChanges::Flag(other as u8),
        };
        Ok(())
    }
}
