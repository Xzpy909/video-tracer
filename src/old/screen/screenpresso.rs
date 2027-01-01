//! Screenpresso, which packs what to add to each byte with zlib.

use super::*;
use crate::inflate::inflate;

#[derive(Default)]
pub(crate) struct Screenpresso;

impl Record for Screenpresso {
    fn layout(&self, _: u16, data: &[u8]) -> Result<Layout> {
        let &[_, flags, ..] = data else {
            return Err(Error::UnexpectedEnd);
        };
        match flags >> 2 & 3 {
            0 => Err(Error::Invalid("the number of bits per pixel")),
            bytes => usual_layout(8 * (u16::from(bytes) + 1)),
        }
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let is_key = data[0] & 1 == 1;
        let (width, stride) = (screen.stride(), screen.stride().next_multiple_of(4));
        let unpacked = inflate(&data[2..], stride * screen.height)?;
        if unpacked.len() < stride * screen.height {
            return Err(Error::UnexpectedEnd);
        }
        let rows = screen.bytes.chunks_exact_mut(width).rev();
        for (row, changes) in rows.zip(unpacked.chunks_exact(stride)) {
            match is_key {
                true => row.copy_from_slice(&changes[..width]),
                false => (row.iter_mut().zip(changes))
                    .for_each(|(byte, change)| *byte = byte.wrapping_add(*change)),
            }
        }
        Ok(is_key)
    }
}
