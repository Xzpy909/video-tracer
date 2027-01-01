//! QuickTime Animation, which stores runs of pixels and leaves out those that stay the same.

use super::{Bytes, Canvas, Draw, IsWhole, Pixels};
use crate::error::{Error, Result};

#[derive(Default)]
pub(crate) struct Animation;

/// Draws on one row.
struct Pen<'a> {
    row: &'a mut [u32],
    x: isize,
    bits: u16,
    drawn: usize,
}

impl Pen<'_> {
    /// The number of pixels in a group, and how many bytes it has.
    fn group(&self) -> (usize, usize) {
        match self.bits {
            1 => (16, 2),
            2..=8 => (32 / usize::from(self.bits), 4),
            _ => (1, usize::from(self.bits) / 8),
        }
    }

    fn skip(&mut self, groups: isize) {
        self.x += groups * self.group().0 as isize;
    }

    /// Draws all groups of some data.
    fn draw(&mut self, data: &[u8]) -> Result<()> {
        let (count, size) = self.group();
        let first = usize::try_from(self.x);
        let first = first.map_err(|_| Error::Invalid("a place to the left of the picture"))?;
        self.x += (data.len() / size * count) as isize;
        let places = self.row.iter_mut().skip(first);
        self.drawn += places.len().min(data.len() / size * count);
        match self.bits {
            1..=8 => {
                let bits = usize::from(self.bits);
                let pixels = data.iter().flat_map(|&byte| {
                    let shifts = (0..8 / bits).rev().map(move |number| number * bits);
                    shifts.map(move |shift| u32::from(byte) >> shift & ((1 << bits) - 1))
                });
                places.zip(pixels).for_each(|(a, b)| *a = b);
            }
            _ => {
                let pixels = data.chunks_exact(size).map(|bytes| {
                    bytes
                        .iter()
                        .fold(0, |pixel, &byte| pixel << 8 | u32::from(byte))
                });
                places.zip(pixels).for_each(|(a, b)| *a = b);
            }
        }
        Ok(())
    }

    /// Draws what comes after a code that is not 0 or -1.
    fn run(&mut self, code: i8, data: &mut Bytes) -> Result<()> {
        let size = self.group().1;
        if code > 0 {
            return self.draw(data.take(size * code as usize)?);
        }
        let group = data.take(size)?;
        for _ in 0..code.unsigned_abs() {
            self.draw(group)?;
        }
        Ok(())
    }
}

/// With one bit per pixel, everything starts with a number of groups to skip, and this also
/// tells where rows start.
fn draw_monochrome(
    data: &mut Bytes,
    canvas: &mut Canvas,
    rows: std::ops::Range<usize>,
) -> Result<usize> {
    let mut drawn = 0;
    let mut y = None;
    let mut x = 0;
    loop {
        let skip = data.byte()?;
        let code = data.byte()? as i8;
        if code == 0 {
            return Ok(drawn);
        }
        if skip & 0x80 != 0 {
            y = Some(y.map_or(rows.start, |y| y + 1));
            x = 0;
        }
        x += 16 * isize::from(skip as i8 & 0x7f);
        if code == -1 {
            continue;
        }
        let y = y.filter(|y| rows.contains(y));
        let y = y.ok_or(Error::Invalid("a place outside the picture"))?;
        let mut pen = Pen {
            row: canvas.row(y),
            x,
            bits: 1,
            drawn: 0,
        };
        pen.run(code, data)?;
        x = pen.x;
        drawn += pen.drawn;
    }
}

impl Draw for Animation {
    /// Groups can have 16 pixels.
    const BLOCK: usize = 16;
    const IS_QUICKTIME: bool = true;
    const USUAL_BITS: u16 = 24;

    fn pixels(bits: u16) -> Option<Pixels> {
        match bits {
            1 | 2 | 4 | 8 => Some(Pixels::Numbers),
            16 => Some(Pixels::Bits15),
            24 => Some(Pixels::Rgb),
            32 => Some(Pixels::Argb),
            _ => None,
        }
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (_, height): (usize, usize),
        bits: u16,
    ) -> Result<IsWhole> {
        // Shorter packets say that nothing changes.
        if data.len() < 8 {
            return Ok(false);
        }
        let mut data = Bytes(&data[4..]);
        let has_rows = data.word()? & 8 != 0;
        let mut rows = 0..height;
        if has_rows {
            if data.0.len() < 8 {
                return Ok(false);
            }
            let [first, _, count, right] = [data.word()?, data.word()?, data.word()?, data.word()?];
            // It is the first row and how many there are. Some encoder wrote the edges instead:
            // top, left, bottom and right.
            let first = usize::from(first);
            let end = if right > 0 { 0 } else { first };
            rows = first..end + usize::from(count);
            if rows.is_empty() || rows.end > height {
                return Err(Error::Invalid("the rows that change"));
            }
        }
        let all = canvas.width * height;
        if bits == 1 {
            return Ok(draw_monochrome(&mut data, canvas, rows)? == all);
        }
        let mut drawn = 0;
        for y in rows {
            let mut pen = Pen {
                row: canvas.row(y),
                x: 0,
                bits,
                drawn: 0,
            };
            pen.skip(isize::from(data.byte()?) - 1);
            loop {
                match data.byte()? as i8 {
                    -1 => break,
                    0 => pen.skip(isize::from(data.byte()?) - 1),
                    code => pen.run(code, &mut data)?,
                }
            }
            drawn += pen.drawn;
        }
        Ok(drawn == all)
    }
}
