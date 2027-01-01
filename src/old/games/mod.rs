//! The videos in games for PCs by several companies in the 1990s, most of them with pixels that
//! are numbers of colors in a palette. A packet is what the file has for one picture.

pub(crate) mod c93;
pub(crate) mod four_x;
pub(crate) mod hnm;
pub(crate) mod mve;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_blocks;
#[cfg(test)]
mod random_smush;
pub(crate) mod smush;
pub(crate) mod vmd;
pub(crate) mod vqa;
pub(crate) mod xan;
pub(crate) mod xan_yuv;

use super::{Canvas, Palette, Pixels};
use crate::error::{Error, Result};
use crate::output::Output;

/// Adds 2 bits to the 6 that VGA cards have for each color.
fn from_vga(color: [u8; 3]) -> [u8; 3] {
    color.map(|value| value << 2 | value >> 4 & 3)
}

/// Colors with 6 bits for each of red, green and blue.
fn vga_palette(colors: &[u8]) -> Box<Palette> {
    let mut palette = Box::new([[0; 3]; 256]);
    for (color, &new) in palette.iter_mut().zip(colors.as_chunks().0) {
        *color = from_vga(new);
    }
    palette
}

/// Repeats what is `distance` before the end. The two may overlap.
fn repeat(data: &mut Vec<u8>, distance: usize, count: usize) -> Result<()> {
    let start = data.len().checked_sub(distance);
    let start = start.ok_or(Error::Invalid("a copy from before the start"))?;
    if distance >= count {
        data.extend_from_within(start..start + count);
    } else {
        (start..start + count).for_each(|at| data.push(data[at]));
    }
    Ok(())
}

/// Gives out a picture, damaged or not. `result` says whether all of it is new.
pub(super) fn show(
    canvas: &Canvas,
    (kind, palette): (Pixels, &Palette),
    result: Result<bool>,
    is_damaged: &mut bool,
    timestamp: Option<i64>,
    output: &mut Output,
) -> Result<()> {
    let is_key = result == Ok(true);
    *is_damaged = result.is_err() || *is_damaged && !is_key;
    let size = (canvas.width, canvas.height);
    canvas.show(
        size,
        kind,
        palette,
        timestamp,
        (is_key, *is_damaged),
        output,
    )?;
    result.map(|_| ())
}
