//! BFI, with runs of pixels and copies from the same picture. The colors are in the header of the
//! file.

use super::*;

pub(crate) struct Bfi;

impl Game for Bfi {
    fn new(screen: &mut Screen, config: &[u8]) -> Result<Bfi> {
        set_colors(&mut screen.palette, 0, config, vga)?;
        Ok(Bfi)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        // The size without packing.
        bytes.take(4)?;
        let mut pen = Pen::new(&mut screen.pixels);
        let mut is_whole = true;
        while pen.left() > 0 {
            let first = bytes.byte()?;
            let kind = first >> 6;
            let mut count = usize::from(first & 63);
            let mut distance = 0;
            match (count, kind) {
                (0, 1) => {
                    count = bytes.byte()?.into();
                    distance = bytes.small_word()?.into();
                }
                (0, _) => count = bytes.small_word()?.into(),
                (_, 1) => distance = bytes.byte()?.into(),
                _ => {}
            }
            if (count, kind) == (0, 2) {
                break;
            }
            let pixels = count << [0, 2, 0, 1][usize::from(kind)];
            if pixels > pen.left() {
                break;
            }
            match kind {
                0 => pen.put(bytes.take(count)?)?,
                1 => {
                    is_whole &= distance > 0;
                    pen.repeat(distance, pixels)?;
                }
                2 => {
                    is_whole = false;
                    pen.at += count;
                }
                _ => {
                    let colors: [u8; 2] = bytes.array()?;
                    let pairs = pen.next(pixels)?.as_chunks_mut().0;
                    pairs.fill(colors);
                }
            }
        }
        Ok(Shown::whole_if(is_whole && pen.left() == 0))
    }
}
