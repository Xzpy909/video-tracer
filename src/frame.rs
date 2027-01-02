//! Decoded frames.

use std::fmt;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::picture::{ChromaFormat, Picture};
use crate::sensor::SensorPattern;

/// How to turn samples into colors, as code points of ITU-T H.273. 2 stands for
/// unspecified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    /// `ColourPrimaries`
    pub primaries: u8,
    /// `TransferCharacteristics`
    pub transfer: u8,
    /// `MatrixCoefficients`
    pub matrix: u8,
    /// Whether the samples use all values, and not only those from 16 to 235 or
    /// 240, or the same with more bits. `None` if the video does not say so. A
    /// container may know it then, and otherwise they rarely use all.
    pub full_range: Option<bool>,
}

impl Default for Color {
    fn default() -> Color {
        Color {
            primaries: 2,
            transfer: 2,
            matrix: 2,
            full_range: None,
        }
    }
}

/// The order of the two fields of a frame in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldOrder {
    /// The first row belongs to the field that comes first.
    TopFirst,
    /// The second row belongs to the field that comes first.
    BottomFirst,
}

/// What a decoder knows about a frame besides the samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrameInfo {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u8,
    pub alpha_depth: u8,
    pub pixel_aspect: Option<(u32, u32)>,
    pub color: Color,
    /// For samples as a sensor sees them.
    pub sensor: Option<SensorPattern>,
    pub interlaced: Option<FieldOrder>,
    /// How much longer than usual to show it, in halves of a frame.
    pub extra_fields: u8,
    pub is_key: bool,
    pub missing_macroblocks: usize,
    pub is_damaged: bool,
    pub timestamp: Option<i64>,
}

impl FrameInfo {
    pub fn new(width: usize, height: usize, timestamp: Option<i64>) -> FrameInfo {
        FrameInfo {
            width,
            height,
            bit_depth: 8,
            alpha_depth: 0,
            pixel_aspect: None,
            color: Color::default(),
            sensor: None,
            interlaced: None,
            extra_fields: 0,
            is_key: false,
            missing_macroblocks: 0,
            is_damaged: false,
            timestamp,
        }
    }
}

/// Makes both numbers of a ratio as small as possible.
pub(crate) fn reduce(a: u32, b: u32) -> (u32, u32) {
    let (mut x, mut y) = (a, b);
    while y > 0 {
        (x, y) = (y, x % y);
    }
    (a / x.max(1), b / x.max(1))
}

/// The samples of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Samples {
    Bytes(Arc<Picture<u8>>),
    Words(Arc<Picture<u16>>),
}

impl Samples {
    /// The number of planes.
    pub fn planes(&self) -> usize {
        match self {
            Samples::Bytes(picture) => picture.planes.len(),
            Samples::Words(picture) => picture.planes.len(),
        }
    }
}

/// A decoded frame: planes in the order Y, Cb, Cr. Gray video has only the first
/// one. After these there can be another one, which tells how opaque the picture is.
///
/// Some video has red, green and blue instead. Then [`Color::matrix`] is 0, and
/// the planes are in the order green, blue, red.
///
/// Cameras can also store what their sensor sees, before there are colors. Each sample then has only
/// one of them, and [`Frame::sensor`] tells which one. All samples are in a single plane, as in gray
/// video, and no colors are computed.
///
/// [`Frame::rows`] gives the samples of video with 8 bits, and
/// [`Frame::rows_16`] those of video with more.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub(crate) samples: Samples,
    pub(crate) info: FrameInfo,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("chroma_format", &self.chroma_format())
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Frame {
    /// A frame that another library decoded, for [`Enhancer`](crate::Enhancer). The planes are
    /// in the order Y, Cb, Cr, without gaps between the rows. If the size is odd, Cb and Cr
    /// have samples for the last column and row too. Samples have 8 bits.
    ///
    /// # Errors
    ///
    /// If there are not as many planes and samples as the size and the format need.
    pub fn from_planes(
        (width, height): (usize, usize),
        chroma: ChromaFormat,
        planes: &[&[u8]],
        timestamp: Option<i64>,
    ) -> Result<Frame> {
        let picture = Picture::from_planes((width, height), chroma, planes)?;
        Ok(Frame {
            samples: Samples::Bytes(Arc::new(picture)),
            info: FrameInfo::new(width, height, timestamp),
        })
    }

    /// The same for samples with 9 to 16 bits.
    ///
    /// # Errors
    ///
    /// If there are not as many planes and samples as the size and the format need, or if a
    /// sample is too large.
    pub fn from_planes_16(
        (width, height): (usize, usize),
        chroma: ChromaFormat,
        bit_depth: u8,
        planes: &[&[u16]],
        timestamp: Option<i64>,
    ) -> Result<Frame> {
        let is_large = |sample: &u16| u32::from(*sample) >> bit_depth != 0;
        if !matches!(bit_depth, 9..=16) || planes.iter().any(|plane| plane.iter().any(is_large)) {
            return Err(Error::Invalid("the number of bits"));
        }
        let picture = Picture::from_planes((width, height), chroma, planes)?;
        Ok(Frame {
            samples: Samples::Words(Arc::new(picture)),
            info: FrameInfo {
                bit_depth,
                ..FrameInfo::new(width, height, timestamp)
            },
        })
    }

    /// Width of the picture in luma samples.
    pub fn width(&self) -> usize {
        self.info.width
    }

    /// Height of the picture in luma samples.
    pub fn height(&self) -> usize {
        self.info.height
    }

    /// What was given to [`Decoder::decode`](crate::Decoder::decode) along with
    /// this frame.
    pub fn timestamp(&self) -> Option<i64> {
        self.info.timestamp
    }

    /// How many samples Cb and Cr have.
    pub fn chroma_format(&self) -> ChromaFormat {
        match &self.samples {
            Samples::Bytes(picture) => picture.chroma,
            Samples::Words(picture) => picture.chroma,
        }
    }

    /// 3, or 1 for gray video, and one more if the last one tells how opaque the
    /// picture is.
    pub fn plane_count(&self) -> usize {
        self.samples.planes()
    }

    /// Width and height of a plane: 0 for Y, 1 for Cb, 2 for Cr. Both are 0 if there is no
    /// such plane.
    pub fn plane_size(&self, plane: usize) -> (usize, usize) {
        if plane >= self.plane_count() {
            return (0, 0);
        }
        let (x, y) = self.chroma_format().shifts(plane);
        (
            self.width().div_ceil(1 << x),
            self.height().div_ceil(1 << y),
        )
    }

    /// Bits per sample of a plane, or 0 if there is no such plane.
    pub fn bit_depth(&self, plane: usize) -> u8 {
        match (plane, self.chroma_format()) {
            _ if plane >= self.plane_count() => 0,
            (3, _) | (1, ChromaFormat::Gray) => self.info.alpha_depth,
            _ => self.info.bit_depth,
        }
    }

    /// The rows of a plane from top to bottom, if there is such a plane and the
    /// video has 8 bits per sample.
    pub fn rows(&self, plane: usize) -> Option<impl ExactSizeIterator<Item = &[u8]>> {
        match &self.samples {
            Samples::Bytes(picture) => self.visible(picture, plane),
            Samples::Words(_) => None,
        }
    }

    /// The rows of a plane from top to bottom, if there is such a plane and the
    /// video has more than 8 bits per sample. Values go up to 2^[`Frame::bit_depth`] - 1.
    pub fn rows_16(&self, plane: usize) -> Option<impl ExactSizeIterator<Item = &[u16]>> {
        match &self.samples {
            Samples::Words(picture) => self.visible(picture, plane),
            Samples::Bytes(_) => None,
        }
    }

    fn visible<'a, S>(
        &self,
        picture: &'a Picture<S>,
        plane: usize,
    ) -> Option<impl ExactSizeIterator<Item = &'a [S]> + use<'a, S>> {
        let (width, height) = self.plane_size(plane);
        let plane = picture.planes.get(plane)?;
        let rows = plane.samples.chunks_exact(plane.width).take(height);
        Some(rows.map(move |row| &row[..width]))
    }

    /// The width of a pixel and its height in relation to it, if the video says
    /// so. A container can say something else, and is usually right then.
    pub fn pixel_aspect(&self) -> Option<(u32, u32)> {
        self.info.pixel_aspect
    }

    /// How to turn samples into colors.
    pub fn color(&self) -> Color {
        self.info.color
    }

    /// For samples as the sensor of a camera sees them, what color each one has. Everything else has
    /// `None`.
    pub fn sensor(&self) -> Option<SensorPattern> {
        self.info.sensor
    }

    /// For interlaced video the order of the fields, and `None` if all rows
    /// belong to the same moment.
    pub fn interlaced(&self) -> Option<FieldOrder> {
        self.info.interlaced
    }

    /// How much longer than usual to show the frame, in halves of a frame. This
    /// is how film at 24 frames per second gets to 30.
    pub fn extra_fields(&self) -> u8 {
        self.info.extra_fields
    }

    /// Whether it can be decoded without any other frame.
    pub fn is_key(&self) -> bool {
        self.info.is_key
    }

    /// Number of macroblocks that were lost or damaged. They are filled in from
    /// another frame.
    pub fn missing_macroblocks(&self) -> usize {
        self.info.missing_macroblocks
    }

    /// Whether parts of the frame may look wrong, because something is missing
    /// here or in a frame that this one was predicted from.
    pub fn is_damaged(&self) -> bool {
        self.info.is_damaged
    }
}
