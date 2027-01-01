//! The formats of Rsupport (RSCC) and innoHeim (ISCC), which store rectangles that have changed.

use super::*;
use crate::inflate::inflate;

#[derive(Default)]
pub(crate) struct Rsupport {
    is_innoheim: bool,
    /// Whether the pixels have no value for how opaque they are. Only innoHeim uses this.
    is_opaque: bool,
}

impl Record for Rsupport {
    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.is_innoheim = &fourcc == b"ISCC";
    }

    fn configure(&mut self, config: &[u8]) {
        self.is_opaque = matches!(config, [flags, _, _, _] if flags & 2 == 0);
    }

    /// There can be no rectangles at all.
    fn has_picture(&self, data: &[u8]) -> bool {
        !data.starts_with(&[0, 0])
    }

    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        match (self.is_innoheim, self.is_opaque) {
            (true, true) => Ok((Pixels::Rgb, 3)),
            (true, false) => Ok((Pixels::Argb, 4)),
            _ => usual_layout(bits),
        }
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let mut data = Bytes(data);
        let count = usize::from(data.small_word()?);
        let size = 8 * count;
        // Many of them can be packed.
        let packed = match count {
            ..6 => size,
            6..32 => data.byte()?.into(),
            _ => data.small_word()?.into(),
        };
        let places = data.take(packed)?;
        let unpacked;
        let places = match packed == size {
            true => places,
            false => {
                unpacked = inflate(places, size)?;
                &unpacked
            }
        };
        if places.len() < size {
            return Err(Error::UnexpectedEnd);
        }
        let places = places.as_chunks().0.iter();
        let places = places.map(|&[a, b, c, d, e, f, g, h]| {
            let [x, width, y, height] =
                [[a, b], [c, d], [e, f], [g, h]].map(|word| usize::from(u16::from_le_bytes(word)));
            ((x, y), (width, height))
        });
        let area: usize = places.clone().map(|(_, size)| size.0 * size.1).sum();
        let size = area * screen.layout.1;
        let number = match size {
            ..0x100 => data.byte()?.into(),
            0x100..0x1_0000 => data.small_word()?.into(),
            0x1_0000..0x100_0000 => {
                let [a, b, c] = data.array()?;
                u32::from_le_bytes([a, b, c, 0])
            }
            _ => u32::from_le_bytes(data.array()?),
        };
        let pixels = data.take(number as usize)?;
        let unpacked;
        let mut pixels = Bytes(match number as usize == size {
            true => pixels,
            false => {
                unpacked = inflate(pixels, screen.bytes.len())?;
                &unpacked
            }
        });
        for (place, size) in places {
            screen.draw(place, size, &mut pixels)?;
        }
        Ok(size == screen.bytes.len())
    }
}
