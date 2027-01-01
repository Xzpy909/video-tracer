//! Intel Indeo 2, one of the first formats for video on PCs.
//!
//! Each code stands for two samples in a row, or for how much they differ from those above or
//! from the last picture.

#[cfg(test)]
mod random;
mod tables;

use std::sync::{Arc, LazyLock};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane};
use crate::vlc::Vlc;

use tables::*;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// The length of the header of a frame. Most of it is not known.
const HEADER: usize = 48;

static VLC: LazyLock<Vlc> = LazyLock::new(|| {
    let mut next = 0u32;
    Vlc::new(CODES.map(|(value, length)| {
        let code = next >> (32 - u32::from(length));
        next += 1 << (32 - u32::from(length));
        (code, length, value.into())
    }))
});

/// Decodes a plane. Without a picture before, the first row has the samples themselves, and
/// the others differ from the row above.
fn decode_plane(
    bits: &mut BitReader,
    plane: &mut Plane<u8>,
    samples: &[u8; 256],
    is_key: bool,
) -> Result<()> {
    let width = plane.width;
    for y in 0..plane.height {
        let (above, rest) = plane.samples.split_at_mut(y * width);
        let row = &mut rest[..width];
        let above = is_key.then(|| above.last_row(width)).flatten();
        let mut x = 0;
        while x < width {
            let code = usize::from(VLC.read(bits)?);
            if code >= 0x80 {
                let end = x + 2 * (code - 0x7f);
                if end > width && is_key {
                    return Err(Error::Invalid("a row is too long"));
                }
                let end = end.min(width);
                if let Some(above) = above {
                    row[x..end].copy_from_slice(&above[x..end]);
                } else if is_key {
                    row[x..end].fill(128);
                }
                x = end;
                continue;
            }
            let pair = [samples[2 * code], samples[2 * code + 1]];
            for (x, value) in (x..).zip(pair) {
                let change = i32::from(value) - 128;
                row[x] = match above {
                    Some(above) => (i32::from(above[x]) + change).clamp(0, 255) as u8,
                    None if is_key => value,
                    None => (i32::from(row[x]) + ((3 * change) >> 2)).clamp(0, 255) as u8,
                };
            }
            x += 2;
        }
        bits.check()?;
    }
    Ok(())
}

trait Rows {
    fn last_row(&self, width: usize) -> Option<&[u8]>;
}

impl Rows for [u8] {
    /// The last row, if there is any.
    fn last_row(&self, width: usize) -> Option<&[u8]> {
        self.len().checked_sub(width).map(|start| &self[start..])
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    /// The size in the container.
    size: Option<(usize, usize)>,
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.last = None;
    }

    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (width, height) = self.size.ok_or(Error::Missing("the size of the video"))?;
        if width % 8 != 0 {
            return Err(Error::Invalid("the width"));
        }
        let content = data.get(HEADER..).ok_or(Error::UnexpectedEnd)?;
        let is_key = data[18] != 0;
        let (luma, chroma) = (data[34] & 3, data[34] >> 2);
        if chroma > 3 {
            return Err(Error::Invalid("the number of a table"));
        }
        let mut picture = match (&self.last, is_key) {
            (Some(last), _) => Picture::clone(last),
            (None, true) => Picture::tight(width, height, ChromaFormat::Yuv410, 3, 128)?,
            (None, false) => return Err(Error::Missing("the picture before")),
        };
        // The first bit of each byte is the least significant one.
        let content: Vec<_> = content.iter().map(|byte| byte.reverse_bits()).collect();
        let mut bits = BitReader::new(&content);
        // Cr comes before Cb.
        let result = [(0, luma), (2, chroma), (1, chroma)]
            .into_iter()
            .try_for_each(|(index, table)| {
                let plane = &mut picture.planes[index];
                // Rows at the bottom that do not fill a whole one of these planes are not coded.
                let rows = plane.height;
                plane.height = height >> if index == 0 { 0 } else { 2 };
                let result = decode_plane(&mut bits, plane, &SAMPLES[usize::from(table)], is_key);
                let (width, coded) = (plane.width, plane.height);
                plane.height = rows;
                if (1..rows).contains(&coded) {
                    let last = (coded - 1) * width..coded * width;
                    plane.samples.copy_within(last, coded * width);
                }
                result
            });
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let picture = Arc::new(picture);
        self.last = Some(picture.clone());
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.is_damaged = false;
    }
}
