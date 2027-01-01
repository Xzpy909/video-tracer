//! RL2, in a few games. There can be a picture behind all others, which shows where a run has
//! the color 0.

use super::*;

pub(crate) struct Rl2 {
    /// Where the runs start.
    first: usize,
    back: Option<Vec<u8>>,
}

impl Game for Rl2 {
    const SIZE: Option<(usize, usize)> = Some((320, 200));

    fn new(screen: &mut Screen, config: &[u8]) -> Result<Rl2> {
        let mut bytes = Bytes(config);
        let first = usize::from(bytes.small_word()?);
        if first >= screen.pixels.len() {
            return Err(OUTSIDE);
        }
        // How many colors are used.
        bytes.take(4)?;
        set_colors(&mut screen.palette, 0, bytes.take(768)?, |color| color)?;
        let mut back = None;
        if !bytes.0.is_empty() {
            let mut pixels = screen.pixels.clone();
            read_runs(bytes, &mut pixels, false)?;
            back = Some(pixels);
        }
        Ok(Rl2 { first, back })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        match &self.back {
            Some(back) => screen.pixels.copy_from_slice(back),
            None => screen.pixels.fill(0),
        }
        let pixels = &mut screen.pixels[self.first..];
        read_runs(Bytes(data), pixels, self.back.is_some())?;
        Ok(Shown::Whole)
    }
}

fn read_runs(mut bytes: Bytes, pixels: &mut [u8], has_back: bool) -> Result<()> {
    let mut pen = Pen::new(pixels);
    while !bytes.0.is_empty() && pen.left() > 0 {
        let first = bytes.byte()?;
        let count = match first & 0x80 {
            0 => 1,
            _ => bytes.byte()?,
        };
        if count == 0 {
            break;
        }
        let count = usize::from(count).min(pen.left());
        match (first & 0x7f, has_back) {
            (0, true) => pen.at += count,
            (color, true) => pen.fill(count, color | 0x80)?,
            (color, false) => pen.fill(count, color)?,
        }
    }
    Ok(())
}
