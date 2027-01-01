//! CamStudio, which records the screen. Each picture is packed as a whole, and has what to add
//! to the bytes of the last one. It starts at the bottom left.

use super::{Canvas, Pixels, lzo};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::inflate;
use crate::output::Output;
use crate::picture::check_size;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    bits: Option<u16>,
    /// What was unpacked last. Packets can leave out the end, which then stays the same.
    unpacked: Vec<u8>,
    /// The bytes of the last picture.
    picture: Option<Vec<u8>>,
    is_damaged: bool,
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.bits = Some(bits);
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let bits = self.bits.ok_or(Error::Missing("the bits per pixel"))?;
        let kind = match bits {
            16 => Pixels::Bits15,
            24 | 32 => Pixels::Rgb,
            _ => return Err(Error::Unsupported("this number of bits per pixel")),
        };
        // Some tools repeat a picture with an empty packet.
        let Some((&[flags, _], packed)) = data.split_first_chunk() else {
            return match data {
                [] => Ok(()),
                _ => Err(Error::UnexpectedEnd),
            };
        };
        let is_key = flags & 1 == 1;
        if !is_key && self.picture.is_none() {
            return Err(Error::Missing("a key frame"));
        }
        let pixel = usize::from(bits / 8);
        let stride = (size.0 * pixel).next_multiple_of(4);
        let whole = stride * size.1;
        // Some versions take the width as a multiple of four pixels, and pack too little.
        let short = size.0 / 4 * 4 * pixel * size.1;
        let unpacked = match flags >> 1 & 7 {
            0 => lzo::unpack(packed, whole),
            1 => inflate(packed, whole),
            _ => Err(Error::Invalid("the compression")),
        };
        let unpacked = unpacked.and_then(|unpacked| match unpacked.len() {
            size if size == whole || size == short => Ok(unpacked),
            _ => Err(Error::Invalid("the size of the picture")),
        });
        let unpacked = unpacked.inspect_err(|_| self.is_damaged = true)?;
        self.unpacked.resize(whole, 0);
        self.unpacked[..unpacked.len()].copy_from_slice(&unpacked);
        match &mut self.picture {
            Some(picture) if !is_key => {
                let pairs = picture.iter_mut().zip(&self.unpacked);
                pairs.for_each(|(byte, more)| *byte = byte.wrapping_add(*more));
            }
            picture => *picture = Some(self.unpacked.clone()),
        }
        self.is_damaged &= !is_key;

        let mut canvas = Canvas::new(size.0, size.1);
        let rows = self.picture.iter().flat_map(|all| all.chunks_exact(stride));
        for (row, y) in rows.zip((0..size.1).rev()) {
            for (place, bytes) in canvas.row(y).iter_mut().zip(row.chunks_exact(pixel)) {
                *place = match *bytes {
                    [low, high] => u16::from_le_bytes([low, high]).into(),
                    _ => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]),
                };
            }
        }
        let flags = (is_key, self.is_damaged);
        canvas.show(size, kind, &[[0; 3]; 256], timestamp, flags, output)
    }

    fn reset(&mut self) {
        self.unpacked.clear();
        self.picture = None;
        self.is_damaged = false;
    }
}
