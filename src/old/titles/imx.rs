//! IMX by Simbiosis. All new pixels that are not in a run are kept, and later pictures can use
//! them again. A packet has whole chunks, with their sizes and kinds.

use super::*;

const MOST: usize = 0x8000;

pub(crate) struct Imx {
    /// The first pixels that were new.
    kept: Vec<u8>,
}

impl Game for Imx {
    const SIZE: Option<(usize, usize)> = Some((320, 160));

    fn new(_: &mut Screen, _: &[u8]) -> Result<Imx> {
        Ok(Imx { kept: Vec::new() })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let mut shown = Shown::Nothing;
        while !bytes.0.is_empty() {
            let size = u32::from_le_bytes(bytes.array()?) as usize;
            let kind = u32::from_le_bytes(bytes.array()?);
            let data = bytes.take(size)?;
            match kind {
                0xaa98 => set_colors(&mut screen.palette, 0, data, dark)?,
                0xaa97 => shown = self.read_picture(screen, data)?,
                _ => return Err(Error::Invalid("the kind of a chunk")),
            }
        }
        Ok(shown)
    }
}

impl Imx {
    fn read_picture(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let mut pen = Pen::new(&mut screen.pixels);
        let mut is_whole = true;
        while !bytes.0.is_empty() && pen.left() > 0 {
            let code = bytes.byte()?;
            let count = usize::from(code & 63);
            match (code >> 6, count) {
                (0, _) => {
                    pen.at += count;
                    is_whole = false;
                }
                (1, 0) => {
                    let first = usize::from(bytes.small_word()?);
                    let count = usize::from(bytes.byte()?).min(pen.left());
                    if first >= MOST {
                        return Err(Error::Invalid("the place of old pixels"));
                    }
                    for at in first..MOST.min(first + count) {
                        pen.fill(1, self.kept.get(at).copied().unwrap_or(0))?;
                    }
                    is_whole = false;
                }
                (1, _) => {
                    let pixels = bytes.take(count.min(pen.left()))?;
                    pen.put(pixels)?;
                    let left = MOST - self.kept.len();
                    self.kept.extend(&pixels[..pixels.len().min(left)]);
                }
                (2, _) => pen.fill(count.min(pen.left()), bytes.byte()?)?,
                _ => {
                    pen.at += 64 * count + usize::from(bytes.byte()?);
                    is_whole = false;
                }
            }
        }
        Ok(Shown::whole_if(is_whole && pen.left() == 0))
    }
}
