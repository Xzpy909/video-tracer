//! CDToons, in which the files of a program for cartoons were sold. Packets bring sprites, which
//! are drawn from back to front on a background until they are too old.

use std::collections::BTreeMap;

use super::*;

const MOST: u16 = 1200;

struct Sprite {
    /// The first picture without it.
    end: u16,
    data: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Toons {
    sprites: BTreeMap<u16, Sprite>,
    last_palette: u16,
}

impl Game for Toons {
    fn new(_: &mut Screen, _: &[u8]) -> Result<Toons> {
        Ok(Toons::default())
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        bytes.take(2)?;
        let number = bytes.word()?;
        bytes.take(3)?;
        let background = bytes.byte()?;
        bytes.take(20)?;
        let new_count = bytes.word()?;
        let new_start = usize::from(bytes.word()?);
        bytes.take(2)?;
        let [drawn_count, _] = bytes.array()?;
        let palette = bytes.word()?;
        let [is_palette_set, ..] = bytes.array::<6>()?;

        let (drawn, mut new) = data
            .split_at_checked(new_start)
            .ok_or(Error::UnexpectedEnd)?;
        for _ in 0..new_count {
            new = self.read_sprite(new)?;
        }
        if !read_differences(screen, Bytes(new))? {
            let drawn = Bytes(drawn.get(44..).ok_or(Error::UnexpectedEnd)?);
            self.draw(screen, drawn, drawn_count, background)?;
            if palette != 0 && palette != self.last_palette {
                self.set_palette(screen, palette, is_palette_set != 0)?;
            }
        }
        self.sprites.retain(|_, sprite| sprite.end > number);
        Ok(Shown::Change)
    }
}

impl Toons {
    /// Reads a sprite or a palette, and gives back what is behind it.
    fn read_sprite<'a>(&mut self, data: &'a [u8]) -> Result<&'a [u8]> {
        let mut bytes = Bytes(data);
        let number = bytes.word()?;
        bytes.take(2)?;
        let size = u32::from_be_bytes(bytes.array()?) as usize;
        // The first picture with it.
        bytes.take(2)?;
        let end = bytes.word()?;
        bytes.take(2)?;
        if number >= MOST || self.sprites.contains_key(&number) {
            return Err(Error::Invalid("the number of a sprite"));
        }
        let size = size.checked_sub(14).ok_or(Error::Invalid("a size"))?;
        let data = bytes.take(size)?.to_vec();
        self.sprites.insert(number, Sprite { end, data });
        Ok(bytes.0)
    }

    /// Draws sprites that are known.
    fn draw(&self, screen: &mut Screen, mut bytes: Bytes, count: u8, background: u8) -> Result<()> {
        let mut is_missing = false;
        for index in 0..count {
            let number = bytes.word()?;
            let [top, left, _, right] = [(); 4].map(|_| bytes.word());
            if index == 0 && number == 0 {
                screen.pixels.fill(background);
            }
            let (place, right) = ((left? as i16, top? as i16), right?);
            if right == 0 {
                continue;
            }
            let Some(sprite) = self.sprites.get(&number) else {
                is_missing = true;
                continue;
            };
            let mut data = Bytes(&sprite.data);
            let (height, width) = (data.word()?, data.word()?);
            data.take(10)?;
            draw_sprite(screen, data, place, (width, height))?;
        }
        match is_missing {
            true => Err(Error::Invalid("a sprite is missing")),
            false => Ok(()),
        }
    }

    fn set_palette(&mut self, screen: &mut Screen, number: u16, is_set: bool) -> Result<()> {
        let sprite = self.sprites.get(&number);
        let data = &sprite.ok_or(Error::Invalid("a palette is missing"))?.data;
        if data.len() != 256 * 6 {
            return Err(Error::Invalid("the size of a palette"));
        }
        self.last_palette = number;
        if !is_set {
            // 16 bits for red, green and blue.
            for (color, &[red, _, green, _, blue, _]) in
                screen.palette.iter_mut().zip(data.as_chunks().0)
            {
                *color = [red, green, blue];
            }
            screen.palette[0] = [0; 3];
        }
        Ok(())
    }
}

/// Draws what is only in this packet. Returns whether there was something.
fn read_differences(screen: &mut Screen, mut bytes: Bytes) -> Result<bool> {
    let mut is_drawn = false;
    while !bytes.0.is_empty() {
        let name: [u8; 4] = bytes.array()?;
        let size = u32::from_be_bytes(bytes.array()?) as usize;
        if name != *b"Diff" {
            let size = size.checked_sub(8).ok_or(Error::Invalid("a size"))?;
            bytes.take(size)?;
            continue;
        }
        let count = bytes.word()?;
        bytes.take(8)?;
        for _ in 0..count {
            let (top, left) = (bytes.word()? as i16, bytes.word()? as i16);
            bytes.take(4)?;
            let size = u32::from_be_bytes(bytes.array()?) as usize;
            let (width, height) = (bytes.word()?, bytes.word()?);
            let size = size.checked_sub(4).ok_or(Error::Invalid("a size"))?;
            let mut data = Bytes(bytes.take(size)?);
            data.take(4)?;
            draw_sprite(screen, data, (left, top), (width, height))?;
        }
        is_drawn = true;
    }
    Ok(is_drawn)
}

/// Draws runs of colors and single pixels. Each row starts with its size. Runs of the color 0 are
/// not drawn.
fn draw_sprite(
    screen: &mut Screen,
    mut bytes: Bytes,
    (left, top): (i16, i16),
    (width, height): (u16, u16),
) -> Result<()> {
    let (left, top) = (isize::from(left), isize::from(top));
    let end = (left + width as isize).min(screen.width as isize);
    if end <= 0 {
        return Ok(());
    }
    for y in top..(top + height as isize).min(screen.height as isize) {
        let size = bytes.word()?;
        let mut row = Bytes(bytes.take(size.into())?);
        if y < 0 {
            continue;
        }
        let pixels = &mut screen.pixels[y as usize * screen.width..][..screen.width];
        let mut x = left;
        while x < end {
            let head = row.byte()?;
            let next = x + isize::from(head & 0x7f) + 1;
            let shown = x.clamp(0, end) as usize..next.clamp(0, end) as usize;
            if head & 0x80 == 0 {
                // Of the last pixels, only those that are shown have to be there.
                let data = row.take((next.min(end) - x) as usize)?;
                let skip = data.len() - shown.len();
                pixels[shown].copy_from_slice(&data[skip..]);
            } else {
                let color = row.byte()?;
                if color != 0 {
                    pixels[shown].fill(color);
                }
            }
            x = next;
        }
    }
    Ok(())
}
