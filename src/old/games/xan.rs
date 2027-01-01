//! Xan of Wing Commander III. Runs of pixels come from the last picture or are new, and a file
//! can have many palettes.

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::{repeat, show};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// The most palettes in a file.
const MOST_PALETTES: usize = 256;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    palettes: Vec<Palette>,
    palette: usize,
    /// Whether the video starts again, and with it the palettes.
    is_start: bool,
    last: Option<Canvas>,
    is_damaged: bool,
}

/// Unpacks at most `size` bytes: new ones, and copies of those before.
pub(super) fn unpack(bytes: &mut Bytes, size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let code = usize::from(bytes.byte()?);
        let (new, copy) = match code {
            0..0x80 => {
                let distance = (code & 0x60) << 3 | usize::from(bytes.byte()?);
                (code & 3, Some((distance + 1, (code >> 2 & 7) + 3)))
            }
            0x80..0xc0 => {
                let word = usize::from(bytes.word()?);
                (word >> 14, Some(((word & 0x3fff) + 1, (code & 0x3f) + 4)))
            }
            0xc0..0xe0 => {
                let distance = (code & 0x10) << 12 | usize::from(bytes.word()?);
                let count = (code & 0xc) << 6 | usize::from(bytes.byte()?);
                (code & 3, Some((distance + 1, count + 5)))
            }
            0xe0..0xfc => (4 * (code & 31) + 4, None),
            _ => (code & 3, None),
        };
        let count = copy.map_or(0, |(_, count)| count);
        if new + count > size - out.len() {
            return Err(Error::Invalid("too much unpacked data"));
        }
        out.extend(bytes.take(new)?);
        if let Some((distance, count)) = copy {
            repeat(&mut out, distance, count)?;
        }
        if code >= 0xfc {
            break;
        }
    }
    Ok(out)
}

/// The number in the codes that ends the data.
const END: usize = 22;

/// Reads at most `size` bytes with Huffman codes. All are less than [`END`].
fn read_codes(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let (&count, data) = data.split_first().ok_or(Error::UnexpectedEnd)?;
    let count = usize::from(count);
    // The nodes after a bit that is 0, and those after one that is 1. Numbers above the end are
    // nodes too.
    let nodes = data.split_at_checked(2 * count);
    let (nodes, data) = nodes.ok_or(Error::UnexpectedEnd)?;
    let mut bits = data
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| byte >> bit & 1));
    let mut out = Vec::new();
    let root = END + count;
    let mut node = root;
    while node != END {
        let bit = bits.next().ok_or(Error::UnexpectedEnd)?;
        let place = node - END - 1 + usize::from(bit) * count;
        let value = *nodes.get(place).ok_or(Error::Invalid("a code"))?;
        node = value.into();
        if node < END {
            if out.len() == size {
                break;
            }
            out.push(value);
            node = root;
        }
    }
    Ok(out)
}

/// Changes a color as the game does. This is about `(value / 64) ^ 0.8`, but the game did not
/// calculate it exactly.
fn brighten(value: u8) -> u8 {
    let multiply = |a: u32, b: u32| (a * b) >> 16;
    let power_4 = |a: u32| multiply(multiply(a, a), multiply(a, a));
    let goal = u32::from(value.rotate_left(2)) << 8;
    let (mut low, mut high) = (goal, 0xff40);
    for _ in 0..15 {
        let middle = (low + high) >> 1;
        match multiply(power_4(middle), middle) > goal {
            true => high = middle,
            false => low = middle,
        }
    }
    ((power_4((low + high) >> 1) + 0x80) >> 8) as u8
}

/// Changes the picture. Returns whether all of it is new.
fn read(data: &[u8], canvas: &mut Canvas, last: Option<&Canvas>) -> Result<bool> {
    let mut header = Bytes(data);
    let mut part = || -> Result<&[u8]> {
        let place = usize::from(header.small_word()?);
        data.get(place..).ok_or(Error::UnexpectedEnd)
    };
    let (codes, sizes, vectors, new) = (part()?, part()?, part()?, part()?);
    let pixels = canvas.pixels.len();
    let codes = read_codes(codes, pixels)?;
    let (mut sizes, mut vectors) = (Bytes(sizes), Bytes(vectors));
    let (&kind, new) = new.split_first().ok_or(Error::UnexpectedEnd)?;
    let unpacked;
    let mut new = Bytes(match kind {
        2 => {
            unpacked = unpack(&mut Bytes(new), pixels)?;
            &unpacked
        }
        _ => new,
    });
    let (mut is_new, mut is_missing) = (true, false);
    // Whether the next run without a vector has new pixels.
    let mut is_next_new = false;
    let mut at = 0;
    for code in codes {
        if at == pixels {
            break;
        }
        let count = match code {
            0 => {
                is_next_new = !is_next_new;
                continue;
            }
            1..=8 => code.into(),
            12..=18 => usize::from(code) - 10,
            9 | 19 => sizes.byte()?.into(),
            10 | 20 => sizes.word()?.into(),
            _ => {
                let [a, b, c] = sizes.array()?;
                u32::from_be_bytes([0, a, b, c]) as usize
            }
        };
        if count > pixels - at {
            return Err(Error::Invalid("too many pixels"));
        }
        if code < 12 {
            // These take turns.
            is_next_new = !is_next_new;
            if !is_next_new {
                let run = canvas.pixels[at..at + count].iter_mut();
                let pairs = run.zip(new.take(count)?);
                pairs.for_each(|(pixel, &new)| *pixel = new.into());
            } else {
                // The canvas already has these.
                is_new = false;
                is_missing |= last.is_none();
            }
        } else {
            let vector = vectors.byte()? as i8;
            let [x, y] = [vector >> 4, vector << 4 >> 4].map(isize::from);
            is_next_new = false;
            is_new = false;
            if let Some(last) = last {
                let width = canvas.width;
                let left = (at % width).checked_add_signed(x).filter(|x| *x < width);
                let top = (at / width).checked_add_signed(y);
                let top = top.filter(|y| *y < canvas.height);
                let (Some(left), Some(top)) = (left, top) else {
                    return Err(Error::Invalid("a run from outside of the picture"));
                };
                let from = last.pixels[top * width + left..].iter();
                let pairs = canvas.pixels[at..at + count].iter_mut().zip(from);
                pairs.for_each(|(pixel, &from)| *pixel = from);
            } else {
                is_missing = true;
            }
        }
        at += count;
    }
    match (at < pixels, is_missing) {
        (true, _) => Err(Error::UnexpectedEnd),
        (_, true) => Err(Error::Missing("the picture before")),
        _ => Ok(is_new),
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let mut bytes = Bytes(data);
        let data = loop {
            let name: [u8; 4] = bytes.array()?;
            let size = u32::from_be_bytes(bytes.array()?) as usize;
            if &name == b"VGA " {
                break bytes.0;
            }
            let chunk = bytes.take(size)?;
            match &name {
                b"PALT" => {
                    if std::mem::take(&mut self.is_start) {
                        self.palettes.clear();
                    }
                    let colors = chunk.first_chunk::<768>().ok_or(Error::UnexpectedEnd)?;
                    if self.palettes.len() == MOST_PALETTES {
                        return Err(Error::Invalid("too many palettes"));
                    }
                    let bright: [u8; 256] = std::array::from_fn(|value| brighten(value as u8));
                    let colors: &[_; 256] = colors.as_chunks().0.try_into().unwrap();
                    let colors = colors.map(|color| color.map(|value| bright[usize::from(value)]));
                    self.palettes.push(colors);
                }
                b"SHOT" => {
                    let number = chunk.first_chunk().ok_or(Error::UnexpectedEnd)?;
                    self.palette = u32::from_le_bytes(*number) as usize;
                }
                _ => {}
            }
        };
        let palette = self.palettes.get(self.palette);
        let palette = palette.ok_or(Error::Missing("the palette"))?;
        let empty = || Canvas::new(size.0, size.1);
        let mut canvas = self.last.clone().unwrap_or_else(empty);
        let result = read(data, &mut canvas, self.last.as_ref());
        let look = (Pixels::Numbers, palette);
        let canvas = self.last.insert(canvas);
        show(
            canvas,
            look,
            result,
            &mut self.is_damaged,
            timestamp,
            output,
        )
    }

    /// The palettes stay, because the file only has them at the start.
    fn reset(&mut self) {
        self.is_start = true;
        self.last = None;
        self.is_damaged = false;
    }
}
