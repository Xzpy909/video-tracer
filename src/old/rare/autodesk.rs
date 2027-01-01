//! Autodesk RLE. It is like Microsoft RLE, but always works on bytes, even if a pixel has several.

use super::super::microsoft_rle::draw_runs;
use super::*;

#[derive(Default)]
pub(crate) struct AutodeskRle {
    size: Option<(usize, usize)>,
    bits: Option<u16>,
    /// Whether the packets lack the number in front (`AAS4`).
    is_bare: bool,
    palette: Option<Box<Palette>>,
    /// Each pixel here is one byte of the picture.
    bytes: Option<Canvas>,
    is_damaged: bool,
}

impl AutodeskRle {
    fn draw(
        data: &[u8],
        bytes: &mut Canvas,
        (width, height): (usize, usize),
        size: usize,
        is_bare: bool,
    ) -> Result<IsWhole> {
        let row = width * size;
        if is_bare {
            return draw_runs(data, bytes, (row, height), 8);
        }
        let (number, data) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        match u32::from_le_bytes(*number) {
            0 => {
                let stride = row.next_multiple_of(if size == 1 { 2 } else { 4 });
                let rows = data.chunks(stride).filter(|data| data.len() == stride);
                let mut count = 0;
                for (data, y) in rows.zip((0..height).rev()) {
                    let places = bytes.row(y).iter_mut();
                    places.zip(data).for_each(|(to, &from)| *to = from.into());
                    count += 1;
                }
                match count == height {
                    true => Ok(true),
                    false => Err(Error::UnexpectedEnd),
                }
            }
            1 => draw_runs(data, bytes, (row, height), 8),
            _ => Err(Error::Unsupported("this kind of compression")),
        }
    }
}

impl Format for AutodeskRle {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = Some(bits);
        self.reset();
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.is_bare = fourcc.eq_ignore_ascii_case(b"AAS4");
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.palette = read_palette(config);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size @ (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        let (count, kind) = match self.bits.unwrap_or(24) {
            8 => (1, Pixels::Numbers),
            16 => (2, Pixels::Bits15),
            24 => (3, Pixels::Rgb),
            _ => return Err(Error::Unsupported("this number of bits per pixel")),
        };
        let none = [[0; 3]; 256];
        let palette = match &self.palette {
            Some(palette) => palette,
            None if kind == Pixels::Numbers => return Err(Error::Missing("the palette")),
            None => &none,
        };
        let bytes = (self.bytes).get_or_insert_with(|| Canvas::new(width * count, height));
        let result = Self::draw(data, bytes, size, count, self.is_bare);
        let pixels = bytes.pixels.chunks_exact(count);
        let canvas = Canvas {
            width,
            height,
            pixels: pixels
                .map(|bytes| bytes.iter().rev().fold(0, |pixel, byte| pixel << 8 | byte))
                .collect(),
        };
        let look = (kind, palette);
        show(
            &canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.bytes = None;
        self.is_damaged = false;
    }
}
