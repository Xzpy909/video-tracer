//! What files (`.jp2`) say about the colors of a picture.

use super::Reader;
use crate::error::{Error, Result};

/// What is known about a picture from outside.
#[derive(Debug, Clone, Default)]
pub(super) struct Hints {
    /// 16 for red, green and blue, 17 for gray, 18 for brightness and two differences.
    pub space: Option<u32>,
    /// Red, green and blue for each number, if the picture has numbers.
    pub palette: Option<Vec<[u8; 3]>>,
    /// What each component stands for: 1 to 3 for the colors, and 0 for how opaque it is.
    meanings: [Option<u32>; 4],
    /// The width of a pixel and its height in relation to it.
    pub pixel_aspect: Option<(u32, u32)>,
}

/// Takes the next box: its kind and what is inside.
fn next_box<'a>(data: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let (head, _) = data.split_first_chunk::<8>()?;
    let [a, b, c, d, kind @ ..] = *head;
    let (start, size) = match u32::from_be_bytes([a, b, c, d]) {
        // It goes up to the end.
        0 => (8, data.len()),
        1 => {
            let size = data.get(8..16)?.try_into().ok()?;
            (16, usize::try_from(u64::from_be_bytes(size)).ok()?)
        }
        size => (8, size as usize),
    };
    let inside = data.get(start..size.min(data.len()))?;
    *data = data.get(size..).unwrap_or(&[]);
    Some((kind, inside))
}

impl Hints {
    /// Reads the boxes of a file, and returns the picture.
    pub fn read_file<'a>(&mut self, mut data: &'a [u8]) -> &'a [u8] {
        while let Some((kind, inside)) = next_box(&mut data) {
            match &kind {
                b"jp2c" => return inside,
                b"jp2h" => self.read_header(inside),
                _ => {}
            }
        }
        &[]
    }

    /// Reads the boxes about the picture. They can have a box around them.
    pub fn read_header(&mut self, mut data: &[u8]) {
        while let Some((kind, inside)) = next_box(&mut data) {
            // Without what is damaged the picture is still fine.
            let _ = match &kind {
                b"jp2h" => {
                    data = inside;
                    Ok(())
                }
                b"colr" => self.read_space(Reader(inside)),
                b"pclr" => self.read_palette(Reader(inside)),
                b"cdef" => self.read_meanings(Reader(inside)),
                b"res " => self.read_resolution(inside),
                _ => Ok(()),
            };
        }
    }

    fn read_space(&mut self, mut data: Reader) -> Result<()> {
        let [method, _, _] = *data.take(3)? else {
            return Ok(());
        };
        if method == 1 {
            self.space = Some(data.number(4)?);
        }
        Ok(())
    }

    fn read_palette(&mut self, mut data: Reader) -> Result<()> {
        let (count, columns) = (data.number(2)?, data.byte()?);
        if count > 256 || columns != 3 {
            return Err(Error::Unsupported("such a palette in JPEG 2000"));
        }
        let mut bits = [0; 3];
        for bits in &mut bits {
            *bits = (data.byte()? & 0x7f) + 1;
        }
        let mut palette = Vec::new();
        for _ in 0..count {
            let mut color = [0; 3];
            for (color, bits) in color.iter_mut().zip(bits) {
                *color = match bits {
                    ..=8 => {
                        let value = data.byte()? << (8 - bits);
                        (value | value >> bits) as u8
                    }
                    9..=16 => (data.number(2)? >> (bits - 8)) as u8,
                    _ => return Err(Error::Unsupported("such a palette in JPEG 2000")),
                };
            }
            palette.push(color);
        }
        self.palette = Some(palette);
        Ok(())
    }

    fn read_meanings(&mut self, mut data: Reader) -> Result<()> {
        for _ in 0..data.number(2)? {
            let component = data.number(2)? as usize;
            let (_, meaning) = (data.number(2)?, data.number(2)?);
            if let (Some(own), 0..4) = (self.meanings.get_mut(component), meaning) {
                *own = Some(meaning);
            }
        }
        Ok(())
    }

    /// Reads how many samples there are in a meter.
    fn read_resolution(&mut self, mut data: &[u8]) -> Result<()> {
        while let Some((kind, inside)) = next_box(&mut data) {
            if !matches!(&kind, b"resc" | b"resd") {
                continue;
            }
            let mut inside = Reader(inside);
            let mut read = || Ok((u64::from(inside.number(2)?), u64::from(inside.number(2)?)));
            let (vertical, horizontal) = (read()?, read()?);
            let power = |byte: u32| i32::from(byte as u8 as i8);
            let (down, across) = (power(inside.byte()?), power(inside.byte()?));
            let (mut width, mut height) = (vertical.0 * horizontal.1, horizontal.0 * vertical.1);
            match down.abs_diff(across) {
                power @ 0..=9 if down > across => width *= 10u64.pow(power),
                power @ 0..=9 => height *= 10u64.pow(power),
                _ => return Err(Error::Invalid("the resolution")),
            }
            let (mut a, mut b) = (width, height);
            while b > 0 {
                (a, b) = (b, a % b);
            }
            let ratio = (width.checked_div(a), height.checked_div(a));
            if let (Some(width @ 1..), Some(height @ 1..)) = ratio
                && let (Ok(width), Ok(height)) = (width.try_into(), height.try_into())
            {
                self.pixel_aspect = Some((width, height));
            }
        }
        Ok(())
    }

    /// Which component each plane has: first the colors, then how opaque the picture is.
    pub fn order(&self, count: usize) -> Result<Vec<usize>> {
        let usual = |number: usize| {
            let is_last = count.is_multiple_of(2) && number == count - 1;
            if is_last { 0 } else { number as u32 + 1 }
        };
        let has_all = self.meanings[..count].iter().all(Option::is_some);
        let place = |number: usize| {
            let meaning = self.meanings[number].filter(|_| has_all);
            match meaning.unwrap_or(usual(number)) as usize {
                0 => count - 1,
                meaning => meaning - 1,
            }
        };
        let mut order: Vec<_> = (0..count).collect();
        order.sort_by_key(|&number| place(number));
        match order
            .iter()
            .enumerate()
            .all(|(at, &number)| place(number) == at)
        {
            true => Ok(order),
            false => Err(Error::Invalid("the order of the components")),
        }
    }
}
