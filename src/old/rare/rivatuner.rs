//! The videos of RivaTuner (RTV1), which consist of DXT1 blocks. Blocks can repeat, and some are
//! not compressed.

use super::*;
use crate::live::texture::read_colors;

#[derive(Default)]
pub(crate) struct RivaTuner;

/// Draws all blocks. The bottom row comes first.
fn draw(bytes: &mut Bytes, canvas: &mut Canvas, has_short: bool) -> Result<()> {
    let (mut block, mut run) = ([0; 8], 0u16);
    for top in (0..canvas.height).step_by(4) {
        for x in (0..canvas.width).step_by(4) {
            run = run.saturating_sub(1);
            if run == 0 {
                let ends @ [a, b, c, d] = bytes.array()?;
                let words = [u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])];
                match words {
                    [first, second] if first == second && has_short => {
                        block = [a, b, c, d, 0, 0, 0, 0];
                    }
                    [1, 0xffff] => {
                        let (pixels, _) = bytes.take(48)?.as_chunks::<3>();
                        for (at, &[blue, green, red]) in pixels.iter().enumerate() {
                            let y = canvas.height - 1 - top - at / 4;
                            canvas.row(y)[x + at % 4] = u32::from_be_bytes([0, red, green, blue]);
                        }
                        continue;
                    }
                    [0, 1..=0xffff] => run = words[1],
                    _ => {
                        block[..4].copy_from_slice(&ends);
                        block[4..].copy_from_slice(bytes.take(4)?);
                    }
                }
            }
            // Red and blue are the other way around in these blocks.
            for (at, [blue, green, red]) in read_colors(&block, true).into_iter().enumerate() {
                let y = canvas.height - 1 - top - at / 4;
                canvas.row(y)[x + at % 4] = (red << 16 | green << 8 | blue) as u32;
            }
        }
    }
    Ok(())
}

impl Format for RivaTuner {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut bytes = Bytes(data);
        if bytes.take(4)? != b"DXT1" {
            return Err(Error::Invalid("the start of the packet"));
        }
        let mut number = || Ok(u32::from_le_bytes(bytes.array()?));
        let has_short = number()? != 0;
        let (width, height) = (number()? as usize, number()? as usize);
        check_size(width, height)?;
        let (wide, high) = (width.next_multiple_of(4), height.next_multiple_of(4));
        let mut canvas = Canvas::new(wide, high);
        let result = draw(&mut bytes, &mut canvas, has_short);
        canvas.show(
            (width, height),
            Pixels::Rgb,
            &[[0; 3]; 256],
            timestamp,
            (true, result.is_err()),
            output,
        )?;
        result
    }

    fn reset(&mut self) {}
}
