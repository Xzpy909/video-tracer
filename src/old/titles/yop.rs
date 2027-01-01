//! YOP by Psygnosis. Every block of 2x2 pixels has colors of its own, or those of a block near it.
//! Pictures take turns with two parts of the palette.

use super::*;

/// The new pixel that each of the last three in a block has, and how many new ones there are.
const PIXELS: [[u8; 4]; 15] = [
    [1, 2, 3, 4],
    [1, 2, 0, 3],
    [1, 2, 1, 3],
    [1, 2, 2, 3],
    [1, 0, 2, 3],
    [1, 0, 0, 2],
    [1, 0, 1, 2],
    [1, 1, 2, 3],
    [0, 1, 2, 3],
    [0, 1, 0, 2],
    [1, 1, 0, 2],
    [0, 1, 1, 2],
    [0, 0, 1, 2],
    [0, 0, 0, 1],
    [1, 1, 1, 2],
];

/// How far to the right and down the other block is.
const VECTORS: [[isize; 2]; 16] = [
    [-4, -4],
    [-2, -4],
    [0, -4],
    [2, -4],
    [-4, -2],
    [-4, 0],
    [-3, -3],
    [-1, -3],
    [1, -3],
    [3, -3],
    [-3, -1],
    [-2, -2],
    [0, -2],
    [2, -2],
    [4, -2],
    [-2, 0],
];

pub(crate) struct Yop {
    /// How many colors a packet has.
    count: usize,
    /// Where they go, for both kinds of pictures.
    first: [u8; 2],
}

impl Game for Yop {
    const MULTIPLE: usize = 2;

    fn new(_: &mut Screen, config: &[u8]) -> Result<Yop> {
        match *config {
            [count, first, second, ..] => Ok(Yop {
                count: count.into(),
                first: [first, second],
            }),
            _ => Err(Error::Missing("the places of the colors")),
        }
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let head: [u8; 4] = bytes.array()?;
        let first = self.first.get(usize::from(head[0]));
        let first = *first.ok_or(Error::Invalid("the number of a palette"))?;
        let colors = bytes.take(3 * self.count)?;
        set_colors(&mut screen.palette, first.into(), colors, vga)?;

        let width = screen.width;
        // The lower half of a byte whose upper half was used.
        let mut left = None;
        let mut half = |bytes: &mut Bytes| -> Result<usize> {
            if let Some(half) = left.take() {
                return Ok(half);
            }
            let byte = usize::from(bytes.byte()?);
            left = Some(byte & 15);
            Ok(byte >> 4)
        };
        for y in (0..screen.height).step_by(2) {
            for x in (0..width).step_by(2) {
                let at = y * width + x;
                let code = half(&mut bytes)?;
                let block = match PIXELS.get(code) {
                    Some(&[second, third, last, count]) => {
                        let new = bytes.take(count.into())?;
                        [0, second, third, last].map(|number| new[usize::from(number)])
                    }
                    None => {
                        let [right, down] = VECTORS[half(&mut bytes)?];
                        let from_x = x.checked_add_signed(right).filter(|x| x + 2 <= width);
                        let from_y = y.checked_add_signed(down);
                        let (Some(x), Some(y)) = (from_x, from_y) else {
                            return Err(OUTSIDE);
                        };
                        [0, 1, width, width + 1].map(|step| screen.pixels[y * width + x + step])
                    }
                };
                screen.pixels[at..at + 2].copy_from_slice(&block[..2]);
                screen.pixels[at + width..at + width + 2].copy_from_slice(&block[2..]);
            }
        }
        Ok(Shown::Whole)
    }
}
