//! LEAD MCMP. It is JPEG with the usual codes, but without headers.

use super::*;
use crate::bits::BitReader;
use crate::idct;
use crate::mjpeg::{WEIGHTS, usual_codes, usual_first_codes};
use crate::picture::{ChromaFormat, Plane};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

struct Reader<'a> {
    bits: BitReader<'a>,
    /// For the first coefficient and the others, each for luma and for chroma.
    codes: [[Vlc; 2]; 2],
    weights: [[i32; 64]; 2],
    /// The first coefficient of the last block in each plane.
    last: [i32; 3],
}

impl Reader<'_> {
    fn number(&mut self, size: u32) -> i32 {
        if size == 0 {
            return 0;
        }
        let value = self.bits.take(size) as i32;
        // A zero in front stands for a negative number.
        match value >> (size - 1) {
            0 => value - (1 << size) + 1,
            _ => value,
        }
    }

    /// Reads a block and puts it into a plane. `weights` tells which ones to use.
    fn block(
        &mut self,
        plane: &mut Plane<u8>,
        index: usize,
        weights: usize,
        at: [usize; 2],
        stride: usize,
    ) -> Result<()> {
        let kind = index.min(1);
        let size = self.codes[0][kind].read(&mut self.bits)?;
        self.last[index] += self.number(size.into());
        let weights = self.weights[weights];
        let mut block = [0; 64];
        block[0] = (1024 + self.last[index] * weights[0]) as i16;
        let mut place = 1;
        while place < 64 {
            let code = self.codes[1][kind].read(&mut self.bits)?;
            if code == 0 {
                break;
            }
            place += usize::from(code >> 4);
            let size = u32::from(code & 15);
            let to = *ZIGZAG
                .get(place)
                .ok_or(Error::Invalid("too many coefficients"))?;
            if size > 0 {
                block[usize::from(to)] = (self.number(size) * weights[place]) as i16;
            }
            place += 1;
        }
        self.bits.check()?;
        idct::simple(&mut block);
        let [x, y] = at;
        idct::put(&block, &mut plane.samples[y * plane.width + x..], stride);
        Ok(())
    }

    /// Reads all blocks.
    fn picture(
        &mut self,
        picture: &mut Picture<u8>,
        kind: u16,
        (width, height): (usize, usize),
    ) -> Result<()> {
        let fields = if matches!(kind, 0x1006 | 0x2006) {
            2
        } else {
            1
        };
        // Both sides of a macroblock, and the blocks in it that are luma.
        let (side, luma) = match kind {
            0x2000 | 0x2006 => (8, 1),
            0x1000 | 0x1006 => (16, 4),
            _ => (16, 2),
        };
        // The rows of blocks here have half the rows of a macroblock.
        let is_flat = kind == 0;
        let (rows, columns) = match is_flat {
            true => (height / 8, width / 16),
            false => (height.div_ceil(side) / fields, width.div_ceil(side)),
        };
        for field in 0..fields {
            for row in 0..rows {
                for column in 0..columns {
                    for number in 0..luma + 2 {
                        let index = (number + 1usize).saturating_sub(luma);
                        let plane = &mut picture.planes[index];
                        let step = if index == 0 { side } else { 8 };
                        let (mut x, mut y) = (step * column, step * row);
                        if index == 0 {
                            x += 8 * (number % 2);
                            y += 8 * (number / 2);
                        }
                        let weights = match side {
                            8 => index.min(1),
                            _ => usize::from(number >= 4),
                        };
                        let mut stride = fields * plane.width;
                        if is_flat {
                            y /= 2;
                        } else if luma == 2 && index == 0 {
                            stride *= 2;
                        }
                        self.block(plane, index, weights, [x, field + y * fields], stride)?;
                    }
                }
            }
        }
        if luma == 2 && !is_flat {
            let luma = &mut picture.planes[0];
            for rows in luma.samples.chunks_exact_mut(2 * luma.width) {
                let (from, to) = rows.split_at_mut(luma.width);
                to.copy_from_slice(from);
            }
        }
        Ok(())
    }
}

pub(super) fn decode(
    data: &[u8],
    (width, height): (usize, usize),
) -> Result<(Picture<u8>, Result<()>)> {
    let (header, data) = data.split_first_chunk::<8>().ok_or(Error::UnexpectedEnd)?;
    let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let kind = word(4);
    let (side, chroma) = match kind {
        0 | 6 | 0x8000 | 0x1000 | 0x1006 => (16, ChromaFormat::Yuv420),
        0x2000 | 0x2006 => (8, ChromaFormat::Yuv444),
        _ => return Err(Error::Unsupported("this kind of picture")),
    };
    // With fields, both have whole blocks. What is missing of the picture is black.
    let size = [width, height].map(|size| size.next_multiple_of(2 * side));
    let mut picture = Picture::new(size[0], size[1], chroma, 3, 0)?;
    let scale = i32::from(word(6));
    let weights = WEIGHTS.map(|weights| {
        std::array::from_fn(|at| {
            let weight = weights[usize::from(ZIGZAG[at])];
            (scale * weight / 50).clamp(2, 32767)
        })
    });
    // As in JPEG, a zero follows each byte of 255.
    let mut clean = Vec::with_capacity(data.len());
    let mut bytes = data.iter().map(|byte| byte ^ 0x80).peekable();
    while let Some(byte) = bytes.next() {
        clean.push(byte);
        if byte == 255 {
            bytes.next_if_eq(&0);
        }
    }
    let mut reader = Reader {
        bits: BitReader::new(&clean),
        codes: [
            [
                Vlc::new(usual_first_codes(false)?),
                Vlc::new(usual_first_codes(true)?),
            ],
            [Vlc::new(usual_codes(false)?), Vlc::new(usual_codes(true)?)],
        ],
        weights,
        last: [0; 3],
    };
    let result = reader.picture(&mut picture, kind, (width, height));
    Ok((picture, result))
}
