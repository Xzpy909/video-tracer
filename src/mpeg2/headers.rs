//! Everything above the slices: sequence and picture headers.

use super::tables::INTRA_MATRIX;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::Color;
use crate::picture::{ChromaFormat, check_size};
use crate::scan::ZIGZAG;

/// The four quantiser matrices, by rows: for intra and other luma blocks, and
/// then the same for chroma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Matrices(pub [[u8; 64]; 4]);

impl Matrices {
    const DEFAULT: Matrices = Matrices([INTRA_MATRIX, [16; 64], INTRA_MATRIX, [16; 64]]);

    fn read(bits: &mut BitReader) -> [u8; 64] {
        let mut matrix = [0; 64];
        for at in ZIGZAG {
            // 0 is not allowed. FFmpeg takes it for 1 too.
            matrix[usize::from(at)] = bits.take(8).max(1) as u8;
        }
        matrix
    }

    /// Reads a `quant_matrix_extension`.
    pub fn update(&mut self, bits: &mut BitReader) -> Result<()> {
        for index in 0..4 {
            if bits.flag() {
                let matrix = Matrices::read(bits);
                self.0[index] = matrix;
                if index < 2 {
                    self.0[index + 2] = matrix;
                }
            }
        }
        bits.check()
    }
}

/// A `sequence_header` and its extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Sequence {
    pub width: usize,
    pub height: usize,
    /// MPEG-1 streams have no `sequence_extension`.
    pub is_mpeg1: bool,
    pub is_progressive: bool,
    pub chroma: ChromaFormat,
    pub low_delay: bool,
    pub color: Color,
    aspect_code: u32,
    display_size: Option<(u32, u32)>,
}

impl Sequence {
    /// Reads a `sequence_header`.
    pub fn parse(bits: &mut BitReader) -> Result<(Sequence, Matrices)> {
        let (width, height) = (bits.take(12) as usize, bits.take(12) as usize);
        let aspect_code = bits.take(4);
        // Frame rate, bit rate, marker and buffer size.
        bits.skip(4 + 18 + 1 + 10 + 1);
        let mut matrices = Matrices::DEFAULT;
        for index in 0..2 {
            if bits.flag() {
                let matrix = Matrices::read(bits);
                matrices.0[index] = matrix;
                matrices.0[index + 2] = matrix;
            }
        }
        bits.check()?;
        let sequence = Sequence {
            width,
            height,
            is_mpeg1: true,
            is_progressive: true,
            chroma: ChromaFormat::Yuv420,
            low_delay: false,
            color: Color::default(),
            aspect_code,
            display_size: None,
        };
        Ok((sequence, matrices))
    }

    /// Reads a `sequence_extension`.
    pub fn extend(&mut self, bits: &mut BitReader) -> Result<()> {
        // Profile and level.
        bits.skip(8);
        let is_progressive = bits.flag();
        let chroma = match bits.take(2) {
            1 => ChromaFormat::Yuv420,
            2 => ChromaFormat::Yuv422,
            3 => ChromaFormat::Yuv444,
            _ => return Err(Error::Invalid("chroma_format")),
        };
        let (width, height) = (bits.take(2) as usize, bits.take(2) as usize);
        // Bit rate, marker and buffer size.
        bits.skip(12 + 1 + 8);
        let low_delay = bits.flag();
        bits.check()?;
        self.is_mpeg1 = false;
        self.is_progressive = is_progressive;
        self.chroma = chroma;
        self.width = (self.width & 0xfff) | width << 12;
        self.height = (self.height & 0xfff) | height << 12;
        self.low_delay = low_delay;
        Ok(())
    }

    /// Reads a `sequence_display_extension`.
    pub fn extend_display(&mut self, bits: &mut BitReader) -> Result<()> {
        bits.skip(3);
        if bits.flag() {
            self.color = Color {
                primaries: bits.take(8) as u8,
                transfer: bits.take(8) as u8,
                matrix: bits.take(8) as u8,
                full_range: false,
            };
        }
        let width = bits.take(14);
        bits.skip(1);
        let height = bits.take(14);
        bits.check()?;
        self.display_size = Some((width, height)).filter(|&(w, h)| w > 0 && h > 0);
        Ok(())
    }

    /// Whether pictures of this size can be decoded.
    pub fn check(&self) -> Result<()> {
        check_size(self.width, self.height)
    }

    /// The width of a picture in macroblocks.
    pub fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    /// The height of a frame in macroblocks. Interlaced video has as many for
    /// both fields.
    pub fn rows(&self) -> usize {
        match self.is_progressive {
            true => self.height.div_ceil(16),
            false => 2 * self.height.div_ceil(32),
        }
    }

    pub fn pixel_aspect(&self) -> Option<(u32, u32)> {
        if self.is_mpeg1 {
            // The height of a pixel in relation to its width, times 10000.
            const HEIGHTS: [u32; 14] = [
                10000, 6735, 7031, 7615, 8055, 8437, 8935, 9157, 9815, 10255, 10695, 10950, 11575,
                12015,
            ];
            let height = *HEIGHTS.get((self.aspect_code as usize).checked_sub(1)?)?;
            return Some(reduce(10000, height));
        }
        let (x, y) = match self.aspect_code {
            1 => return Some((1, 1)),
            2 => (4, 3),
            3 => (16, 9),
            4 => (221, 100),
            _ => return None,
        };
        // It is the aspect ratio of what is to be shown, which can be less than
        // the whole picture.
        let whole = (self.width as u32, self.height as u32);
        let (width, height) = self.display_size.unwrap_or(whole);
        Some(reduce(x * height, y * width))
    }
}

fn reduce(a: u32, b: u32) -> (u32, u32) {
    let (mut x, mut y) = (a, b);
    while y > 0 {
        (x, y) = (y, x % y);
    }
    (a / x.max(1), b / x.max(1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    I,
    P,
    B,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Structure {
    Frame,
    /// The top field is 0, and the bottom field 1.
    Field(usize),
}

/// A `picture_header` and its `picture_coding_extension`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PictureHeader {
    pub kind: Kind,
    /// For MPEG-1, whether vectors are in steps of whole samples.
    pub full_pixels: [bool; 2],
    /// How many bits of each vector come after its code, first by direction and
    /// then for x and y.
    pub vector_bits: [[u32; 2]; 2],
    pub dc_precision: u32,
    pub structure: Structure,
    pub top_field_first: bool,
    /// `frame_pred_frame_dct`
    pub is_simple: bool,
    pub has_concealment_vectors: bool,
    pub nonlinear_scale: bool,
    pub other_intra_codes: bool,
    pub alternate_scan: bool,
    pub repeat_first_field: bool,
    pub is_progressive: bool,
    pub has_extension: bool,
}

impl PictureHeader {
    /// Reads a `picture_header`.
    pub fn parse(bits: &mut BitReader) -> Result<PictureHeader> {
        // The place in the order of the frames, which we know without it.
        bits.skip(10);
        let kind = match bits.take(3) {
            1 => Kind::I,
            2 => Kind::P,
            3 => Kind::B,
            4 => return Err(Error::Unsupported("D pictures")),
            _ => return Err(Error::Invalid("picture_coding_type")),
        };
        bits.skip(16);
        let mut full_pixels = [false; 2];
        let mut vector_bits = [[0; 2]; 2];
        let directions = [Kind::I, Kind::P, Kind::B].iter().position(|&k| k == kind);
        for direction in 0..directions.unwrap_or(0) {
            full_pixels[direction] = bits.flag();
            // For MPEG-2 the extension has the real values.
            vector_bits[direction] = [bits.take(3).saturating_sub(1); 2];
        }
        bits.check()?;
        Ok(PictureHeader {
            kind,
            full_pixels,
            vector_bits,
            dc_precision: 0,
            structure: Structure::Frame,
            top_field_first: false,
            is_simple: true,
            has_concealment_vectors: false,
            nonlinear_scale: false,
            other_intra_codes: false,
            alternate_scan: false,
            repeat_first_field: false,
            is_progressive: true,
            has_extension: false,
        })
    }

    /// Reads a `picture_coding_extension`.
    pub fn extend(&mut self, bits: &mut BitReader) -> Result<()> {
        self.full_pixels = [false; 2];
        for vector_bits in self.vector_bits.iter_mut().flatten() {
            // 15 is for directions that are not used, and 0 is not allowed.
            *vector_bits = bits.take(4).saturating_sub(1).min(8);
        }
        self.dc_precision = bits.take(2);
        self.structure = match bits.take(2) {
            1 => Structure::Field(0),
            2 => Structure::Field(1),
            3 => Structure::Frame,
            _ => return Err(Error::Invalid("picture_structure")),
        };
        self.top_field_first = bits.flag();
        self.is_simple = bits.flag() && self.structure == Structure::Frame;
        self.has_concealment_vectors = bits.flag();
        self.nonlinear_scale = bits.flag();
        self.other_intra_codes = bits.flag();
        self.alternate_scan = bits.flag();
        self.repeat_first_field = bits.flag();
        // `chroma_420_type`
        bits.skip(1);
        self.is_progressive = bits.flag();
        self.has_extension = true;
        bits.check()
    }
}
