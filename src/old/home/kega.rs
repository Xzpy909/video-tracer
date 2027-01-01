//! Kega Game Video, with which the emulator Kega Fusion records games. Pixels have 15 bits. There
//! are copies from this picture and from the last one.

use super::*;

#[derive(Default)]
pub(crate) struct Kega {
    last: Vec<u32>,
}

impl Game for Kega {
    const HAS_SIZE: bool = true;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Kega> {
        Ok(Kega::default())
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let [width, height] = bytes.array()?.map(|side: u8| 8 * (usize::from(side) + 1));
        if data.len() < 2 + width * height / 513 {
            return Err(Error::UnexpectedEnd);
        }
        screen.set_size((width, height), false)?;
        let all = width * height;
        let pixels = screen.colors.as_mut().unwrap();
        self.last.clone_from(pixels);
        // Up to eight places in the last picture, as distances from the same place.
        let mut places = [None; 8];
        let mut at = 0;
        let mut is_whole = true;
        while at < all {
            let code = usize::from(bytes.small_word()?);
            if code & 0x8000 == 0 {
                pixels[at] = from_15_bits(code as u16);
                at += 1;
                continue;
            }
            let count = match code >> 13 & 3 {
                0 => 2,
                1 => 3,
                2 => 4 + usize::from(bytes.byte()?),
                _ => 3 + (code & 0x3ff),
            };
            let end = at + count;
            if end > all {
                return Err(OUTSIDE);
            }
            if code >> 13 & 3 == 3 {
                let place = &mut places[code >> 10 & 7];
                let distance = match *place {
                    Some(distance) => distance,
                    None => {
                        let [low, middle, high] = bytes.array()?;
                        *place.insert(u32::from_le_bytes([low, middle, high, 0]) as usize)
                    }
                };
                // After the last pixel comes the first one again.
                let start = (at + distance) % all;
                let source = self.last.iter().cycle().skip(start);
                for (pixel, &color) in pixels[at..end].iter_mut().zip(source) {
                    *pixel = color;
                }
                is_whole = false;
            } else {
                let distance = (code & 0x1fff) + 1;
                let start = at.checked_sub(distance).ok_or(BEFORE)?;
                for step in 0..count {
                    pixels[at + step] = pixels[start + step];
                }
            }
            at = end;
        }
        Ok(Shown::whole_if(is_whole))
    }
}
