//! BMV, in a few games. The picture is changed in place, from the start or from the end, as it
//! takes parts of itself that move.

use super::*;

const WIDTH: usize = 640;

pub(crate) struct Bmv;

/// Data that is read from the start or from the end.
struct Both<'a> {
    data: &'a [u8],
    is_forward: bool,
    /// The upper half of a byte.
    half: Option<u8>,
}

impl<'a> Both<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let middle = match self.is_forward {
            true => Some(count),
            false => self.data.len().checked_sub(count),
        };
        let parts = middle.and_then(|middle| self.data.split_at_checked(middle));
        let (first, second) = parts.ok_or(Error::UnexpectedEnd)?;
        let (taken, rest) = match self.is_forward {
            true => (first, second),
            false => (second, first),
        };
        self.data = rest;
        Ok(taken)
    }

    /// The lower half of a byte comes first.
    fn half(&mut self) -> Result<u32> {
        if let Some(half) = self.half.take() {
            return Ok(half.into());
        }
        let byte = self.take(1)?[0];
        self.half = Some(byte >> 4);
        Ok((byte & 15).into())
    }

    /// The last half has one of its two upper bits. Those before have 2 bits each.
    fn number(&mut self) -> Result<u32> {
        let mut number = 0;
        for shift in (0..24).step_by(2) {
            let half = self.half()?;
            number |= half << shift;
            if half > 3 {
                return Ok(number);
            }
        }
        Err(Error::Invalid("the length of a run"))
    }
}

impl Game for Bmv {
    const SIZE: Option<(usize, usize)> = Some((WIDTH, 429));

    fn new(_: &mut Screen, _: &[u8]) -> Result<Bmv> {
        Ok(Bmv)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let flags = bytes.byte()?;
        // Sound, and commands for the game.
        if flags & 0x20 != 0 {
            let count = usize::from(bytes.byte()?);
            bytes.take(65 * count)?;
        }
        if flags & 0x10 != 0 {
            bytes.take(if flags & 0x80 != 0 { 8 } else { 10 })?;
        }
        if flags & 8 != 0 {
            set_colors(&mut screen.palette, 0, bytes.take(768)?, |color| color)?;
        }
        let is_whole = flags & 3 == 3;
        let offset = match (flags & 4 != 0, is_whole) {
            (true, _) => isize::from(bytes.small_word()? as i16),
            (_, true) => -(WIDTH as isize),
            _ => 0,
        };
        change(screen, bytes.0, offset)?;
        Ok(Shown::whole_if(is_whole && flags & 4 == 0))
    }
}

/// Runs of three kinds: pixels that are `offset` further in the picture, new ones, and repeated
/// ones. Two of the same kind never come after each other.
fn change(screen: &mut Screen, data: &[u8], offset: isize) -> Result<()> {
    let is_forward = offset <= -(WIDTH as isize) || offset >= 0;
    let mut data = Both {
        data,
        is_forward,
        half: None,
    };
    let pixels = &mut screen.pixels;
    let size = pixels.len();
    let mut done = 0;
    let mut kind = 0;
    while done < size {
        let number = data.number()?;
        kind = (kind + 1 + number % 2 + 2) % 3 + 1;
        let count = (number >> 1) as usize - 1;
        if count == 0 || count > size - done {
            return Err(OUTSIDE);
        }
        let start = match is_forward {
            true => done,
            false => size - done - count,
        };
        match kind {
            1 => {
                for step in 0..count {
                    let at = start + if is_forward { step } else { count - 1 - step };
                    let from = at as isize + offset;
                    // There is a black row above the picture.
                    pixels[at] = match from < 0 && from >= -(WIDTH as isize) {
                        true => 0,
                        false => {
                            let from = usize::try_from(from).ok();
                            *from.and_then(|from| pixels.get(from)).ok_or(OUTSIDE)?
                        }
                    };
                }
            }
            2 => pixels[start..start + count].copy_from_slice(data.take(count)?),
            _ => {
                let before = match is_forward {
                    true => start.checked_sub(1),
                    false => Some(start + count),
                };
                let pixel = before.and_then(|at| pixels.get(at)).copied().unwrap_or(0);
                pixels[start..start + count].fill(pixel);
            }
        }
        done += count;
    }
    Ok(())
}
