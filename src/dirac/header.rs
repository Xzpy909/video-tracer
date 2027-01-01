//! The header of a sequence, which has everything that stays the same.

use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder};
use crate::picture::{ChromaFormat, check_size};

use super::numbers::Bits;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Sequence {
    pub width: usize,
    pub height: usize,
    pub chroma: ChromaFormat,
    pub interlaced: Option<FieldOrder>,
    pub pixel_aspect: Option<(u32, u32)>,
    pub bits: u32,
    pub color: Color,
    /// Each picture is a field.
    pub has_fields: bool,
    /// Rows and columns can have different wavelets, which came with version 3 of VC-2.
    pub has_row_wavelets: bool,
}

/// What a format usually has: the size, the kind of chroma, 1 for interlaced video with the top
/// field first and 2 with the other one, the ratio of a pixel, the range and the colors.
type Preset = (usize, usize, u32, u32, u32, u32, u32);

const PRESETS: [Preset; 21] = [
    (640, 480, 2, 0, 1, 1, 0),
    (176, 120, 2, 0, 2, 1, 1),
    (176, 144, 2, 0, 3, 1, 2),
    (352, 240, 2, 0, 2, 1, 1),
    (352, 288, 2, 0, 3, 1, 2),
    (704, 480, 2, 0, 2, 1, 1),
    (704, 576, 2, 0, 3, 1, 2),
    (720, 480, 1, 2, 2, 3, 1),
    (720, 576, 1, 1, 3, 3, 2),
    (1280, 720, 1, 0, 1, 3, 3),
    (1280, 720, 1, 0, 1, 3, 3),
    (1920, 1080, 1, 1, 1, 3, 3),
    (1920, 1080, 1, 1, 1, 3, 3),
    (1920, 1080, 1, 0, 1, 3, 3),
    (1920, 1080, 1, 0, 1, 3, 3),
    (2048, 1080, 0, 0, 1, 4, 4),
    (4096, 2160, 0, 0, 1, 4, 4),
    (3840, 2160, 1, 0, 1, 3, 3),
    (3840, 2160, 1, 0, 1, 3, 3),
    (7680, 4320, 1, 0, 1, 3, 3),
    (7680, 4320, 1, 0, 1, 3, 3),
];

/// The formats that have the bottom field first, if they are interlaced after all.
const BOTTOM_FIRST: [u32; 5] = [0, 1, 3, 5, 7];

const ASPECTS: [(u32, u32); 6] = [(1, 1), (10, 11), (12, 11), (40, 33), (16, 11), (4, 3)];

/// Takes a number that replaces the usual one, if there is any.
fn replace(bits: &mut Bits, value: &mut u32) {
    if bits.flag() {
        *value = bits.number();
    }
}

impl Sequence {
    pub fn read(data: &[u8]) -> Result<Sequence> {
        let bits = &mut Bits::new(data);
        let version = bits.number();
        // The smaller part of the version, the profile and the level.
        for _ in 0..3 {
            bits.number();
        }
        let format = bits.number();
        let preset = PRESETS.get(format as usize);
        let &(mut width, mut height, mut chroma, fields, mut aspect, mut range, mut color) =
            preset.ok_or(Error::Invalid("the format of the video"))?;
        if bits.flag() {
            width = bits.number() as usize;
            height = bits.number() as usize;
        }
        check_size(width, height)?;
        replace(bits, &mut chroma);
        let chroma = match chroma {
            0 => ChromaFormat::Yuv444,
            1 => ChromaFormat::Yuv422,
            2 => ChromaFormat::Yuv420,
            _ => return Err(Error::Invalid("the kind of chroma")),
        };
        let mut is_interlaced = fields.min(1);
        replace(bits, &mut is_interlaced);
        let interlaced = match is_interlaced {
            0 => None,
            1 if BOTTOM_FIRST.contains(&format) => Some(FieldOrder::BottomFirst),
            1 => Some(FieldOrder::TopFirst),
            _ => return Err(Error::Invalid("the kind of fields")),
        };
        // The number of frames in a second.
        if bits.flag() && bits.number() == 0 {
            bits.number();
            bits.number();
        }
        let mut custom_aspect = (0, 0);
        if bits.flag() {
            aspect = bits.number();
            if aspect == 0 {
                custom_aspect = (bits.number(), bits.number());
            }
        }
        let pixel_aspect = match aspect as usize {
            0 => custom_aspect,
            index @ 1..=6 => ASPECTS[index - 1],
            _ => return Err(Error::Invalid("the ratio of pixels")),
        };
        // What is free of noise at the edges.
        if bits.flag() {
            for _ in 0..4 {
                bits.number();
            }
        }
        replace(bits, &mut range);
        let (depth, full_range) = match range {
            0 => {
                let black = bits.number();
                let steps = bits.number();
                bits.number();
                bits.number();
                (steps.max(1).ilog2() + 1, black == 0)
            }
            1 => (8, true),
            2 => (8, false),
            3 => (10, false),
            4 => (12, false),
            _ => return Err(Error::Invalid("the range of the samples")),
        };
        if !(8..=16).contains(&depth) {
            return Err(Error::Unsupported("such a number of bits"));
        }
        let has_own_color = bits.flag();
        if has_own_color {
            color = bits.number();
        }
        let (mut primaries, mut transfer, mut matrix) = match color {
            0 | 3 => (1, 1, 1),
            1 => (6, 1, 5),
            2 => (5, 1, 5),
            4 => (1, 2, 1),
            _ => return Err(Error::Invalid("the colors")),
        };
        if has_own_color && color == 0 {
            if bits.flag() {
                primaries = match bits.number() {
                    1 => 6,
                    2 => 5,
                    _ => 1,
                };
            }
            if bits.flag() {
                matrix = match bits.number() {
                    0 => 1,
                    1 => 5,
                    _ => 2,
                };
            }
            if bits.flag() && bits.number() != 0 {
                transfer = 2;
            }
        }
        let has_fields = match bits.number() {
            0 => false,
            1 => true,
            _ => return Err(Error::Invalid("how pictures are stored")),
        };
        if bits.is_over() {
            return Err(Error::UnexpectedEnd);
        }
        let (x, y) = chroma.shifts(1);
        let rows = 1 << y << u32::from(has_fields);
        if !width.is_multiple_of(1 << x) || !height.is_multiple_of(rows) {
            return Err(Error::Invalid("the size does not fit the chroma"));
        }
        Ok(Sequence {
            width,
            height,
            chroma,
            interlaced,
            pixel_aspect: (pixel_aspect.0 > 0 && pixel_aspect.1 > 0).then_some(pixel_aspect),
            bits: depth,
            color: Color {
                primaries,
                transfer,
                matrix,
                full_range: Some(full_range),
            },
            has_fields,
            has_row_wavelets: version >= 3,
        })
    }

    /// The size of a plane in a picture.
    pub fn size(&self, plane: usize) -> (usize, usize) {
        let (x, y) = self.chroma.shifts(plane);
        let height = self.height >> u32::from(self.has_fields);
        (self.width >> x, height >> y)
    }
}
