//! Webcams with the chip CPiA. Rows have samples and the numbers of those that stay as they were.

use std::sync::Arc;

use super::show;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// Comes after each row.
const END_OF_ROW: u8 = 0xfd;

#[derive(Default)]
pub(crate) struct Cpia {
    size: Option<(usize, usize)>,
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

/// Changes the picture. If it is compressed, an odd number tells how many samples are skipped.
fn read(
    mut data: &[u8],
    picture: &mut Picture<u8>,
    height: usize,
    is_compressed: bool,
) -> Result<()> {
    let [luma, cb, cr] = &mut picture.planes[..] else {
        unreachable!("there are three planes");
    };
    let (width, chroma_width) = (luma.width, cb.width);
    let skip = |value: u8| (is_compressed && value & 1 == 1).then_some(usize::from(value >> 1));
    for (y, luma) in luma
        .samples
        .chunks_exact_mut(width)
        .take(height)
        .enumerate()
    {
        let (size, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let size = u16::from_le_bytes(*size).into();
        let (row, rest) = rest.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        data = rest;
        let Some((&END_OF_ROW, mut row)) = row.split_last() else {
            return Err(Error::Invalid("the end of a row"));
        };
        let mut x = 0;
        if y % 2 == 1 {
            // This one has only luma.
            for &value in row {
                if let Some(count) = skip(value) {
                    x += count;
                    continue;
                }
                if let Some(sample) = luma.get_mut(x) {
                    *sample = value;
                }
                x += 1;
            }
            continue;
        }
        let chroma = y / 2 * chroma_width;
        // Skipping an odd number leaves luma and the others apart.
        let mut chroma_x = 0;
        while row.len() > 3 {
            if let Some(count) = skip(row[0]) {
                x += count;
                chroma_x += count / 2;
                row = &row[1..];
                continue;
            }
            let (values, rest) = row.split_at(4);
            row = rest;
            for (sample, value) in [(x, values[0]), (x + 1, values[2])] {
                if let Some(sample) = luma.get_mut(sample) {
                    *sample = value;
                }
            }
            x += 2;
            if chroma_x < chroma_width {
                cb.samples[chroma + chroma_x] = values[1];
                cr.samples[chroma + chroma_x] = values[3];
            }
            chroma_x += 1;
        }
    }
    Ok(())
}

impl Format for Cpia {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let (header, data) = data.split_at_checked(64).ok_or(Error::UnexpectedEnd)?;
        if header[..2] != [0x19, 0x68] || [17, 18, 28, 29].iter().any(|&at| header[at] > 1) {
            return Err(Error::Invalid("the header of a picture"));
        }
        if [17, 18, 29].iter().any(|&at| header[at] != 0) {
            return Err(Error::Unsupported(
                "CPiA with 4:2:2 or with a smaller picture",
            ));
        }
        let is_key = header[28] == 0;
        let mut picture = match self.last.take() {
            Some(last) => last,
            None => Arc::new(Picture::tight(size.0, size.1, ChromaFormat::Yuv420, 3, 0)?),
        };
        let result = read(data, Arc::make_mut(&mut picture), size.1, !is_key);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        self.last = Some(picture.clone());
        show(picture, size, timestamp, (is_key, self.is_damaged), output);
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.is_damaged = false;
    }
}
