//! Unpacks data of LZO1X, a fast compression that only repeats bytes.

use super::Bytes;
use crate::error::{Error, Result};
use crate::inflate::copy;

/// What a length has in the lowest bits of a byte. If these are 0, more bytes add to it.
pub(super) fn length(data: &mut Bytes, byte: usize, largest: usize) -> Result<usize> {
    if byte & largest > 0 {
        return Ok(byte & largest);
    }
    let mut length = largest;
    loop {
        match data.byte()? {
            0 => length += 255,
            last => return Ok(length + usize::from(last)),
        }
    }
}

/// Unpacks up to `most` bytes.
pub fn unpack(data: &[u8], most: usize) -> Result<Vec<u8>> {
    unpack_front(&mut Bytes(data), most)
}

/// The same with data that goes on after the end.
pub(super) fn unpack_front(data: &mut Bytes, most: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut byte = usize::from(data.byte()?);
    if byte > 17 {
        output.extend(data.take(byte - 17)?);
        byte = data.byte()?.into();
        if byte < 16 {
            return Err(Error::Invalid("the packed data"));
        }
    }
    // How many new bytes came right before this one. None means four or more.
    let mut new = Some(0);
    loop {
        let (distance, length) = match byte {
            64.. => {
                let far = usize::from(data.byte()?);
                (1 + (byte >> 2 & 7) + 8 * far, 1 + (byte >> 5))
            }
            16.. => {
                let (length, start) = match byte {
                    32.. => (length(data, byte, 31)?, 1),
                    _ => (length(data, byte, 7)?, 0x4000 + 0x800 * (byte & 8)),
                };
                // The lowest bits tell how many new bytes there are.
                let word = usize::from(data.small_word()?);
                let distance = start + (word >> 2);
                byte = word;
                if distance == 0x4000 && start == distance {
                    return Ok(output);
                }
                (distance, 2 + length)
            }
            _ if new == Some(0) => {
                let length = 3 + length(data, byte, 15)?;
                output.extend(data.take(length)?);
                if output.len() > most {
                    return Err(Error::Invalid("the packed data"));
                }
                byte = data.byte()?.into();
                new = None;
                continue;
            }
            _ => {
                let far = 4 * usize::from(data.byte()?);
                match new {
                    None => (0x801 + (byte >> 2) + far, 3),
                    Some(_) => (1 + (byte >> 2) + far, 2),
                }
            }
        };
        copy(&mut output, distance, length)?;
        let count = byte & 3;
        output.extend(data.take(count)?);
        if output.len() > most {
            return Err(Error::Invalid("the packed data"));
        }
        new = Some(count);
        byte = data.byte()?.into();
    }
}
