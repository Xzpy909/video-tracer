//! Lagarith, which keeps every sample as it was, and is for recording and editing.
//!
//! Every plane is stored on its own. A sample is expected to be like those next to it. Of the
//! differences, those that occur often take less space, and after a few zeros there is a
//! number that tells how many more there are.

mod coder;
#[cfg(test)]
mod random;

use std::sync::{Arc, Mutex};

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane};

use coder::Coder;

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// What the planes of a frame are, which also makes a difference for how samples are
/// predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// With the last row first.
    Rgb,
    Yuv422,
    Yuv420,
}

/// What is stored for a plane.
enum Contents<'a> {
    /// The same value everywhere.
    Same(u8),
    /// The differences without any compression.
    Plain(&'a [u8]),
    /// After this many zeros there is the number of further ones.
    Runs(&'a [u8], usize),
    /// The same in ranges. Without a number of zeros there are no runs.
    Coded(Box<Coder<'a>>, Option<usize>),
}

impl<'a> Contents<'a> {
    fn parse(data: &'a [u8], samples: usize) -> Result<Contents<'a>> {
        let (&kind, data) = data.split_first().ok_or(Error::UnexpectedEnd)?;
        Ok(match kind {
            0 => Contents::Coded(Box::new(Coder::new(data)?), None),
            1..=3 => {
                // How many numbers there are is only stored if runs made them fewer.
                let (size, rest) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
                let has_size = (u32::from_le_bytes(*size) as usize) < samples;
                let coder = Coder::new(if has_size { rest } else { data })?;
                Contents::Coded(Box::new(coder), Some(kind.into()))
            }
            4 => Contents::Plain(data.get(..samples).ok_or(Error::UnexpectedEnd)?),
            5..=7 => Contents::Runs(data, usize::from(kind) - 4),
            0xff => Contents::Same(*data.first().ok_or(Error::UnexpectedEnd)?),
            _ => return Err(Error::Invalid("how a plane is stored")),
        })
    }

    /// Fills a plane. `is_luma` also stands for all planes of RGB.
    fn decode(self, plane: &mut Plane<u8>, layout: Layout, is_luma: bool) -> Result<()> {
        let samples = &mut plane.samples[..];
        let result = match self {
            Contents::Same(value) => {
                samples.fill(value);
                return Ok(());
            }
            Contents::Plain(data) => {
                samples.copy_from_slice(data);
                Ok(())
            }
            Contents::Runs(data, zeros) => {
                let mut data = data.iter().copied();
                let next = || data.next().ok_or(Error::UnexpectedEnd);
                read_runs(samples, zeros, next).map(|_| ())
            }
            Contents::Coded(mut coder, Some(zeros)) => {
                read_runs(samples, zeros, || coder.next()).map(|_| ())
            }
            Contents::Coded(mut coder, None) => samples.iter_mut().try_for_each(|sample| {
                *sample = coder.next()?;
                Ok(())
            }),
        };
        add_prediction(samples, plane.width, layout, is_luma);
        if layout == Layout::Rgb {
            let mut rows = samples.chunks_exact_mut(plane.width);
            while let (Some(first), Some(last)) = (rows.next(), rows.next_back()) {
                first.swap_with_slice(last);
            }
        }
        result
    }
}

/// Reads samples, which have to be 0 before. After `zeros` of these in a row there is a number
/// that tells how many more follow. Returns how many of them are behind the end, which should
/// not happen.
fn read_runs(
    samples: &mut [u8],
    zeros: usize,
    mut next: impl FnMut() -> Result<u8>,
) -> Result<usize> {
    let mut count = 0;
    let mut at = 0;
    while at < samples.len() {
        samples[at] = next()?;
        count = if samples[at] == 0 { count + 1 } else { 0 };
        at += 1;
        if count == zeros {
            count = 0;
            // Numbers from 128 on stand for the odd ones, from the largest down.
            let number = usize::from(next()?);
            at += match number {
                0..128 => 2 * number,
                _ => 2 * (255 - number) + 1,
            };
        }
    }
    Ok(at - samples.len())
}

/// Turns differences into samples. What is to the left of a row is the last sample of the one
/// before.
fn add_prediction(samples: &mut [u8], width: usize, layout: Layout, is_luma: bool) {
    let two_rows = (2 * width).min(samples.len());
    let (first, second) = samples[..two_rows].split_at_mut(width);
    let mut left = 0u8;
    for (x, sample) in first.iter_mut().enumerate() {
        if x == 0 && layout == Layout::Yuv422 && is_luma {
            // The next one is not predicted from this one.
            continue;
        }
        left = left.wrapping_add(*sample);
        *sample = left;
    }
    // The second row starts with a few samples that are like the one to the left.
    let count = match (layout, is_luma) {
        (Layout::Rgb, _) => {
            if let Some(sample) = second.first_mut() {
                *sample = sample.wrapping_add(first[0]);
            }
            0
        }
        (Layout::Yuv422, true) => 4,
        (Layout::Yuv422, false) => 2,
        (Layout::Yuv420, _) => 1,
    };
    let mut left = first[width - 1];
    for sample in second.iter_mut().take(count) {
        left = left.wrapping_add(*sample);
        *sample = left;
    }
    // All others are like what is in the middle of the one to the left, the one above, and
    // the sum of both without the one between them. Only 4:2:2 cuts off the sum.
    let mask = match layout {
        Layout::Yuv422 => 0xff,
        _ => !0,
    };
    let start = width + count.clamp(1, width);
    if start >= samples.len() {
        return;
    }
    let mut left = i32::from(samples[start - 1]);
    let mut left_above = i32::from(samples[start - 1 - width]);
    for at in start..samples.len() {
        let above = i32::from(samples[at - width]);
        let sum = (left + above - left_above) & mask;
        let expected = left.max(above).min(left.min(above).max(sum));
        samples[at] = samples[at].wrapping_add(expected as u8);
        left = samples[at].into();
        left_above = above;
    }
}

pub(crate) struct Decoder {
    threads: usize,
    size: Option<(usize, usize)>,
    /// Whether the container says that there are 32 bits for a pixel.
    has_alpha: bool,
    /// The last frame, in case the next one is the same.
    last: Option<Frame>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
            has_alpha: false,
            last: None,
        }
    }

    /// Decodes a frame. The result tells whether all of it was there.
    fn decode_frame(
        &self,
        data: &[u8],
        (width, height): (usize, usize),
    ) -> Result<(Picture<u8>, Result<()>)> {
        let (&kind, rest) = data.split_first().ok_or(Error::UnexpectedEnd)?;
        // A single color.
        let values = |count| rest.get(..count).ok_or(Error::UnexpectedEnd);
        let color = match kind {
            5 => Some([values(1)?[0]; 4]),
            6 | 9 => {
                let values = values(if kind == 9 { 4 } else { 3 })?;
                let alpha = values.get(3).copied().unwrap_or(0xff);
                Some([values[1], values[0], values[2], alpha])
            }
            _ => None,
        };
        if let Some(color) = color {
            let planes = 3 + usize::from(kind == 9 || self.has_alpha);
            let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, planes, 0)?;
            for (plane, value) in picture.planes.iter_mut().zip(color) {
                plane.samples.fill(value);
            }
            return Ok((picture, Ok(())));
        }

        // The first plane comes right after the places of the others.
        let place = |index: usize| match data.get(4 * index + 1..4 * index + 5) {
            Some(bytes) => Ok(u32::from_le_bytes(bytes.try_into().unwrap()) as usize),
            None => Err(Error::UnexpectedEnd),
        };
        let (layout, chroma, places) = match kind {
            1 => return Err(Error::Unsupported("frames without compression")),
            2 | 4 => {
                // Blue, green and red.
                let places = vec![place(0)?, 9, place(1)?];
                (Layout::Rgb, ChromaFormat::Yuv444, places)
            }
            8 => {
                let places = vec![place(0)?, 13, place(1)?, place(2)?];
                (Layout::Rgb, ChromaFormat::Yuv444, places)
            }
            3 => {
                let places = vec![9, place(0)?, place(1)?];
                (Layout::Yuv422, ChromaFormat::Yuv422, places)
            }
            10 => {
                // Cr is before Cb.
                let places = vec![9, place(1)?, place(0)?];
                (Layout::Yuv420, ChromaFormat::Yuv420, places)
            }
            7 => return Err(Error::Unsupported("RGB from before version 1.1")),
            11 => return Err(Error::Unsupported("frames with a reduced size")),
            _ => return Err(Error::Invalid("the kind of frame")),
        };
        let mut picture = Picture::tight(width, height, chroma, places.len(), 0)?;
        let mut planes = Vec::new();
        for (index, (plane, place)) in picture.planes.iter_mut().zip(places).enumerate() {
            let data = data.get(place..).ok_or(Error::UnexpectedEnd)?;
            let contents = Contents::parse(data, plane.samples.len())?;
            planes.push((contents, plane, index == 0 || layout == Layout::Rgb));
        }
        let result = Mutex::new(Ok(()));
        parallel::for_each(self.threads, planes, |(contents, plane, is_luma)| {
            let read = contents.decode(plane, layout, is_luma);
            if read.is_err() {
                *result.lock().unwrap() = read;
            }
        });
        if layout == Layout::Rgb {
            // Blue and red are stored as the difference to green.
            let (green, others) = picture.planes.split_at_mut(1);
            for plane in others.iter_mut().take(2) {
                for (sample, green) in plane.samples.iter_mut().zip(&green[0].samples) {
                    *sample = sample.wrapping_add(*green);
                }
            }
        }
        Ok((picture, result.into_inner().unwrap()))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn set_bits_per_pixel(&mut self, bits: u16) {
        self.has_alpha = bits == 32;
    }

    /// There are no headers that are needed.
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            // Nothing has changed.
            let mut frame = self.last.clone().ok_or(Error::Missing("the last frame"))?;
            frame.info.timestamp = timestamp;
            frame.info.is_key = false;
            output.show(frame);
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let (picture, result) = self.decode_frame(data, size)?;
        let mut info = FrameInfo::new(size.0, size.1, timestamp);
        if picture.planes.len() == 4 {
            info.alpha_depth = 8;
        }
        if picture.chroma == ChromaFormat::Yuv444 {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(Arc::new(picture));
        let frame = Frame { samples, info };
        self.last = Some(frame.clone());
        output.show(frame);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeros_come_in_runs() {
        let read = |data: &[u8], zeros| {
            let mut samples = [0; 8];
            let mut data = data.iter().copied();
            let next = || data.next().ok_or(Error::UnexpectedEnd);
            read_runs(&mut samples, zeros, next).map(|rest| (samples, rest))
        };
        // Two more zeros, then none, and three.
        let expected = [7, 0, 0, 0, 0, 5, 0, 0];
        assert_eq!(read(&[7, 0, 0, 1, 5, 0, 0, 0], 2), Ok((expected, 0)));
        assert_eq!(read(&[7, 0, 254, 5, 0, 0, 0, 0], 1), Ok((expected, 0)));
        assert_eq!(read(&[7, 0, 254, 5, 0, 254], 1), Ok((expected, 2)));
        assert!(read(&[7, 0, 0, 1, 5], 2).is_err());
    }

    #[test]
    fn samples_come_from_their_neighbors() {
        let add = |layout, is_luma| {
            let mut samples = [2, 1, 5, 0, 1, 255, 1, 0, 9];
            add_prediction(&mut samples, 3, layout, is_luma);
            samples
        };
        assert_eq!(add(Layout::Rgb, true), [2, 3, 8, 2, 4, 7, 3, 4, 16]);
        assert_eq!(add(Layout::Yuv420, true), [2, 3, 8, 8, 9, 8, 9, 9, 17]);
        assert_eq!(add(Layout::Yuv422, false), [2, 3, 8, 8, 9, 8, 9, 9, 17]);
        assert_eq!(add(Layout::Yuv422, true), [2, 1, 6, 6, 7, 6, 7, 7, 15]);
    }

    /// A frame with planes that are stored without compression.
    fn plain_frame() -> Vec<u8> {
        let mut data = vec![4, 14, 0, 0, 0, 19, 0, 0, 0];
        for plane in [[1, 2, 0, 0], [3, 0, 0, 1], [0; 4]] {
            data.push(4);
            data.extend(plane);
        }
        data
    }

    #[test]
    fn empty_packets_repeat_a_frame() {
        let mut decoder = crate::Decoder::new(crate::Codec::Lagarith);
        let data = plain_frame();
        assert!(matches!(
            decoder.decode(&data, None),
            Err(Error::Missing(_))
        ));
        decoder.set_size(2, 2);
        assert!(matches!(decoder.decode(&[], None), Err(Error::Missing(_))));
        decoder.decode(&data, Some(1)).unwrap();
        decoder.decode(&[], Some(2)).unwrap();
        let frames = [0; 2].map(|_| decoder.next_frame().unwrap());
        // The last row is first, and green is the second plane in the file.
        let rows = |plane| frames[0].rows(plane).unwrap().collect::<Vec<_>>().concat();
        assert_eq!(rows(0), [3, 4, 3, 3]);
        assert_eq!(rows(1), [4, 7, 4, 6]);
        assert_eq!((rows(2), rows(0)), (rows(0), rows(2)));
        assert!(frames[1].rows(1).unwrap().eq(frames[0].rows(1).unwrap()));
        assert_eq!((frames[0].is_key(), frames[1].is_key()), (true, false));
        assert_eq!(frames[1].timestamp(), Some(2));
    }

    #[test]
    fn single_colors() {
        for (bits, planes) in [(24, 3), (32, 4)] {
            let mut decoder = crate::Decoder::new(crate::Codec::Lagarith);
            decoder.set_size(3, 1);
            decoder.set_bits_per_pixel(bits);
            decoder.decode(&[6, 10, 20, 30], None).unwrap();
            let frame = decoder.next_frame().unwrap();
            assert_eq!(frame.plane_count(), planes);
            let values = (0..planes).map(|plane| frame.rows(plane).unwrap().next().unwrap()[2]);
            assert_eq!(values.collect::<Vec<_>>(), [20, 10, 30, 255][..planes]);
        }
    }
}
