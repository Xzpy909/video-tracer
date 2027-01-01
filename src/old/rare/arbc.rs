//! Gryphon's Anim Compressor (ARBC). A packet fills parts of tiles with one color after the other.

use super::*;

#[derive(Default)]
pub(crate) struct Arbc;

/// Fills some tiles with a color. Each bit of a mask stands for a sixteenth of a tile. Returns how
/// many pixels were drawn.
fn fill(bytes: &mut Bytes, canvas: &mut Canvas, side: usize, color: u32) -> Result<usize> {
    let count = bytes.small_word()?;
    let (step, mut drawn) = (side / 4, 0);
    for _ in 0..count {
        let [top, left] = bytes.array()?.map(|at: u8| usize::from(at) * side);
        let mask = bytes.small_word()?;
        for at in (0..16).filter(|at| mask >> (15 - at) & 1 == 1) {
            let (x, y) = (left + at % 4 * step, top + at / 4 * step);
            for y in y..canvas.height.min(y + step) {
                // The last row comes first.
                let pixels = canvas.row(canvas.height - 1 - y);
                let pixels = pixels.iter_mut().skip(x).take(step);
                drawn += pixels.len();
                pixels.for_each(|pixel| *pixel = color);
            }
        }
    }
    Ok(drawn)
}

impl Draw for Arbc {
    const BLOCK: usize = 1;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 24;

    fn pixels(_: u16) -> Option<Pixels> {
        Some(Pixels::Rgb)
    }

    /// The header can say that there are no colors.
    fn has_picture(&self, data: &[u8]) -> bool {
        !data.is_empty() && data.get(8..10) != Some(&[0; 2])
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (width, height): (usize, usize),
        _: u16,
    ) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        bytes.take(8)?;
        let mut drawn = 0;
        for _ in 0..bytes.small_word()? {
            let [red, _, green, _, blue, _, sides] = bytes.array()?;
            let color = u32::from_be_bytes([0, red, green, blue]);
            for (bit, side) in [(4, 1024), (3, 256), (2, 64), (1, 16), (0, 4)] {
                if sides >> bit & 1 == 1 {
                    drawn += fill(&mut bytes, canvas, side, color)?;
                }
            }
        }
        Ok(drawn >= width * height)
    }
}
