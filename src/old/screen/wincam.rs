//! WinCAM Motion Video, which stores rectangles that have changed.

use super::*;
use crate::inflate::{skip_header, unpack};

#[derive(Default)]
pub(crate) struct WinCam;

/// Takes a number that has as many bytes as the largest one needs.
fn take_number(data: &mut Bytes, largest: usize) -> Result<usize> {
    let count = match largest {
        ..0xff => 1,
        0xff..0xffff => 2,
        _ => 3,
    };
    let bytes = data.take(count)?.iter().rev();
    Ok(bytes.fold(0, |number, &byte| number << 8 | usize::from(byte)))
}

/// Unpacks as much as is there, up to some bytes.
fn inflate(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    unpack(skip_header(data)?, &mut output, most)?;
    Ok(output)
}

impl Record for WinCam {
    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        match bits {
            16 => Ok((Pixels::Bits16, 2)),
            24 | 32 => layout_with_alpha(bits),
            _ => Err(Error::Unsupported("this number of bits per pixel")),
        }
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let mut data = Bytes(data);
        let count = usize::from(data.small_word()?);
        if count == 0 {
            return Ok(false);
        }
        let unpacked;
        let places = match count > 5 {
            true => {
                let size = take_number(&mut data, 8 * count)?;
                unpacked = inflate(data.take(size)?, 8 * 65536)?;
                unpacked.get(..8 * count).ok_or(Error::UnexpectedEnd)?
            }
            false => data.take(8 * count)?,
        };
        let places = places
            .as_chunks()
            .0
            .iter()
            .map(|&[a, b, c, d, e, f, g, h]| {
                let [x, y, width, height] = [[a, b], [c, d], [e, f], [g, h]]
                    .map(|word| usize::from(u16::from_le_bytes(word)));
                ((x, y), (width, height))
            });
        let area: usize = places.clone().map(|(_, size)| size.0 * size.1).sum();
        let size = area * screen.layout.1;
        take_number(&mut data, size)?;
        if area > count * screen.width * screen.height {
            return Err(Error::Invalid("the size of the rectangles"));
        }
        let pixels = inflate(data.0, size)?;
        let mut pixels = Bytes(&pixels);
        for (place, size) in places.clone() {
            screen.draw(place, size, &mut pixels)?;
        }
        let whole = ((0, 0), (screen.width, screen.height));
        Ok(places.into_iter().any(|place| place == whole))
    }
}
