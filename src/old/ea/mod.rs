//! The videos in games of Electronic Arts. CMV and TGV have pixels with a palette. TGQ, TQI and
//! MAD split the picture into blocks with a transform, as MPEG does.
//!
//! A packet is a chunk of the file with its name and size in front, except for TQI.

pub(crate) mod cmv;
pub(crate) mod mad;
#[cfg(test)]
mod random;
pub(crate) mod tgq;
pub(crate) mod tgv;
pub(crate) mod tqi;

use std::sync::Arc;

use super::{Bytes, Canvas, Palette};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::mpeg2::tables::{COEFFICIENTS_0, END, ESCAPE};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// The name and the size of a chunk.
const PREAMBLE: usize = 8;

/// Reads some colors of a palette, as far as there are any.
fn read_colors(bytes: &mut Bytes, palette: &mut Palette, first: usize, count: usize) {
    for color in palette.iter_mut().skip(first).take(count) {
        let Ok(new) = bytes.array() else { break };
        *color = new;
    }
}

/// Copies a block of 4x4 pixels from another picture. What is outside of it is 0 if `is_cut`, and
/// otherwise nothing is copied then. Returns whether all was inside.
fn copy_block(
    canvas: &mut Canvas,
    from: &Canvas,
    (x, y): (usize, usize),
    vector: (i32, i32),
    is_cut: bool,
) -> bool {
    let (left, top) = (x as i32 + vector.0, y as i32 + vector.1);
    let pixel = |x: i32, y: i32| {
        let (x, y) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        (x < from.width && y < from.height).then(|| from.pixels[y * from.width + x])
    };
    let is_inside = pixel(left, top).is_some() && pixel(left + 3, top + 3).is_some();
    if is_inside || is_cut {
        canvas.block(x, y, |at| {
            let at = at as i32;
            pixel(left + at % 4, top + at / 4).unwrap_or(0)
        });
    }
    is_inside
}

/// The coefficients of a block by rows.
type Block = [i16; 64];

/// What coefficients are multiplied with for the [`transform`], if all of them should count the
/// same. 1 is 4096 here. These are products of one factor for the column and one for the row:
/// `1 / (cos(i * PI / 16) * sqrt(2))`, or 1 for the first one.
fn scales() -> [i32; 64] {
    const FACTORS: [i64; 8] = [
        262_144, 188_995, 200_636, 222_935, 262_144, 333_646, 484_379, 950_143,
    ];
    std::array::from_fn(|at| ((FACTORS[at / 8] * FACTORS[at % 8] + (1 << 23)) >> 24) as i32)
}

/// Half of the inverse transform.
#[inline(always)]
fn transform_8(v: [i32; 8]) -> [i32; 8] {
    /// `1 / sqrt(2)` with 8 bits.
    const ROOT: i32 = 181;
    /// These have 9 bits: `cos(PI / 8) * sqrt(2)`, `sin(PI / 8) * sqrt(2)` and `sin(PI / 8)`.
    const COS: i32 = 669;
    const SIN: i32 = 277;
    const HALF: i32 = 196;
    let (sum_17, other_17) = (v[1] + v[7], v[1] - v[7]);
    let (sum_53, other_53) = (v[5] + v[3], v[5] - v[3]);
    let sum_26 = v[2] + v[6];
    let turned = (ROOT * (v[2] - v[6])) >> 8;
    let (sum_04, other_04) = (v[0] + v[4], v[0] - v[4]);
    let high = ((COS - HALF) * other_17 - HALF * other_53) >> 9;
    let low = ((SIN + HALF) * other_53 + HALF * other_17) >> 9;
    let middle = (ROOT * (sum_17 - sum_53)) >> 8;
    let odd = [high + sum_17 + sum_53, high + middle, low + middle, low];
    let even = [
        sum_04 + sum_26 + turned,
        other_04 + turned,
        other_04 - turned,
        sum_04 - sum_26 - turned,
    ];
    std::array::from_fn(|at| match at {
        0..4 => even[at] + odd[at],
        _ => even[7 - at] - odd[7 - at],
    })
}

/// The inverse transform. It has its own way to round.
fn transform(block: &Block) -> [u8; 64] {
    let mut columns = [[0i32; 8]; 8];
    for (x, column) in columns.iter_mut().enumerate() {
        let mut values = std::array::from_fn(|y| i32::from(block[8 * y + x]));
        if x == 0 {
            values[0] = i32::from(block[0].wrapping_add(4));
        }
        *column = transform_8(values).map(|value| i32::from(value as i16));
    }
    let mut samples = [0; 64];
    for (y, row) in samples.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let values = transform_8(std::array::from_fn(|x| columns[x][y]));
        *row = values.map(|value| (value >> 4).clamp(0, 255) as u8);
    }
    samples
}

/// Where a block of a macroblock is: its plane, and the place of its first sample there. Four
/// blocks of luma come first, and then Cb and Cr.
fn place(index: usize, (x, y): (usize, usize)) -> (usize, (usize, usize)) {
    match index {
        0..4 => (0, (16 * x + 8 * (index % 2), 16 * y + 8 * (index / 2))),
        _ => (index - 3, (8 * x, 8 * y)),
    }
}

fn put(plane: &mut Plane<u8>, (x, y): (usize, usize), block: &[u8; 64]) {
    let rows = plane.samples[y * plane.width..].chunks_mut(plane.width);
    for (row, samples) in rows.zip(block.as_chunks::<8>().0) {
        row[x..x + 8].copy_from_slice(samples);
    }
}

/// An empty picture with whole macroblocks.
fn new_picture(width: usize, height: usize) -> Result<Picture<u8>> {
    let (width, height) = (width.next_multiple_of(16), height.next_multiple_of(16));
    let mut picture = Picture::new(width, height, ChromaFormat::Yuv420, 3, 128)?;
    picture.planes[0].samples.fill(0);
    Ok(picture)
}

fn show(
    picture: Arc<Picture<u8>>,
    (width, height): (usize, usize),
    timestamp: Option<i64>,
    is_key: bool,
    missing: usize,
    output: &mut Output,
) {
    let mut info = FrameInfo::new(width, height, timestamp);
    info.is_key = is_key;
    info.missing_macroblocks = missing;
    info.is_damaged = missing > 0;
    let samples = Samples::Bytes(picture);
    output.show(Frame { samples, info });
}

/// The codes of MPEG-1 for coefficients.
fn coefficient_codes() -> Vlc {
    Vlc::new(COEFFICIENTS_0)
}

/// Reads the coefficients after the first one. `escape` reads how many zeros there are before a
/// value and the value itself, if there is no code for them.
#[inline(always)]
fn read_coefficients(
    bits: &mut BitReader,
    codes: &Vlc,
    weights: &[i32; 64],
    block: &mut Block,
    escape: impl Fn(&mut BitReader) -> (usize, i32),
) -> Result<()> {
    let mut at = 0;
    loop {
        let (zeros, value) = match codes.read(bits)? {
            END => return bits.check(),
            ESCAPE => escape(bits),
            code => {
                let value = i32::from(code & 0xff);
                let value = if bits.flag() { -value } else { value };
                (usize::from(code >> 8), value)
            }
        };
        at += zeros + 1;
        let place = ZIGZAG.get(at);
        let place = usize::from(*place.ok_or(Error::Invalid("too many coefficients"))?);
        // All of them are odd, as in MPEG-1.
        let size = (((value.abs() * weights[place]) >> 4) - 1) | 1;
        block[place] = if value < 0 { -size } else { size } as i16;
    }
}
