//! Three formats of SGI workstations: RLE with 8 bits, and the Motion Video Compressor 1 and 2,
//! with few colors in every 4x4 pixels.

use super::*;

pub(crate) struct SgiRle;

impl Game for SgiRle {
    /// The pixels have three bits for red, two for blue and three for green.
    fn new(screen: &mut Screen, _: &[u8]) -> Result<SgiRle> {
        let three = |value: u8| value << 5 | value << 2 | value >> 1;
        for (color, number) in screen.palette.iter_mut().zip(0..=255u8) {
            *color = [
                three(number >> 5),
                three(number & 7),
                (number >> 3 & 3) * 85,
            ];
        }
        Ok(SgiRle)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let mut pen = Pen::new(&mut screen.pixels);
        while pen.left() > 0 {
            match bytes.byte()? {
                0 | 0xc0 => return Err(Error::Invalid("the length of a run")),
                count @ ..0xc0 => {
                    let count = pen.left().min(count.into());
                    pen.fill(count, bytes.byte()?)?;
                }
                count => {
                    let count = pen.left().min(usize::from(count) - 0xc0);
                    pen.put(bytes.take(count)?)?;
                }
            }
        }
        Ok(Shown::Whole)
    }
}

/// Fills 4x4 pixels. `color` gets the number of the quarter and that of the pixel.
fn four_by_four(screen: &mut Screen, at: (usize, usize), color: impl Fn(usize, usize) -> u32) {
    let width = screen.width;
    let pixels = screen.colors.as_mut().unwrap();
    for row in 0..4 {
        let places = &mut pixels[(at.1 + row) * width + at.0..][..4];
        for (column, pixel) in places.iter_mut().enumerate() {
            *pixel = color(row / 2 * 2 + column / 2, 4 * row + column);
        }
    }
}

/// The places of all 4x4 pixels.
fn places(screen: &Screen) -> impl Iterator<Item = (usize, usize)> + use<> {
    let width = screen.width;
    (0..screen.height)
        .step_by(4)
        .flat_map(move |y| (0..width).step_by(4).map(move |x| (x, y)))
}

pub(crate) struct Mvc1;

impl Game for Mvc1 {
    fn new(screen: &mut Screen, _: &[u8]) -> Result<Mvc1> {
        let (width, height) = (screen.width, screen.height);
        screen.set_size(
            (width.next_multiple_of(4), height.next_multiple_of(4)),
            false,
        )?;
        Ok(Mvc1)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        for at in places(screen) {
            let bits = bytes.word()?;
            let mut colors = [bytes.word()?; 8];
            let count = match colors[0] & 0x8000 {
                0 => 2,
                _ => 8,
            };
            for color in &mut colors[1..count] {
                *color = bytes.word()?;
            }
            if count == 2 {
                let [first, second, ..] = colors;
                colors = [first, second, first, second, first, second, first, second];
            }
            let colors = colors.map(from_15_bits);
            four_by_four(screen, at, |part, place| {
                colors[2 * part + usize::from(bits >> place & 1 == 0)]
            });
        }
        Ok(Shown::Whole)
    }
}

pub(crate) struct Mvc2 {
    is_bottom_up: bool,
}

impl Game for Mvc2 {
    fn new(screen: &mut Screen, config: &[u8]) -> Result<Mvc2> {
        let (width, height) = (screen.width & !3, screen.height & !3);
        screen.set_size((width, height), false)?;
        Ok(Mvc2 {
            is_bottom_up: config.ends_with(b"BottomUp\0"),
        })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let result = read_mvc2(screen, data);
        if self.is_bottom_up {
            let width = screen.width;
            let pixels = screen.colors.as_mut().unwrap();
            let (upper, lower) = pixels.split_at_mut(screen.height / 2 * width);
            let lower = lower.chunks_exact_mut(width).rev();
            for (upper, lower) in upper.chunks_exact_mut(width).zip(lower) {
                upper.swap_with_slice(lower);
            }
        }
        result
    }
}

fn read_mvc2(screen: &mut Screen, data: &[u8]) -> Result<Shown> {
    screen.colors.as_mut().unwrap().fill(0);
    let mut bytes = Bytes(data);
    // The size once more.
    bytes.take(4)?;
    if bytes.byte()? != 0 {
        return Err(Error::Unsupported("pictures with a bitmap"));
    }
    let count = usize::from(bytes.byte()?);
    let mut palette = [0; 128];
    for (place, &color) in palette.iter_mut().zip(bytes.take(3 * count)?.as_chunks().0) {
        *place = join(color);
    }
    for at in places(screen) {
        let first = bytes.byte()?;
        if first & 0x80 != 0 {
            let value = first << 2 | first >> 4 & 3;
            let color = match first & 0x40 {
                0 => {
                    let [green, red] = bytes.array()?;
                    [red, green, value]
                }
                _ => [value; 3],
            };
            four_by_four(screen, at, |_, _| join(color));
            continue;
        }
        let second = bytes.byte()?;
        let mut numbers = [first, second, first, second, first, second, first, second];
        if second & 0x80 == 0 {
            numbers[2..].copy_from_slice(bytes.take(6)?);
        }
        let colors = numbers.map(|number| palette[usize::from(number & 127)]);
        let is_plain = second & 0x80 != 0 && first == second & 127;
        let bits = if is_plain { 0 } else { bytes.small_word()? };
        four_by_four(screen, at, |part, place| {
            colors[2 * part + usize::from(bits >> place & 1)]
        });
    }
    Ok(Shown::Whole)
}
