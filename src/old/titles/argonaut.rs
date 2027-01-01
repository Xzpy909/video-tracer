//! The videos of Argonaut Games, in files BRP. Packets start with a name. Pixels have 8 bits with a
//! palette, or 24 bits.

use super::*;

pub(crate) struct Argonaut;

impl Game for Argonaut {
    const MULTIPLE: usize = 2;
    const CAN_BE_DEEP: bool = true;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Argonaut> {
        Ok(Argonaut)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let name: [u8; 4] = bytes.array()?;
        let (width, height) = (screen.width, screen.height);
        if &name == b"PAL8" {
            screen.pixels.fill(0);
            if let Some(colors) = &mut screen.colors {
                colors.fill(0);
            }
            let first = usize::from(bytes.small_word()?);
            let count = usize::from(bytes.small_word()?);
            set_colors(
                &mut screen.palette,
                first,
                bytes.take(3 * count)?,
                |color| color,
            )?;
            return Ok(Shown::Nothing);
        }
        if let Some(pixels) = &mut screen.colors {
            return match &name {
                b"MAD1" => change(bytes, pixels, (width, height), read_deep),
                _ => Err(Error::Invalid("the name of a packet")),
            };
        }
        let pixels = &mut screen.pixels;
        match &name {
            b"MAD1" => change(bytes, pixels, (width, height), read_flat),
            b"AVCF" | b"ALCD" => {
                let blocks: &[[u8; 4]] = bytes.take(1024)?.as_chunks().0;
                let count = pixels.len() / 4;
                let is_whole = &name == b"AVCF";
                let map = match is_whole {
                    true => &[],
                    false => bytes.take(count.div_ceil(8))?,
                };
                for number in 0..count {
                    if !is_whole && map[number / 8] << (number % 8) & 0x80 == 0 {
                        continue;
                    }
                    let block = blocks[usize::from(bytes.byte()?)];
                    let columns = width / 2;
                    let at = number / columns * 2 * width + number % columns * 2;
                    pixels[at..at + 2].copy_from_slice(&block[..2]);
                    pixels[at + width..at + width + 2].copy_from_slice(&block[2..]);
                }
                Ok(Shown::whole_if(is_whole))
            }
            b"RLEF" | b"RLED" => {
                let mut pen = Pen::new(pixels);
                while !bytes.0.is_empty() && pen.left() > 0 {
                    let [count, pixel] = bytes.array()?;
                    match count {
                        0 => pen.at += usize::from(pixel),
                        _ => pen.fill(usize::from(count).min(pen.left()), pixel)?,
                    }
                }
                Ok(Shown::whole_if(&name == b"RLEF"))
            }
            _ => Err(Error::Invalid("the name of a packet")),
        }
    }
}

/// Tells whether the picture is done.
type Step<T> = fn(u8, &mut Bytes, &mut [T], (usize, usize)) -> Result<bool>;

/// Does the steps of MAD1, one after the other. `step` does those that depend on the pixels.
fn change<T: Copy>(
    mut bytes: Bytes,
    pixels: &mut [T],
    size: (usize, usize),
    step: Step<T>,
) -> Result<Shown> {
    while !bytes.0.is_empty() {
        match bytes.byte()? {
            0xff => break,
            7 => copy_blocks(&mut bytes, pixels, size)?,
            kind => {
                if step(kind, &mut bytes, pixels, size)? {
                    break;
                }
            }
        }
    }
    Ok(Shown::Change)
}

/// Moves blocks inside the picture. What is outside at the right and at the bottom is left out.
fn copy_blocks<T: Copy>(
    bytes: &mut Bytes,
    pixels: &mut [T],
    (width, height): (usize, usize),
) -> Result<()> {
    while !bytes.0.is_empty() {
        let size = usize::from(bytes.byte()?);
        if size == 0 {
            break;
        }
        for _ in 0..bytes.word()? {
            let (x, y) = (usize::from(bytes.byte()?), usize::from(bytes.byte()?));
            let (x, y) = (x * size, y * size);
            let vector = usize::from(bytes.word()? & 0x3fff);
            let from_x = (x + (vector & 0x7f)).checked_sub(64);
            let from_y = (y + (vector >> 7)).checked_sub(64);
            let (Some(from_x), Some(from_y)) = (from_x, from_y) else {
                return Err(OUTSIDE);
            };
            let (most_x, most_y) = (x.max(from_x), y.max(from_y));
            if most_x >= width || most_y >= height {
                return Err(OUTSIDE);
            }
            let (columns, rows) = (size.min(width - most_x), size.min(height - most_y));
            // Blocks may overlap.
            let is_down = (y, x) >= (from_y, from_x);
            for row in 0..rows {
                let row = if is_down { rows - 1 - row } else { row };
                let from = (from_y + row) * width + from_x;
                pixels.copy_within(from..from + columns, (y + row) * width + x);
            }
        }
    }
    Ok(())
}

fn read_flat(
    kind: u8,
    bytes: &mut Bytes,
    pixels: &mut [u8],
    (width, height): (usize, usize),
) -> Result<bool> {
    match kind {
        5 | 8 => {
            // Large pixels.
            let size = if kind == 5 { 2 } else { 8 };
            for y in (0..height).step_by(size) {
                for x in (0..width).step_by(size) {
                    let pixel = bytes.byte()?;
                    for y in y..height.min(y + size) {
                        pixels[y * width + x..y * width + width.min(x + size)].fill(pixel);
                    }
                }
            }
            Ok(false)
        }
        6 => {
            pixels.copy_from_slice(bytes.take(pixels.len())?);
            Ok(false)
        }
        3 => match bytes.small_word()? {
            0 => Ok(false),
            _ => Err(Error::Unsupported("this step of a picture")),
        },
        2 => {
            let mut pen = Pen::new(pixels);
            while pen.left() > 0 && !bytes.0.is_empty() {
                let code = bytes.byte()?;
                if code & 63 == 63 {
                    pen.at += 62;
                    continue;
                }
                pen.at += usize::from(code & 63);
                for _ in 0..=code >> 6 {
                    if pen.left() == 0 {
                        break;
                    }
                    let kinds = bytes.byte()?;
                    for shift in [0, 2, 4, 6] {
                        if pen.left() == 0 {
                            break;
                        }
                        match kinds >> shift & 3 {
                            0 => pen.at += 1,
                            1 => pen.repeat(1, 1)?,
                            2 => pen.repeat(width, 1)?,
                            _ => pen.put(bytes.take(1)?)?,
                        }
                    }
                }
            }
            Ok(pen.left() == 0)
        }
        _ => Err(Error::Invalid("the kind of a step")),
    }
}

fn read_deep(
    kind: u8,
    bytes: &mut Bytes,
    pixels: &mut [u32],
    (width, height): (usize, usize),
) -> Result<bool> {
    match kind {
        8 => {
            // Large pixels. What is left at the right and at the bottom stays.
            for y in (0..height / 12 * 12).step_by(12) {
                for x in (0..width / 12 * 12).step_by(12) {
                    let [red, green, blue] = bytes.array()?;
                    let pixel = u32::from_be_bytes([0, red, green, blue]);
                    for y in y..y + 12 {
                        pixels[y * width + x..][..12].fill(pixel);
                    }
                }
            }
            Ok(false)
        }
        12 => {
            let (columns, rows) = (width.div_ceil(4), height.div_ceil(4));
            let map = bytes.take((columns * rows).div_ceil(8))?;
            // What the last row of this kind had.
            let mut kept = 0;
            for number in 0..columns * rows {
                if map[number / 8] >> (number % 8) & 1 == 0 {
                    continue;
                }
                // From the top to the bottom first.
                let (x, y) = (number / rows * 4, number % rows * 4);
                read_block(bytes, pixels, (width, height), (x, y), &mut kept)?;
            }
            Ok(false)
        }
        _ => Err(Error::Invalid("the kind of a step")),
    }
}

/// Reads a block of 4x4 pixels, one row after the other.
fn read_block(
    bytes: &mut Bytes,
    pixels: &mut [u32],
    (width, height): (usize, usize),
    (x, y): (usize, usize),
    kept: &mut u8,
) -> Result<()> {
    let codes = bytes.byte()?;
    // Half of a byte with a vector.
    let mut half = None;
    for row in 0..4 {
        let code = codes >> (2 * row) & 3;
        let kinds = match code {
            0 => continue,
            2 => *kept,
            _ => bytes.byte()?,
        };
        if code == 1 {
            *kept = kinds;
        }
        for column in 0..4 {
            let at = (y + row) * width + x + column;
            // From before in the picture, and the first or last pixel for what is outside.
            let old = |right: isize, down: isize| {
                let from = at as isize + down * width as isize + right;
                pixels[from.clamp(0, pixels.len() as isize - 1) as usize]
            };
            let pixel = match kinds >> (2 * column) & 3 {
                0 => continue,
                1 if at > 0 => old(-1, 0),
                2 if y + row > 0 => old(0, -1),
                3 if code == 3 => {
                    let vector = match half.take() {
                        Some(half) => half,
                        None => {
                            let byte = isize::from(bytes.byte()?);
                            half = Some(byte >> 4);
                            byte & 15
                        }
                    };
                    old(2 * (vector % 4) - 5, 2 * (vector / 4) - 5)
                }
                3 => {
                    let first = bytes.byte()?;
                    match first & 0x80 {
                        0 => old(isize::from(first % 16) - 14, isize::from(first / 16) - 4),
                        // The lowest bit of red is always 0.
                        _ => u32::from(first & 0x7f) << 17 | u32::from(bytes.word()?),
                    }
                }
                _ => return Err(OUTSIDE),
            };
            if x + column < width && y + row < height {
                pixels[at] = pixel;
            }
        }
    }
    Ok(())
}
