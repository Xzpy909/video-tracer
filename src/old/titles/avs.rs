//! AVS, in a few games. It has nothing to do with the Chinese standards of this name. Every
//! picture has 256 small blocks of pixels of its own, and the number of one for each place.

use super::*;

pub(crate) struct Avs;

impl Game for Avs {
    const SIZE: Option<(usize, usize)> = Some((318, 198));

    fn new(_: &mut Screen, _: &[u8]) -> Result<Avs> {
        Ok(Avs)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let mut head: [u8; 4] = bytes.array()?;
        if head[1] == 3 {
            let first = usize::from(bytes.small_word()?);
            let count = usize::from(bytes.small_word()?);
            set_colors(&mut screen.palette, first, bytes.take(3 * count)?, vga)?;
            head = bytes.array()?;
        }
        if head[1] != 1 {
            return Err(Error::Invalid("the kind of a packet"));
        }
        let (width, height) = match head[0] {
            0 | 1 => (3, 3),
            2 => (2, 2),
            3 => (2, 3),
            _ => return Err(Error::Invalid("the kind of a picture")),
        };
        let is_whole = head[0] == 0;
        let blocks = bytes.take(256 * width * height)?;
        let (columns, rows) = (screen.width / width, screen.height / height);
        // Whether there is a new block. Each row starts with a new byte.
        let map = match is_whole {
            true => &[],
            false => bytes.take(columns.div_ceil(8) * rows)?,
        };
        for row in 0..rows {
            for column in 0..columns {
                let at = row * columns.div_ceil(8) + column / 8;
                if !is_whole && map[at] << (column % 8) & 0x80 == 0 {
                    continue;
                }
                let block = usize::from(bytes.byte()?) * width * height;
                let pixels = blocks[block..][..width * height].chunks_exact(width);
                for (y, pixels) in pixels.enumerate() {
                    let at = (row * height + y) * screen.width + column * width;
                    screen.pixels[at..at + width].copy_from_slice(pixels);
                }
            }
        }
        Ok(Shown::whole_if(is_whole))
    }
}
