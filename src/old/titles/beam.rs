//! VB by Beam Software, in files SIFF. Blocks of 4x4 pixels come from the last picture, or have one
//! or two colors. A packet starts with the flags of the chunk.

use super::*;

/// Which pixels have the second color. The first pixel is the lowest bit.
const PATTERNS: [u16; 64] = [
    0x0660, 0xff00, 0xcccc, 0xf000, 0x8888, 0x000f, 0x1111, 0xfec8, 0x8cef, 0x137f, 0xf731, 0xc800,
    0x008c, 0x0013, 0x3100, 0xcc00, 0x00cc, 0x0033, 0x3300, 0x0ff0, 0x6666, 0x00f0, 0x0f00, 0x2222,
    0x4444, 0xf600, 0x8cc8, 0x006f, 0x1331, 0x318c, 0xc813, 0x33cc, 0x6600, 0x0cc0, 0x0066, 0x0330,
    0xf900, 0xc88c, 0x009f, 0x3113, 0x6000, 0x0880, 0x0006, 0x0110, 0xcc88, 0xfc00, 0x00cf, 0x88cc,
    0x003f, 0x1133, 0x3311, 0xf300, 0x6ff6, 0x0603, 0x08c6, 0x8c63, 0xc631, 0x6310, 0xc060, 0x0136,
    0x136c, 0x36c8, 0x6c80, 0x324c,
];

pub(crate) struct Vb;

impl Game for Vb {
    const MULTIPLE: usize = 4;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Vb> {
        Ok(Vb)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let flags = bytes.small_word()?;
        let mut offset = 0;
        if flags & 1 != 0 {
            let x = isize::from(bytes.small_word()? as i16);
            let y = isize::from(bytes.small_word()? as i16);
            offset = x + y * screen.width as isize;
        }
        // The sizes count themselves too.
        let mut chunk = || {
            let size = u32::from_le_bytes(bytes.array()?) as usize;
            bytes.take(size.saturating_sub(4))
        };
        let mut is_whole = false;
        let mut result = Ok(());
        if flags & 8 != 0 {
            let data = chunk()?;
            let last = std::mem::replace(&mut screen.pixels, vec![0; 0]);
            screen.pixels.resize(last.len(), 0);
            let blocks = read_blocks(screen, data, &last, offset);
            result = blocks.map(|whole| is_whole = whole);
        }
        if flags & 0x10 != 0 {
            let mut bytes = Bytes(chunk()?);
            let first = usize::from(bytes.byte()?);
            let count = match bytes.byte()? {
                0 => 256,
                count => usize::from(count),
            };
            let colors = bytes.take(3 * count)?;
            set_colors(&mut screen.palette, first, colors, |color| color)?;
        }
        result.map(|()| Shown::whole_if(is_whole))
    }
}

/// Reads the blocks. Tells whether none came from the last picture.
fn read_blocks(screen: &mut Screen, data: &[u8], last: &[u8], offset: isize) -> Result<bool> {
    let mut bytes = Bytes(data);
    let width = screen.width;
    let mut kinds = 0;
    let mut is_whole = true;
    for number in 0..screen.pixels.len() / 16 {
        if number % 4 == 0 {
            kinds = bytes.byte()?;
        }
        let kind = kinds >> 6;
        kinds <<= 2;
        let block = number / (width / 4) * 4 * width + number % (width / 4) * 4;
        // A pixel of the last picture. Outside of it, rows of blocks are black.
        let old = |at: usize, offset: isize| {
            let place = (block + at) as isize + offset;
            usize::try_from(place).ok().and_then(|at| last.get(at))
        };
        let mut set = |pixel: &dyn Fn(usize, usize) -> u8| {
            for y in 0..4 {
                for x in 0..4 {
                    screen.pixels[block + y * width + x] = pixel(x, y);
                }
            }
        };
        let mut copy = |offset: isize| {
            set(&|x, y| {
                let row = y * width;
                let is_inside = old(row, offset).and(old(row + 3, offset)).is_some();
                let pixel = old(row + x, offset).filter(|_| is_inside);
                pixel.copied().unwrap_or(0)
            });
        };
        match kind {
            0 => {
                copy(offset);
                is_whole = false;
            }
            1 => match bytes.byte()? {
                0 => {
                    let pixels = bytes.take(16)?;
                    set(&|x, y| pixels[4 * y + x]);
                }
                vector => {
                    let [x, y] = [vector & 15, vector >> 4].map(|v| isize::from(v as i8 ^ 8) - 8);
                    copy(offset + x + y * width as isize);
                    is_whole = false;
                }
            },
            2 => {
                let color = bytes.byte()?;
                set(&|_, _| color);
            }
            _ => {
                let code = bytes.byte()?;
                let pattern = PATTERNS[usize::from(code & 63)];
                let has_second = |x: usize, y: usize| pattern >> (4 * y + x) & 1 != 0;
                let first = bytes.byte()?;
                match code >> 6 {
                    0 => {
                        let second = bytes.byte()?;
                        set(&|x, y| if has_second(x, y) { second } else { first });
                    }
                    // Some pixels stay.
                    kind @ 1..=2 => {
                        is_whole = false;
                        set(&|x, y| match has_second(x, y) == (kind == 2) {
                            true => old(y * width + x, offset).copied().unwrap_or(first),
                            false => first,
                        });
                    }
                    _ => return Err(Error::Invalid("the kind of a block")),
                }
            }
        }
    }
    Ok(is_whole)
}
