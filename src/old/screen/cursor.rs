//! The mouse, which some formats only draw on top of what they show.

use super::*;

/// What the colors of a [`Cursor`] are.
pub(super) enum Colors {
    /// Black, white and nothing.
    BlackAndWhite,
    /// Blue, green, red and how opaque the pixel is.
    Full,
    /// The same the other way around: how opaque it is comes first, then blue, green and red.
    AlphaFirst,
}

/// The picture of the mouse.
pub(super) struct Cursor {
    /// The pixel in it that is at the place of the mouse.
    center: (i64, i64),
    width: usize,
    /// How opaque the pixel is, then blue, green and red.
    colors: Vec<[u8; 4]>,
}

impl Cursor {
    pub fn read(
        center: (usize, usize),
        (width, height): (usize, usize),
        kind: Colors,
        data: &mut Bytes,
    ) -> Result<Cursor> {
        if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
            return Err(Error::Invalid("the size of the mouse"));
        }
        let bits = width.next_multiple_of(32);
        // This is there for screens that do not have more colors.
        let mask = data.take(bits / 8 * height)?;
        let count = match kind {
            Colors::BlackAndWhite => mask.len(),
            _ => 4 * width * height,
        };
        let data = data.take(count)?;
        let pixels = data.as_chunks().0.iter();
        let colors = match kind {
            Colors::BlackAndWhite => {
                let places = (0..height).flat_map(|y| (0..width).map(move |x| y * bits + x));
                let flag = |bytes: &[u8], at: usize| bytes[at / 8] & 0x80 >> (at % 8) > 0;
                let color = |at| match flag(mask, at) {
                    true => [0; 4],
                    false if flag(data, at) => [255; 4],
                    false => [255, 0, 0, 0],
                };
                places.map(color).collect()
            }
            Colors::Full => pixels
                .map(|&[blue, green, red, alpha]| [alpha, blue, green, red])
                .collect(),
            Colors::AlphaFirst => pixels.copied().collect(),
        };
        let center = match center.0 > width || center.1 > height {
            true => (center.0.min(width - 1), center.1.min(height - 1)),
            false => center,
        };
        Ok(Cursor {
            center: (center.0 as i64, center.1 as i64),
            width,
            colors,
        })
    }

    /// Draws it on a picture with three bytes for each pixel.
    pub fn draw(&self, place: (i32, i32), screen: &mut Screen) {
        let (left, top) = (
            i64::from(place.0) - self.center.0,
            i64::from(place.1) - self.center.1,
        );
        let (width, height) = (screen.width as i64, screen.height as i64);
        for (y, row) in (top..).zip(self.colors.chunks_exact(self.width)) {
            for (x, &[alpha, blue, green, red]) in (left..).zip(row) {
                if !(0..width).contains(&x) || !(0..height).contains(&y) {
                    continue;
                }
                let at = 3 * (y * width + x) as usize;
                let alpha = u32::from(alpha);
                for (byte, new) in screen.bytes[at..at + 3].iter_mut().zip([blue, green, red]) {
                    let sum = u32::from(*byte) * (256 - alpha) + u32::from(new) * alpha;
                    *byte = (sum >> 8) as u8;
                }
            }
        }
    }
}
