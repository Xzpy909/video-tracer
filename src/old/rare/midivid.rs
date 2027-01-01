//! MidiVid with vectors: blocks of 2x2 pixels, which come from a list of up to 512. Everything can
//! be compressed once more.

use super::*;
use crate::picture::ChromaFormat;

#[derive(Default)]
pub(crate) struct MidiVid;

/// Undoes the second compression, which repeats what came before.
fn expand(data: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Bytes(data);
    let mut all = Vec::with_capacity(4 * data.len());
    while bytes.0.len() >= 3 {
        let flags = bytes.small_word()?;
        for bit in 0..16 {
            if flags >> bit & 1 == 0 {
                match bytes.byte() {
                    Ok(byte) => all.push(byte),
                    Err(_) => break,
                }
                continue;
            }
            let Ok([high, low]) = bytes.array() else {
                break;
            };
            let distance = usize::from(high & 0xf0) << 4 | usize::from(low);
            let start = all.len().checked_sub(distance.max(1));
            let start = start.ok_or(Error::Invalid("a copy from before the start"))?;
            for at in start..start + usize::from(high & 15) + 3 {
                all.push(all[at]);
            }
        }
    }
    Ok(all)
}

/// Draws all blocks, or those that are not skipped.
fn draw(data: &[u8], picture: &mut Picture<u8>) -> Result<IsWhole> {
    let mut bytes = Bytes(data);
    let (width, height) = (picture.planes[0].width, picture.planes[0].height);
    let count = usize::from(bytes.small_word()?);
    let is_whole = bytes.small_word()? != 0;
    let (mut blocks, mut mask) = (width / 2 * (height / 2), &[][..]);
    // Each row of the mask has whole words.
    let stride = width.next_multiple_of(32) / 4;
    if !is_whole {
        blocks = u32::from_le_bytes(bytes.array()?) as usize + 7;
        mask = bytes.take(stride * (height / 4) / 8)?;
    }
    let vectors = bytes.take(12 * count)?.as_chunks::<12>().0;
    // The ninth bits of all numbers.
    let high = match count {
        257.. => bytes.take(blocks / 8)?,
        _ => &[],
    };
    let mut number = 0;
    for row in 0..height / 2 {
        let y = height - 2 - 2 * row;
        for x in 0..width / 2 {
            let at = row / 2 * stride + x / 2;
            if !is_whole && mask[at / 8] >> (at % 8) & 1 == 0 {
                continue;
            }
            let bit = high
                .get(number / 8)
                .map_or(0, |bits| bits >> (number % 8) & 1);
            number += 1;
            let vector = usize::from(bytes.byte()?) | usize::from(bit) << 8;
            let vector = vectors.get(vector);
            let vector = vector.ok_or(Error::Invalid("there is no such block"))?;
            for (index, plane) in picture.planes.iter_mut().enumerate() {
                let pixels = [0, 1, 2, 3].map(|pixel| vector[3 * pixel + index]);
                let rows = &mut plane.samples[y * width + 2 * x..];
                // The bottom row comes first here too.
                rows[width..][..2].copy_from_slice(&pixels[..2]);
                rows[..2].copy_from_slice(&pixels[2..]);
            }
        }
    }
    Ok(is_whole)
}

impl Change for MidiVid {
    fn start(&mut self, (width, height): (usize, usize)) -> Result<Picture<u8>> {
        if width % 4 != 0 || height % 4 != 0 {
            return Err(Error::Invalid("the size of the video"));
        }
        Picture::new(width, height, ChromaFormat::Yuv444, 3, 0)
    }

    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        _: (usize, usize),
    ) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        bytes.take(8)?;
        match bytes.array()? {
            [0, 0, 0, 0] => draw(&expand(bytes.0)?, picture),
            _ => draw(bytes.0, picture),
        }
    }
}
