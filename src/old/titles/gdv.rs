//! GDV by Gremlin. Pixels are copied from the same picture or stay, and there is a gradient before
//! the picture to copy from. The picture can have half of its columns or rows.

use super::*;

/// The size of what is before the picture.
const START: usize = 4096;

pub(crate) struct Gdv {
    /// The start and the picture.
    pixels: Vec<u8>,
    /// Whether there are only half of the columns and half of the rows.
    halves: [bool; 2],
}

/// Two bits at a time, the upper ones first.
#[derive(Default)]
struct Pairs {
    byte: u8,
    left: u32,
}

impl Pairs {
    fn next(&mut self, bytes: &mut Bytes) -> Result<u8> {
        if self.left == 0 {
            self.byte = bytes.byte()?;
            self.left = 4;
        }
        self.left -= 1;
        Ok(self.byte >> (2 * self.left) & 3)
    }
}

/// Bits that are read 16 at a time, before they are needed.
struct Bits {
    bits: u32,
    left: u32,
}

impl Bits {
    fn new(bytes: &mut Bytes) -> Result<Bits> {
        let bits = u32::from_le_bytes(bytes.array()?);
        Ok(Bits { bits, left: 32 })
    }

    fn take(&mut self, count: u32, bytes: &mut Bytes) -> usize {
        let value = self.bits & ((1 << count) - 1);
        self.bits >>= count;
        self.left -= count;
        if self.left <= 16 {
            // Near the end these are often not needed any more.
            self.bits |= u32::from(bytes.small_word().unwrap_or(0)) << self.left;
            self.left += 16;
        }
        value as usize
    }
}

/// Copies from `offset` before or after. What is after the picture is black.
fn copy(pen: &mut Pen, offset: isize, count: usize) -> Result<()> {
    let from = pen.at.checked_add_signed(offset).ok_or(BEFORE)?;
    for step in 0..count.min(pen.left()) {
        pen.pixels[pen.at + step] = pen.pixels.get(from + step).copied().unwrap_or(0);
    }
    pen.at += count;
    Ok(())
}

/// A distance with 12 bits, and the lower ones are in the next byte.
fn read_offset(upper: usize, bytes: &mut Bytes) -> Result<isize> {
    Ok((upper << 8) as isize + isize::from(bytes.byte()?) - 4096)
}

impl Game for Gdv {
    fn new(screen: &mut Screen, config: &[u8]) -> Result<Gdv> {
        set_colors(&mut screen.palette, 0, config, dark)?;
        let mut pixels: Vec<u8> = (0..START).map(|at| (at / 8) as u8).collect();
        pixels.extend(&screen.pixels);
        Ok(Gdv {
            pixels,
            halves: [false; 2],
        })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let flags = u32::from_le_bytes(bytes.array()?);
        self.scale(screen, [flags & 0x10 != 0, flags & 0x20 != 0]);
        let skip = flags as usize >> 8;
        let result = match flags & 15 {
            kind @ 0..=1 => {
                if kind == 1 {
                    self.pixels[START..].fill(0);
                }
                let colors = bytes.take(768)?;
                set_colors(&mut screen.palette, 0, colors, dark)
            }
            2 => self.change_with_start(bytes),
            3 => Ok(()),
            5 => self.change(bytes, skip),
            6 => self.change_more(bytes, skip, false),
            8 => self.change_more(bytes, skip, true),
            _ => return Err(Error::Invalid("the kind of a picture")),
        };
        let (width, height) = (screen.width, screen.height);
        let [x_shift, y_shift] = self.halves.map(u32::from);
        for y in 0..height {
            let row = &self.pixels[START + (y >> y_shift) * (width >> x_shift)..];
            for x in 0..width {
                screen.pixels[y * width + x] = row[x >> x_shift];
            }
        }
        result.map(|()| Shown::whole_if(flags & 15 == 1))
    }
}

impl Gdv {
    /// Changes the size of the picture, which the next one is made from.
    fn scale(&mut self, screen: &Screen, halves: [bool; 2]) {
        if halves == self.halves {
            return;
        }
        let (width, height) = (screen.width, screen.height);
        let pixels = &mut self.pixels[START..];
        let [x_shift, y_shift] = self.halves.map(u32::from);
        for at in (0..pixels.len()).rev() {
            let (x, y) = (at % width, at / width);
            pixels[at] = pixels[(y >> y_shift) * (width >> x_shift) + (x >> x_shift)];
        }
        let [x_shift, y_shift] = halves.map(u32::from);
        let new_width = width >> x_shift;
        for y in 0..height >> y_shift {
            for x in 0..new_width {
                pixels[y * new_width + x] = pixels[(y << y_shift) * width + (x << x_shift)];
            }
        }
        self.halves = halves;
    }

    /// Runs up to the end of the picture or of the data.
    fn change_with_start(&mut self, mut bytes: Bytes) -> Result<()> {
        for (at, pixel) in self.pixels[..START].iter_mut().enumerate() {
            *pixel = (at / 16) as u8;
        }
        let mut pen = Pen::new(&mut self.pixels);
        pen.at = START;
        let mut pairs = Pairs::default();
        while pen.left() > 0 {
            match pairs.next(&mut bytes)? {
                0 => pen.put(bytes.take(1)?)?,
                1 => read_copy(&mut pen, &mut bytes)?,
                2 => pen.at += usize::from(bytes.byte()?) + 2,
                _ => return Err(Error::Invalid("the end of a picture")),
            }
        }
        Ok(())
    }

    /// The same with other lengths.
    fn change(&mut self, mut bytes: Bytes, skip: usize) -> Result<()> {
        let mut pen = Pen::new(&mut self.pixels);
        pen.at = START + skip;
        let mut pairs = Pairs::default();
        while pen.left() > 0 {
            match pairs.next(&mut bytes)? {
                0 => pen.put(bytes.take(1)?)?,
                1 => read_copy(&mut pen, &mut bytes)?,
                2 => {
                    pen.at += 1 + match bytes.byte()? {
                        0 => break,
                        0xff => usize::from(bytes.small_word()?),
                        count => usize::from(count),
                    }
                }
                _ => {
                    let byte = bytes.byte()?;
                    copy(
                        &mut pen,
                        -isize::from(byte >> 2) - 1,
                        usize::from(byte & 3) + 2,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// The newest kinds, which have more codes.
    fn change_more(&mut self, mut bytes: Bytes, skip: usize, is_newest: bool) -> Result<()> {
        let bytes = &mut bytes;
        let mut pen = Pen::new(&mut self.pixels);
        pen.at = START + skip;
        let pen = &mut pen;
        let mut bits = Bits::new(bytes)?;
        while pen.left() > 0 {
            match bits.take(2, bytes) {
                0 => {
                    let mut count = 1;
                    if bits.take(1, bytes) == 1 {
                        count = 2;
                        for size in 1.. {
                            let more = bits.take(size, bytes);
                            count += more;
                            if more != (1 << size) - 1 {
                                break;
                            }
                            if size == 16 {
                                return Err(Error::Invalid("the length of a run"));
                            }
                        }
                    }
                    let pixels = bytes.take(count)?;
                    pen.put(&pixels[..count.min(pen.left())])?;
                }
                1 => {
                    pen.at += match bits.take(1, bytes) {
                        0 => bits.take(4, bytes) + 2,
                        _ => match usize::from(bytes.byte()?) {
                            count @ 0..0x80 => count + 18,
                            upper => ((upper & 0x7f) << 8 | usize::from(bytes.byte()?)) + 146,
                        },
                    }
                }
                2 => {
                    let kind = bits.take(2, bytes);
                    if kind == 3 {
                        let byte = bytes.byte()?;
                        let count = usize::from(byte >> 7) + 2;
                        copy(pen, -isize::from(byte & 0x7f) - 1, count)?;
                        continue;
                    }
                    let offset = read_offset(bits.take(4, bytes), bytes)?;
                    let place = (offset + 4096) as usize;
                    if kind > 0 || place <= 0xf80 {
                        copy(pen, offset, kind + 3)?;
                        continue;
                    }
                    if place == 0xfff {
                        break;
                    }
                    // Two pixels that repeat. The second one can be that of the last picture.
                    let from = pen.at - (place >> 4 & 7) - 1;
                    let pair = [pen.pixels[from], pen.pixels[from + 1]];
                    for _ in 0..(place & 15) + 2 {
                        let count = pen.left().min(2);
                        pen.put(&pair[..count])?;
                    }
                }
                _ => {
                    let byte = usize::from(bytes.byte()?);
                    let (count, offset) = match (is_newest, byte >> 4) {
                        (false, 15) => (usize::from(bytes.byte()?) + 21, byte & 15),
                        (false, count) => (count + 6, byte & 15),
                        (true, 12..) => {
                            // This one is further on in the last picture.
                            let upper = bits.take(4, bytes);
                            let offset = read_offset(upper, bytes)? + 4097;
                            copy(pen, offset, (byte & 63) + 8)?;
                            continue;
                        }
                        (true, 8..) => ((byte & 63) + 14, bits.take(4, bytes)),
                        (true, count) => (count + 6, byte & 15),
                    };
                    let offset = read_offset(offset, bytes)?;
                    copy(pen, offset, count)?;
                }
            }
        }
        Ok(())
    }
}

/// A copy with 3 to 18 pixels from up to 4096 before.
fn read_copy(pen: &mut Pen, bytes: &mut Bytes) -> Result<()> {
    let byte = usize::from(bytes.byte()?);
    let offset = (usize::from(bytes.byte()?) << 4 | byte >> 4) as isize - 4096;
    copy(pen, offset, (byte & 15) + 3)
}
