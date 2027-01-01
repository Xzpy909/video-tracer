//! Karl Morton's video codec, with pixels that are numbers of colors. Blocks of 8x8 pixels are
//! split into smaller ones where needed.

use super::*;

/// All pictures are in a space of this size, and vectors can go beyond the sides.
const WIDTH: usize = 320;
const HEIGHT: usize = 200;

pub(crate) struct Kmvc {
    size: Option<(usize, usize)>,
    palette: Box<Palette>,
    /// How many colors a packet can change.
    count: usize,
    canvas: Canvas,
    is_damaged: bool,
}

impl Default for Kmvc {
    fn default() -> Kmvc {
        let gray = std::array::from_fn(|index| [index as u8; 3]);
        Kmvc {
            size: None,
            palette: Box::new(gray),
            count: 127,
            canvas: Canvas::new(WIDTH, HEIGHT),
            is_damaged: false,
        }
    }
}

/// Bits that are between the bytes, eight at a time.
struct Flags<'a, 'b> {
    bytes: &'b mut Bytes<'a>,
    flags: u8,
    left: u32,
}

impl<'a, 'b> Flags<'a, 'b> {
    fn new(bytes: &'b mut Bytes<'a>) -> Flags<'a, 'b> {
        let flags = bytes.byte().unwrap_or(0);
        Flags {
            bytes,
            flags,
            left: 8,
        }
    }

    fn next(&mut self) -> bool {
        self.left -= 1;
        let flag = self.flags >> self.left & 1 == 1;
        if self.left == 0 {
            // At the end of a picture these can be missing.
            self.flags = self.bytes.byte().unwrap_or(0);
            self.left = 8;
        }
        flag
    }
}

/// Draws a picture. If there is a last one, parts can come from it, otherwise from what is done.
fn draw(
    bytes: &mut Bytes,
    pixels: &mut [u32],
    last: Option<&[u32]>,
    size: (usize, usize),
) -> Result<()> {
    let mut flags = Flags::new(bytes);
    for y in (0..size.1).step_by(8) {
        for x in (0..size.0).step_by(8) {
            let at = y * WIDTH + x;
            if flags.next() {
                for part in 0..4 {
                    draw_part(
                        &mut flags,
                        pixels,
                        last,
                        at + part % 2 * 4 + part / 2 * 4 * WIDTH,
                        4,
                    )?;
                }
                continue;
            }
            match last {
                Some(last) if flags.next() => copy(pixels, Some(last), at, at, 8),
                _ => fill(pixels, at, 8, flags.bytes.byte()?),
            }
        }
    }
    Ok(())
}

/// The places of a square. What is below the picture is in its last pixel.
fn places(at: usize, side: usize) -> impl Iterator<Item = usize> {
    (0..side * side).map(move |index| at + index % side + index / side * WIDTH)
}

const END: usize = WIDTH * HEIGHT - 1;

fn fill(pixels: &mut [u32], at: usize, side: usize, color: u8) {
    places(at, side).for_each(|at| pixels[at.min(END)] = color.into());
}

fn copy(pixels: &mut [u32], last: Option<&[u32]>, at: usize, from: usize, side: usize) {
    for (to, from) in places(at, side).zip(places(from, side)) {
        pixels[to.min(END)] = match last {
            Some(last) => last[from.min(END)],
            None => pixels[from.min(END)],
        };
    }
}

/// Draws a square of 4x4 or 2x2 pixels.
fn draw_part(
    flags: &mut Flags,
    pixels: &mut [u32],
    last: Option<&[u32]>,
    at: usize,
    side: usize,
) -> Result<()> {
    if flags.next() {
        for part in 0..4 {
            let at = at + part % 2 * (side / 2) + part / 2 * (side / 2) * WIDTH;
            match side {
                4 => draw_part(flags, pixels, last, at, 2)?,
                _ => fill(pixels, at, 1, flags.bytes.byte()?),
            }
        }
        return Ok(());
    }
    let is_copy = flags.next();
    let value = flags.bytes.byte()?;
    if !is_copy {
        fill(pixels, at, side, value);
        return Ok(());
    }
    let (x, y) = (isize::from(value & 15), isize::from(value >> 4));
    let (x, y) = if last.is_some() {
        (x - 8, y - 8)
    } else {
        (-x, -y)
    };
    let from = at.checked_add_signed(x + y * WIDTH as isize);
    match from.filter(|&from| from + (side - 1) * WIDTH + side <= END + 1) {
        Some(from) => copy(pixels, last, at, from, side),
        None => return Err(Error::Invalid("a copy from outside the picture")),
    }
    Ok(())
}

impl Kmvc {
    fn change(&mut self, data: &[u8], size: (usize, usize)) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        let header = bytes.byte()?;
        if bytes.0.first() == Some(&127) {
            // The packet only changes colors.
            let colors = bytes.0.get(3..3 + 127 * 4).ok_or(Error::UnexpectedEnd)?;
            let places = &mut self.palette[usize::from(header & 0x81)..];
            for (color, &[red, green, blue, _]) in places.iter_mut().zip(colors.as_chunks().0) {
                *color = [red, green, blue];
            }
        }
        if header & 0x40 != 0 {
            for color in &mut self.palette[1..=self.count] {
                *color = bytes.array()?;
            }
        }
        if !matches!(bytes.byte()?, 8 | 127) {
            return Err(Error::Invalid("the size of the blocks"));
        }
        match header & 15 {
            0 | 1 => Ok(false),
            kind @ (3 | 4) => {
                let empty = vec![0; WIDTH * HEIGHT];
                let last = std::mem::replace(&mut self.canvas.pixels, empty);
                let last = (kind == 4).then_some(&last[..]);
                draw(&mut bytes, &mut self.canvas.pixels, last, size)?;
                Ok(kind == 3)
            }
            _ => Err(Error::Invalid("the kind of the picture")),
        }
    }
}

impl Format for Kmvc {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if let Some(&[low, high]) = config.get(10..12).and_then(|count| count.first_chunk()) {
            let count = u16::from_le_bytes([low, high]).into();
            if count > 255 {
                return Err(Error::Invalid("the number of colors"));
            }
            self.count = count;
            if let Some(palette) = config.get(12..12 + 1024).and_then(read_palette) {
                self.palette = palette;
            }
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        if size.0 > WIDTH || size.1 > HEIGHT {
            return Err(Error::Unsupported("pictures larger than 320x200"));
        }
        let result = self.change(data, size);
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let flags = (is_key, self.is_damaged);
        let kind = Pixels::Numbers;
        (self.canvas).show(size, kind, &self.palette, timestamp, flags, output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.canvas = Canvas::new(WIDTH, HEIGHT);
        self.is_damaged = false;
    }
}
