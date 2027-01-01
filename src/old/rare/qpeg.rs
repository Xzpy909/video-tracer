//! Q-team QPEG, with pixels that are numbers of colors. Rows go from the bottom to the top.

use super::*;

/// The sizes of blocks that move.
pub(super) const WIDTHS: [usize; 16] = [0, 32, 24, 8, 24, 16, 32, 16, 8, 16, 32, 32, 8, 16, 24, 4];
pub(super) const HEIGHTS: [usize; 16] = [0, 32, 32, 32, 24, 16, 16, 32, 16, 8, 24, 8, 8, 24, 16, 4];

#[derive(Default)]
pub(crate) struct Qpeg;

/// The place of the next pixel.
struct Place {
    x: usize,
    /// The number of rows that are left, with this one.
    left: usize,
    width: usize,
}

impl Place {
    fn go(&mut self, count: usize) {
        self.x += count;
        self.left = self.left.saturating_sub(self.x / self.width);
        self.x %= self.width;
    }

    /// Writes some pixels. What is behind the last one is lost.
    fn write(&mut self, canvas: &mut Canvas, pixels: impl IntoIterator<Item = u8>) {
        for pixel in pixels {
            if self.left == 0 {
                return;
            }
            canvas.row(self.left - 1)[self.x] = pixel.into();
            self.go(1);
        }
    }
}

/// Draws a whole picture.
fn draw_all(bytes: &mut Bytes, canvas: &mut Canvas, place: &mut Place) -> Result<IsWhole> {
    while place.left > 0 && !bytes.0.is_empty() {
        let code = bytes.byte()?;
        let mut more = |count: usize, first: u8| {
            let more = bytes.take(count)?.iter();
            Ok(more.fold(usize::from(first), |value, &byte| {
                value << 8 | usize::from(byte)
            }))
        };
        let run = match code {
            0xfc => break,
            0xf8.. => more(2, code & 7)? + 2,
            0xf0.. => more(1, code & 7)? + 2,
            0xe0.. => usize::from(code & 15) + 2,
            _ => {
                let count = match code {
                    0xc0.. => more(2, code & 31)?,
                    0x80.. => more(1, code & 63)?,
                    _ => code.into(),
                };
                place.write(canvas, bytes.take(count + 1)?.iter().copied());
                continue;
            }
        };
        place.write(canvas, std::iter::repeat_n(bytes.byte()?, run));
    }
    Ok(place.left == 0)
}

/// Copies a block from the last picture, where the place is its bottom left corner.
fn copy(canvas: &mut Canvas, last: &[u32], place: &Place, code: u8, vector: u8) {
    let (width, height) = (
        WIDTHS[usize::from(code & 15)],
        HEIGHTS[usize::from(code & 15)],
    );
    let signed = |value: u8| isize::from((value as i8) << 4 >> 4);
    let from = place.x.checked_add_signed(signed(vector >> 4));
    // The row behind the block.
    let bottom = place.left.checked_add_signed(-signed(vector & 15));
    let (Some(from), Some(bottom)) = (from, bottom) else {
        return;
    };
    // FFmpeg also leaves out blocks that touch the top.
    let is_inside = from.max(place.x) + width <= canvas.width
        && bottom.min(place.left) > height
        && bottom <= canvas.height;
    if is_inside {
        for back in 1..=height {
            let row = &last[(bottom - back) * canvas.width + from..][..width];
            canvas.row(place.left - back)[place.x..][..width].copy_from_slice(row);
        }
    }
}

/// Draws what is different from the last picture.
fn draw_changes(
    bytes: &mut Bytes,
    canvas: &mut Canvas,
    place: &mut Place,
    kind: u8,
    colors: &[u8],
) -> Result<()> {
    let last = match kind {
        1 => canvas.pixels.clone(),
        _ => Vec::new(),
    };
    while place.left > 0 && !bytes.0.is_empty() {
        let mut code = bytes.byte()?;
        while kind > 0 && code >= 0xf0 {
            if kind == 1 {
                copy(canvas, &last, place, code, bytes.byte()?);
            }
            code = bytes.byte()?;
        }
        let count = usize::from(code & 31) + 1;
        match code {
            0xe0 => break,
            0xe1.. => place.write(canvas, std::iter::repeat_n(bytes.byte()?, count)),
            0xc0.. => place.write(canvas, bytes.take(count)?.iter().copied()),
            0x80 => place.go(usize::from(bytes.byte()?) + 64),
            0x81 => place.go(usize::from(bytes.byte()?) + 320),
            0x82.. => place.go(usize::from(code & 63)),
            0 => place.go(1),
            _ => place.write(canvas, [colors[usize::from(code)]]),
        }
    }
    Ok(())
}

impl Draw for Qpeg {
    const BLOCK: usize = 1;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 8;

    fn pixels(_: u16) -> Option<Pixels> {
        Some(Pixels::Numbers)
    }

    fn has_picture(&self, data: &[u8]) -> bool {
        !data.is_empty()
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (width, height): (usize, usize),
        _: u16,
    ) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        bytes.take(4)?;
        let colors = bytes.take(128)?;
        let [_, kind] = bytes.array()?;
        let place = &mut Place {
            x: 0,
            left: height,
            width,
        };
        if kind == 16 {
            return draw_all(&mut bytes, canvas, place);
        }
        draw_changes(&mut bytes, canvas, place, kind, colors)?;
        Ok(false)
    }
}
