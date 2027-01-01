//! TSCC, the first format of Camtasia, which records the screen. It is Microsoft RLE, packed
//! with zlib.

use super::microsoft_rle::draw_runs;
use super::{Canvas, Draw, IsWhole, Pixels};
use crate::error::Result;
use crate::inflate::{inflate, skip_header};

#[derive(Default)]
pub(crate) struct Tscc;

impl Draw for Tscc {
    const BLOCK: usize = 1;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 24;

    fn pixels(bits: u16) -> Option<Pixels> {
        match bits {
            8 => Some(Pixels::Numbers),
            16 => Some(Pixels::Bits15),
            24 | 32 => Some(Pixels::Rgb),
            _ => None,
        }
    }

    /// Two zeros stand for a picture that is the same.
    fn has_picture(&self, data: &[u8]) -> bool {
        skip_header(data).is_ok()
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (width, height): (usize, usize),
        bits: u16,
    ) -> Result<IsWhole> {
        // Even if there are two more bytes for each pixel, it is not more than this.
        let most = ((width * usize::from(bits)).div_ceil(8) + 3 * width + 2) * height + 2;
        draw_runs(&inflate(data, most)?, canvas, (width, height), bits)
    }
}
