//! VID by Bethesda Softworks: runs of pixels. Before the data of a picture, there is the byte that
//! tells which kind it is. Colors come in packets of their own.

use super::*;

pub(crate) struct Vid;

impl Game for Vid {
    fn new(_: &mut Screen, _: &[u8]) -> Result<Vid> {
        Ok(Vid)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let kind = bytes.byte()?;
        let mut first = 0;
        match kind {
            1 | 3 => {}
            2 => {
                set_colors(&mut screen.palette, 0, bytes.take(768)?, vga)?;
                return Ok(Shown::Nothing);
            }
            4 => first = usize::from(bytes.small_word()?),
            _ => return Err(Error::Invalid("the kind of a packet")),
        }
        if first >= screen.height {
            return Err(OUTSIDE);
        }
        let mut pen = Pen::new(&mut screen.pixels);
        pen.at = first * screen.width;
        // The 0 at the end can be left out.
        while pen.left() > 0 && !bytes.0.is_empty() {
            let code = bytes.byte()?;
            let count = usize::from(code & 0x7f).min(pen.left());
            match (code, kind) {
                (0, _) => break,
                (1..0x80, _) => pen.put(bytes.take(count)?)?,
                (_, 3) => pen.fill(count, bytes.byte()?)?,
                _ => pen.at += count,
            }
        }
        Ok(Shown::whole_if(kind == 3))
    }
}
