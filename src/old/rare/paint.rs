//! Deluxe Paint Animation, which has pixels that are numbers of colors.

use super::*;

/// The size of the part before the palette, which has ranges of colors that move.
const RANGES: usize = 128;

#[derive(Default)]
pub(crate) struct DeluxePaint {
    size: Option<(usize, usize)>,
    palette: Option<Box<Palette>>,
    canvas: Option<Canvas>,
    is_damaged: bool,
}

/// What happens to some pixels.
enum Step {
    Skip,
    Copy,
    Run(u8),
}

fn draw(data: &[u8], canvas: &mut Canvas) -> Result<IsWhole> {
    let mut bytes = Bytes(data);
    // The first number is the kind of the data, and the second one how many bytes are left out.
    if bytes.array()? != [0x42, 0] {
        return Err(Error::Unsupported("this kind of packet"));
    }
    bytes.take(2)?;
    let (mut left, mut is_whole) = (&mut canvas.pixels[..], true);
    while !left.is_empty() && !bytes.0.is_empty() {
        let code = bytes.byte()?;
        let (step, count) = match (code >> 7, code & 127) {
            (0, 0) => {
                let count = bytes.byte()?;
                (Step::Run(bytes.byte()?), count.into())
            }
            (0, count) => (Step::Copy, count.into()),
            (_, 0) => {
                let code = usize::from(bytes.small_word()?);
                match (code >> 14, code & 0x3fff) {
                    (0, 0) => {
                        is_whole = false;
                        break;
                    }
                    (2, 0) => return Err(Error::Unsupported("this code")),
                    (_, 0) => continue,
                    (3, count) => (Step::Run(bytes.byte()?), count),
                    (2, count) => (Step::Copy, count),
                    // The bit above the count is part of it.
                    _ => (Step::Skip, code),
                }
            }
            (_, count) => (Step::Skip, count.into()),
        };
        let count = count.min(left.len());
        let (pixels, rest) = left.split_at_mut(count);
        match step {
            Step::Skip => is_whole &= count == 0,
            Step::Run(color) => pixels.fill(color.into()),
            Step::Copy => {
                let data = bytes.take(count)?;
                pixels
                    .iter_mut()
                    .zip(data)
                    .for_each(|(to, &from)| *to = from.into());
            }
        }
        left = rest;
    }
    Ok(is_whole && left.is_empty())
}

impl Format for DeluxePaint {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    /// Takes the part of the file from the ranges of colors to the palette.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let palette = config.get(RANGES..RANGES + 1024);
        self.palette = read_palette(palette.ok_or(Error::UnexpectedEnd)?);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (width, height) = self.size.unwrap_or((320, 200));
        check_size(width, height)?;
        let palette = self.palette.as_ref();
        let palette = palette.ok_or(Error::Missing("the palette"))?;
        let canvas = (self.canvas).get_or_insert_with(|| Canvas::new(width, height));
        let result = draw(data, canvas);
        let look = (Pixels::Numbers, &**palette);
        show(
            canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    fn reset(&mut self) {
        self.canvas = None;
        self.is_damaged = false;
    }
}
