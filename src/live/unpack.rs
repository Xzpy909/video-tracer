//! Fast ways to pack data, which only repeat bytes.

use super::Numbers;
use crate::error::{Error, Result};
use crate::inflate::copy;

const TOO_MUCH: Error = Error::Invalid("there is too much packed data");

/// How many bytes some data of [`snappy`] has.
pub fn snappy_size(data: &mut Numbers) -> Result<usize> {
    let mut size = 0;
    for shift in (0..32).step_by(7) {
        let byte = data.byte()?;
        size |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(size);
        }
    }
    Err(Error::Invalid("the size of packed data"))
}

/// Unpacks data of Snappy, and adds up to `most` bytes to the output.
pub fn snappy(data: &[u8], most: usize, output: &mut Vec<u8>) -> Result<()> {
    let mut data = Numbers(data);
    let size = snappy_size(&mut data)?;
    if size > most {
        return Err(TOO_MUCH);
    }
    // Only what was unpacked here can be repeated.
    let mut own = Vec::with_capacity(size);
    let result = loop {
        if own.len() > size {
            own.truncate(size);
            break Err(TOO_MUCH);
        }
        if data.0.is_empty() {
            break Ok(());
        }
        if let Err(error) = snappy_step(&mut data, size, &mut own) {
            break Err(error);
        }
    };
    let is_short = own.len() < size;
    own.resize(size, 0);
    output.append(&mut own);
    result.and(if is_short {
        Err(Error::UnexpectedEnd)
    } else {
        Ok(())
    })
}

fn snappy_step(data: &mut Numbers, size: usize, own: &mut Vec<u8>) -> Result<()> {
    let byte = data.byte()?;
    let value = usize::from(byte >> 2);
    let (distance, length) = match byte & 3 {
        0 => {
            let length = match value {
                0..60 => value,
                _ => {
                    let bytes = data.take(value - 59)?.iter().rev();
                    bytes.fold(0, |sum, &byte| sum << 8 | usize::from(byte))
                }
            };
            own.extend(data.take(length + 1)?);
            return Ok(());
        }
        1 => (
            usize::from(data.byte()?) | (value & 0x38) << 5,
            4 + (value & 7),
        ),
        2 => (data.word()?.into(), 1 + value),
        _ => (data.long()? as usize, 1 + value),
    };
    if length > size - own.len().min(size) {
        return Err(TOO_MUCH);
    }
    if distance == 0 {
        return Err(Error::Invalid("the packed data"));
    }
    copy(own, distance, length)
}

/// Unpacks data of LibLZF until there are `size` bytes. What is missing stays 0.
pub fn lzf(data: &[u8], size: usize) -> (Vec<u8>, Result<()>) {
    let mut output = Vec::new();
    let mut data = Numbers(data);
    let result = loop {
        if output.len() >= size {
            break Ok(());
        }
        if let Err(error) = lzf_step(&mut data, &mut output) {
            break Err(error);
        }
    };
    output.resize(size, 0);
    (output, result)
}

fn lzf_step(data: &mut Numbers, output: &mut Vec<u8>) -> Result<()> {
    let byte = usize::from(data.byte()?);
    if byte < 32 {
        output.extend(data.take(byte + 1)?);
        return Ok(());
    }
    let mut length = 2 + (byte >> 5);
    if length == 9 {
        length += usize::from(data.byte()?);
    }
    let distance = 1 + ((byte & 0x1f) << 8 | usize::from(data.byte()?));
    copy(output, distance, length)
}

/// The same for a block of LZ4.
pub fn lz4(data: &[u8], size: usize) -> (Vec<u8>, Result<()>) {
    let mut output = Vec::new();
    let mut data = Numbers(data);
    let result = loop {
        if output.len() >= size {
            break Ok(());
        }
        if let Err(error) = lz4_step(&mut data, size, &mut output) {
            break Err(error);
        }
    };
    output.resize(size, 0);
    (output, result)
}

fn lz4_step(data: &mut Numbers, size: usize, output: &mut Vec<u8>) -> Result<()> {
    let byte = usize::from(data.byte()?);
    let length = |data: &mut Numbers, mut length| {
        if length == 15 {
            loop {
                let more = data.byte()?;
                length += usize::from(more);
                if more != 255 {
                    break;
                }
            }
        }
        Ok::<usize, Error>(length)
    };
    let new = length(data, byte >> 4)?;
    output.extend(data.take(new)?);
    // The data ends without anything to repeat.
    if output.len() >= size {
        return Ok(());
    }
    let distance = data.word()?.into();
    let length = 4 + length(data, byte & 15)?;
    if distance == 0 {
        return Err(Error::Invalid("the packed data"));
    }
    copy(output, distance, length.min(size - output.len()))
}
