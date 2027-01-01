//! PAF by Amazing Studio. There are four pages, which the pictures take turns in, and all blocks
//! come from any of them. New blocks go to these pages first.

use super::*;

/// What to do with a block, by its code. Each of the steps is one of those in [`Paf::change`].
const STEPS: [&[u8]; 16] = [
    &[],
    &[2],
    &[5, 7],
    &[5],
    &[6],
    &[5, 7, 5, 7],
    &[5, 7, 5],
    &[5, 7, 6],
    &[5, 5],
    &[3],
    &[6, 6],
    &[2, 4],
    &[2, 4, 5, 7],
    &[2, 4, 5],
    &[2, 4, 6],
    &[2, 4, 5, 7, 5, 7],
];

pub(crate) struct Paf {
    /// Their height is a multiple of 256, one after the other.
    pages: Vec<u8>,
    page_size: usize,
    page: usize,
}

impl Game for Paf {
    const MULTIPLE: usize = 8;

    fn new(screen: &mut Screen, _: &[u8]) -> Result<Paf> {
        let page_size = screen.width * screen.height.next_multiple_of(256);
        Ok(Paf {
            pages: vec![0; 4 * page_size],
            page_size,
            page: 0,
        })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let code = bytes.byte()?;
        let is_first = code & 0x20 != 0;
        if is_first {
            self.pages.fill(0);
            self.page = 0;
            screen.palette.fill([0; 3]);
        }
        if code & 0x40 != 0 {
            let first = usize::from(bytes.byte()?);
            let count = usize::from(bytes.byte()?) + 1;
            set_colors(&mut screen.palette, first, bytes.take(3 * count)?, vga)?;
        }
        let size = screen.pixels.len();
        let start = self.page * self.page_size;
        let result = match code & 15 {
            0 => {
                // New blocks can start at a multiple of 4 in the packet.
                let at = data.len() - bytes.0.len() + 1;
                let gap = match code & 0x10 {
                    0 => 0,
                    _ => at.next_multiple_of(4) - at,
                };
                self.change(bytes, screen, gap)
            }
            1 => bytes.take(2).and_then(|_| {
                let pixels = bytes.take(size)?;
                self.pages[start..start + size].copy_from_slice(pixels);
                Ok(())
            }),
            2 => bytes.byte().and_then(|page| {
                if page > 3 {
                    return Err(Error::Invalid("the number of a page"));
                }
                let from = usize::from(page) * self.page_size;
                self.pages.copy_within(from..from + self.page_size, start);
                Ok(())
            }),
            4 => read_runs(bytes, &mut self.pages[start..start + size]),
            _ => Err(Error::Invalid("the kind of a picture")),
        };
        screen
            .pixels
            .copy_from_slice(&self.pages[start..start + size]);
        self.page = (self.page + 1) % 4;
        result.map(|()| Shown::whole_if(is_first))
    }
}

fn read_runs(mut bytes: Bytes, pixels: &mut [u8]) -> Result<()> {
    bytes.take(2)?;
    let mut pen = Pen::new(pixels);
    while pen.left() > 0 {
        let code = bytes.byte()? as i8;
        let count = usize::from(code.unsigned_abs()) + 1;
        match code < 0 {
            true => pen.fill(count, bytes.byte()?)?,
            false => pen.put(bytes.take(count)?)?,
        }
    }
    Ok(())
}

impl Paf {
    /// Reads the number of a page and a place in it, both even.
    fn read_place(&self, bytes: &mut Bytes, width: usize) -> Result<usize> {
        let word = usize::from(bytes.word()?);
        let place = 2 * (word >> 7 & 0x7f) * width + 2 * (word & 0x7f);
        match place < self.page_size {
            true => Ok((word >> 14) * self.page_size + place),
            false => Err(OUTSIDE),
        }
    }

    /// Checks that rows at a place are in the same page as `start`.
    fn check(&self, start: usize, at: usize, rows: usize, width: usize) -> Result<()> {
        let end = (start / self.page_size + 1) * self.page_size;
        match at + (rows - 1) * width + 4 > end {
            true => Err(OUTSIDE),
            false => Ok(()),
        }
    }

    fn copy_block(&mut self, from: usize, to: usize, width: usize) -> Result<()> {
        self.check(from, from, 4, width)?;
        for row in 0..4 {
            let from = from + row * width;
            self.pages.copy_within(from..from + 4, to + row * width);
        }
        Ok(())
    }

    /// Puts a picture together from blocks of 4x4 pixels. `gap` comes before the new ones.
    fn change(&mut self, mut bytes: Bytes, screen: &Screen, gap: usize) -> Result<()> {
        let width = screen.width;
        let parts = bytes.byte()?;
        if parts > 0 {
            bytes.take(gap)?;
        }
        for _ in 0..parts {
            let word = bytes.0;
            let mut to = self.read_place(&mut bytes, width)?;
            let x = usize::from(Bytes(word).word()? & 0x3f) * 4;
            let count = bytes.small_word()?.max(1);
            let first = to;
            for number in 1..=usize::from(count) {
                self.check(first, to, 4, width)?;
                for row in bytes.take(16)?.as_chunks::<4>().0 {
                    self.pages[to..to + 4].copy_from_slice(row);
                    to += width;
                }
                to = to + 4 - 4 * width;
                // Rows of blocks are always 256 pixels wide.
                if (x + number) % 64 == 0 {
                    to += 3 * width;
                }
            }
        }

        let start = self.page * self.page_size;
        let mut to = start;
        for number in 1..=screen.pixels.len() / 16 {
            let from = self.read_place(&mut bytes, width)?;
            self.check(start, to, 4, width)?;
            self.copy_block(from, to, width)?;
            to += 4;
            if number % 64 == 0 {
                to += 3 * width;
            }
        }

        let size = usize::from(bytes.small_word()?);
        bytes.take(2)?;
        let codes = bytes.take(size)?;
        let mut halves = codes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
        for y in (0..screen.height).step_by(4) {
            for x in (0..width).step_by(4) {
                let code = halves.next().ok_or(Error::UnexpectedEnd)?;
                self.change_block(&mut bytes, start + y * width + x, width, code)?;
            }
        }
        Ok(())
    }

    /// Changes some pixels of a block, two rows at a time.
    fn change_block(
        &mut self,
        bytes: &mut Bytes,
        block: usize,
        width: usize,
        code: u8,
    ) -> Result<()> {
        let (mut color, mut from) = (0, 0);
        for &step in STEPS[usize::from(code)] {
            let down = match step {
                2 | 5 => 0,
                _ => 2 * width,
            };
            match step {
                2 | 3 => color = bytes.byte()?,
                5 | 6 => from = self.read_place(bytes, width)?,
                _ => {}
            }
            let has_color = step < 5;
            let mask = bytes.byte()?;
            if !has_color {
                self.check(from, from + down, 2, width)?;
            }
            for column in 0..4 {
                for row in 0..2 {
                    if mask << (4 * row + column) & 0x80 != 0 {
                        let at = down + row * width + column;
                        self.pages[block + at] = match has_color {
                            true => color,
                            false => self.pages[from + at],
                        };
                    }
                }
            }
        }
        Ok(())
    }
}
