//! Xan of Wing Commander IV (`Xxan`), which has luma with 6 bits and chroma with 5.

use std::sync::Arc;

use super::super::Bytes;
use super::xan::unpack;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// Luma with 6 bits.
    luma: Vec<u8>,
    picture: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

/// Reads `size` bytes with Huffman codes.
fn read_codes(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let &[count, end, ref rest @ ..] = data else {
        return Err(Error::UnexpectedEnd);
    };
    let nodes = rest.as_chunks::<2>().0.get(..count.into());
    let nodes = nodes.ok_or(Error::UnexpectedEnd)?;
    let data = &rest[2 * nodes.len()..];
    let mut bits = data
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1));
    let (end, root) = (usize::from(end), usize::from(end) + nodes.len());
    let mut out = Vec::with_capacity(size);
    let mut node = root;
    loop {
        // Numbers above the end are nodes.
        let pair = (node - end).checked_sub(1).and_then(|at| nodes.get(at));
        let bit = bits.next().ok_or(Error::UnexpectedEnd)?;
        let value = pair.ok_or(Error::Invalid("a code"))?[usize::from(bit)];
        node = value.into();
        if node == end {
            break;
        }
        if node < end {
            if out.len() == size {
                break;
            }
            out.push(value);
            node = root;
        }
    }
    match out.len() == size {
        true => Ok(out),
        false => Err(Error::Invalid("the number of codes")),
    }
}

/// Changes the chroma of the picture. 0 stands for a place where it stays.
fn read_chroma(data: &[u8], picture: &mut Picture<u8>, height: usize) -> Result<()> {
    let mut bytes = Bytes(data);
    let is_fine = bytes.small_word()? != 0;
    let count = bytes.small_word()?;
    let colors = bytes.take(2 * usize::from(count))?.as_chunks::<2>().0;
    let [_, blue, red] = &mut picture.planes[..] else {
        unreachable!("there are three planes");
    };
    let (width, rows) = (blue.width, blue.height);
    let numbers = unpack(&mut bytes, 2 * width * height)?;
    let mut numbers = numbers.into_iter();
    // Each number is for one sample, or for four.
    let unit = if is_fine { 1 } else { 2 };
    let whole = height / (2 * unit);
    for y in 0..whole {
        for x in (0..width).step_by(unit) {
            // What is not there stays as it is, and FFmpeg does not look at the last row then.
            let Some(number) = numbers.next() else {
                return Ok(());
            };
            let Some(number) = usize::from(number).checked_sub(1) else {
                continue;
            };
            let color = colors.get(number).ok_or(Error::Invalid("a color"))?;
            let color = u16::from_le_bytes(*color);
            for (plane, shift) in [(&mut *blue, 3), (&mut *red, 8)] {
                let value = (color >> shift) as u8 & 0xf8;
                for row in unit * y..unit * (y + 1) {
                    let samples = &mut plane.samples[row * plane.width..][..width];
                    let end = width.min(x + unit);
                    samples[x..end].fill(value | value >> 5);
                }
            }
        }
    }
    // The rows at the bottom that are left repeat those above them.
    let left = rows - unit * whole;
    for plane in [blue, red] {
        let from = (unit * whole - left) * width;
        plane
            .samples
            .copy_within(from..from + left * width, unit * whole * width);
    }
    Ok(())
}

impl Decoder {
    /// Returns whether all of the picture is new.
    fn read(&mut self, data: &[u8], picture: &mut Picture<u8>) -> Result<bool> {
        let (width, height) = (picture.planes[0].width, picture.planes[0].height);
        let mut bytes = Bytes(data);
        let mut word = || -> Result<usize> { Ok(u32::from_le_bytes(bytes.array()?) as usize) };
        let kind = word()?;
        let chroma = word()?;
        if kind > 1 {
            return Err(Error::Invalid("the kind of a picture"));
        }
        let corrections = word()?;
        if chroma != 0 {
            let data = data.get(chroma.saturating_add(4)..);
            read_chroma(data.ok_or(Error::UnexpectedEnd)?, picture, height)?;
        }
        let codes = data.get(if kind == 0 { 12 } else { 16 }..);
        let codes = read_codes(codes.ok_or(Error::UnexpectedEnd)?, width * height / 2)?;
        // There are codes for every second sample. Those in between are the average.
        let mut codes = codes.into_iter();
        let mut add = || codes.next().unwrap_or(0);
        if kind == 0 {
            // 5 bits for now.
            let mut above = vec![0u8; width];
            for (y, row) in self.luma.chunks_exact_mut(width).enumerate() {
                let mut last = above[0] >> 1;
                last = last.wrapping_add(add());
                if y > 0 {
                    last &= 31;
                }
                row[0] = last << 1;
                for x in (1..width - 1).step_by(2) {
                    let before = if y == 0 { last } else { above[x + 1] >> 1 };
                    let now = before.wrapping_add(add()) & 31;
                    row[x] = last.wrapping_add(now);
                    row[x + 1] = now << 1;
                    last = now;
                }
                row[width - 1] = last << 1;
                above.copy_from_slice(row);
            }
            if (1..data.len()).contains(&corrections) {
                let data = data.get(8 + corrections..).unwrap_or(&[]);
                let added = unpack(&mut Bytes(data), width * height / 2)?;
                // FFmpeg never changes the last sample.
                let places = self.luma[..width * height - 2]
                    .iter_mut()
                    .skip(1)
                    .step_by(2);
                for (sample, add) in places.zip(added) {
                    *sample = sample.wrapping_add(add << 1) & 63;
                }
            }
        } else {
            for row in self.luma.chunks_exact_mut(width) {
                let mut last = row[0].wrapping_add(add() << 1) & 63;
                row[0] = last;
                for x in (1..width - 1).step_by(2) {
                    let now = row[x + 1].wrapping_add(add() << 1) & 63;
                    row[x] = (last + now) >> 1;
                    row[x + 1] = now;
                    last = now;
                }
                row[width - 1] = last;
            }
        }
        for (sample, &luma) in picture.planes[0].samples.iter_mut().zip(&self.luma) {
            *sample = luma << 2 | luma >> 3;
        }
        Ok(kind == 0 && chroma != 0)
    }
}

impl Format for Decoder {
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
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        check_size(width, height)?;
        if width % 2 != 0 || height < 8 {
            return Err(Error::Invalid("the size of the picture"));
        }
        let mut picture = match self.picture.take() {
            Some(picture) => picture,
            None => {
                self.luma = vec![0; width * height];
                let empty = Picture::tight(width, height, ChromaFormat::Yuv420, 3, 0)?;
                Arc::new(empty)
            }
        };
        let result = self.read(data, Arc::make_mut(&mut picture));
        self.picture = Some(Arc::clone(&picture));
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !info.is_key;
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.picture = None;
        self.is_damaged = false;
    }
}
