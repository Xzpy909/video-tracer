//! FM Screen Capture. Each picture has large blocks with what has changed, in groups of four
//! bytes, and they are packed in one of two ways.

use super::*;
use crate::inflate::copy;

const BLOCK_WIDTH: usize = 84;
const BLOCK_HEIGHT: usize = 112;

#[derive(Default)]
pub(crate) struct Fm {
    /// The bytes of the picture from the bottom, with a multiple of four in each row.
    bytes: Vec<u8>,
}

/// Unpacks LZO1A, which has bytes, and repeats others.
pub(super) fn unpack(data: &mut Bytes, output: &mut Vec<u8>, most: usize) -> Result<()> {
    loop {
        let mut code = usize::from(data.byte()?);
        if code < 0x20 {
            let count = match code {
                0 => match usize::from(data.byte()?) {
                    0xf8 => 280,
                    long @ 0xf9.. => 256 << (long - 0xf8),
                    count => count + 32,
                },
                count => count,
            };
            output.extend(data.take(count)?);
            if output.len() > most {
                return Err(Error::Invalid("the packed data"));
            }
            if count >= 280 {
                continue;
            }
            // Small codes have another meaning now: three bytes that repeat, and a new one.
            loop {
                code = data.byte()?.into();
                if code >= 0x20 {
                    break;
                }
                copy(output, 1 + code + 32 * usize::from(data.byte()?), 3)?;
                output.push(data.byte()?);
            }
        }
        if code >= 0x40 {
            let far = 32 * usize::from(data.byte()?);
            copy(output, 1 + (code & 31) + far, 1 + (code >> 5))?;
        } else {
            let length = lzo::length(data, code, 31)?;
            let distance = usize::from(data.small_word()?);
            if distance == 0 {
                return Ok(());
            }
            if output.len() + length > most {
                return Err(Error::Invalid("the packed data"));
            }
            copy(output, distance, 3 + length)?;
        }
        if output.len() > most {
            return Err(Error::Invalid("the packed data"));
        }
    }
}

/// Unpacks up to `most` bytes in one of the two ways.
fn unpack_any(kind: u16, data: &mut Bytes, most: usize) -> Result<Vec<u8>> {
    match kind {
        1 => {
            let mut output = Vec::new();
            unpack(data, &mut output, most)?;
            Ok(output)
        }
        2 => lzo::unpack_front(data, most),
        _ => Err(Error::Unsupported("this way to pack the data")),
    }
}

/// Splits a side into blocks. A short rest goes to the last one.
pub(super) fn split(side: usize, block: usize, short: usize) -> Vec<Range<usize>> {
    let mut starts: Vec<usize> = (0..side).step_by(block).collect();
    if (1..short).contains(&(side % block)) && starts.len() > 1 {
        starts.pop();
    }
    let ends = starts[1..].iter().copied().chain([side]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| start..end)
        .collect()
}

impl Record for Fm {
    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        match bits {
            8 => Err(Error::Unsupported("this number of bits per pixel")),
            _ => layout_with_alpha(bits),
        }
    }

    fn reset(&mut self) {
        self.bytes.clear();
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let stride = screen.stride().next_multiple_of(4);
        let size = stride * screen.height;
        self.bytes.resize(size, 0);
        let mut data = Bytes(data);
        data.take(2)?;
        let is_key = data.word()? != 0;
        if is_key {
            let kind = data.small_word()?;
            data.take(2)?;
            let unpacked = unpack_any(kind, &mut data, size)?;
            if unpacked.len() < size {
                return Err(Error::UnexpectedEnd);
            }
            self.bytes = unpacked;
        } else {
            let count = data.small_word()?;
            let kind = data.small_word()?;
            let columns = split(stride / 4, BLOCK_WIDTH, 37);
            let rows = split(screen.height, BLOCK_HEIGHT, 49);
            for _ in 0..count {
                let number = usize::from(data.small_word()?);
                data.take(2)?;
                let rows = rows.get(number / columns.len());
                let rows = rows.ok_or(Error::Invalid("the number of a block"))?;
                let column = &columns[number % columns.len()];
                let wide = 4 * column.len();
                let changes = unpack_any(kind, &mut data, wide * rows.len())?;
                if changes.len() < wide * rows.len() {
                    return Err(Error::UnexpectedEnd);
                }
                for (y, changes) in rows.clone().zip(changes.chunks_exact(wide)) {
                    let bytes = self.bytes[y * stride + 4 * column.start..].iter_mut();
                    bytes
                        .zip(changes)
                        .for_each(|(byte, change)| *byte ^= change);
                }
            }
        }
        let width = screen.stride();
        let rows = screen.bytes.chunks_exact_mut(width).rev();
        for (row, bytes) in rows.zip(self.bytes.chunks_exact(stride)) {
            row.copy_from_slice(&bytes[..width]);
        }
        Ok(is_key)
    }
}
