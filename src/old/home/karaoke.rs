//! CD Graphics, the pictures on karaoke discs. A packet is one of their 24 bytes, and 300 of them
//! are read in a second.

use super::*;

const WIDTH: usize = 300;
const HEIGHT: usize = 216;
/// The part around the text, which hides what is drawn for scrolling.
const BORDER: (usize, usize) = (6, 12);

#[derive(Default)]
pub(crate) struct CdGraphics {
    /// How far tiles are moved.
    right: usize,
    down: usize,
}

impl Game for CdGraphics {
    const SIZE: Option<(usize, usize)> = Some((WIDTH, HEIGHT));

    fn new(_: &mut Screen, _: &[u8]) -> Result<CdGraphics> {
        Ok(CdGraphics::default())
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let [command, kind, _, _] = bytes.array()?;
        if command & 0x3f != 9 {
            return Ok(Shown::Nothing);
        }
        let data: [u8; 16] = bytes.array()?;
        let color = data[0] & 15;
        match kind & 0x3f {
            // This is repeated in case one is lost.
            1 if data[1] & 15 == 0 => screen.pixels.fill(color),
            2 if data[1] & 15 == 0 => {
                for (y, row) in screen
                    .pixels
                    .as_chunks_mut::<WIDTH>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    if (BORDER.1..HEIGHT - BORDER.1).contains(&y) {
                        row[..BORDER.0].fill(color);
                        row[WIDTH - BORDER.0..].fill(color);
                    } else {
                        row.fill(color);
                    }
                }
            }
            kind @ (6 | 38) => self.draw(screen, &data, kind == 38)?,
            kind @ (20 | 24) => self.scroll(screen, &data, kind == 24),
            kind @ (30 | 31) => {
                let first = 8 * usize::from(kind - 30);
                let places = screen.palette[first..].iter_mut();
                for (place, &[high, low]) in places.zip(data.as_chunks().0) {
                    let color = u16::from(high) << 6 | u16::from(low & 0x3f);
                    *place = [8, 4, 0].map(|shift| (color >> shift & 15) as u8 * 17);
                }
            }
            // One of these sets colors that let a video behind the text through.
            _ => {}
        }
        Ok(Shown::Change)
    }
}

impl CdGraphics {
    /// Draws 6x12 pixels with two colors.
    fn draw(&self, screen: &mut Screen, data: &[u8; 16], is_xor: bool) -> Result<()> {
        let x = usize::from(data[3] & 0x3f) * 6 + self.right;
        let y = usize::from(data[2] & 0x1f) * 12 + self.down;
        if x + 6 > WIDTH || y + 12 > HEIGHT {
            return Err(OUTSIDE);
        }
        for (row, bits) in data[4..].iter().enumerate() {
            let pixels = &mut screen.pixels[(y + row) * WIDTH + x..][..6];
            for (column, pixel) in pixels.iter_mut().enumerate() {
                let color = data[usize::from(bits >> (5 - column) & 1)] & 15;
                *pixel = if is_xor { *pixel ^ color } else { color };
            }
        }
        Ok(())
    }

    /// Moves everything. What comes in is one color, or what goes out on the other side.
    fn scroll(&mut self, screen: &mut Screen, data: &[u8; 16], is_copy: bool) {
        let right = usize::from(data[1] & 7).min(BORDER.0 - 1);
        let down = usize::from(data[2] & 15).min(BORDER.1 - 1);
        let step = |command: u8, size: usize| match command >> 4 & 3 {
            1 => size as isize,
            2 => -(size as isize),
            _ => 0,
        };
        let x_step = right as isize - self.right as isize + step(data[1], BORDER.0);
        let y_step = self.down as isize - down as isize + step(data[2], BORDER.1);
        (self.right, self.down) = (right, down);
        let old = screen.pixels.clone();
        for (number, pixel) in screen.pixels.iter_mut().enumerate() {
            let x = (number % WIDTH) as isize - x_step;
            let y = (number / WIDTH) as isize - y_step;
            let is_inside = (0..WIDTH as isize).contains(&x) && (0..HEIGHT as isize).contains(&y);
            *pixel = match is_copy || is_inside {
                true => {
                    let x = x.rem_euclid(WIDTH as isize) as usize;
                    old[y.rem_euclid(HEIGHT as isize) as usize * WIDTH + x]
                }
                false => data[0] & 15,
            };
        }
    }
}
