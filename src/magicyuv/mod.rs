//! MagicYUV, which keeps every sample as it was, and is for recording and editing.
//!
//! Every plane is divided into slices. A sample is expected to be like those next to it, and
//! the difference has a code that is shorter the more often it occurs.

#[cfg(test)]
mod random;

use std::sync::{Arc, Mutex};

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::huffyuv::codes::Codes;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// What kind of samples a number in the header stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kind {
    bit_depth: u8,
    chroma: ChromaFormat,
    has_alpha: bool,
    is_rgb: bool,
}

impl Kind {
    fn new(number: u8) -> Result<Kind> {
        use ChromaFormat::*;
        let (bit_depth, chroma, has_alpha, is_rgb) = match number {
            0x65 => (8, Yuv444, false, true),
            0x66 => (8, Yuv444, true, true),
            0x67 => (8, Yuv444, false, false),
            0x68 => (8, Yuv422, false, false),
            0x69 => (8, Yuv420, false, false),
            0x6a => (8, Yuv444, true, false),
            0x6b => (8, Gray, false, false),
            0x6c => (10, Yuv422, false, false),
            0x6d => (10, Yuv444, false, true),
            0x6e => (10, Yuv444, true, true),
            0x6f => (12, Yuv444, false, true),
            0x70 => (12, Yuv444, true, true),
            0x71 => (14, Yuv444, false, true),
            0x72 => (14, Yuv444, true, true),
            0x73 => (10, Gray, false, false),
            0x76 => (10, Yuv444, false, false),
            0x7b => (10, Yuv420, false, false),
            _ => return Err(Error::Unsupported("this variant of MagicYUV")),
        };
        Ok(Kind {
            bit_depth,
            chroma,
            has_alpha,
            is_rgb,
        })
    }

    fn planes(&self) -> usize {
        match self.chroma {
            ChromaFormat::Gray => 1,
            _ => 3 + usize::from(self.has_alpha),
        }
    }
}

/// What the header of a frame says.
#[derive(Debug)]
struct Header<'a> {
    kind: Kind,
    matrix: u8,
    is_full_range: bool,
    interlaced: bool,
    width: usize,
    height: usize,
    /// In rows of luma. The last slice can have fewer.
    slice_height: usize,
    /// The data of the slices of each plane.
    slices: Vec<Vec<&'a [u8]>>,
    /// The codes of each plane.
    codes: Vec<Codes>,
}

/// Where the places of the slices start.
const OFFSETS: usize = 36;

impl<'a> Header<'a> {
    fn parse(data: &'a [u8]) -> Result<Header<'a>> {
        let number = |at: usize| match data.get(at..at + 4) {
            Some(bytes) => Ok(u32::from_le_bytes(bytes.try_into().unwrap()) as usize),
            None => Err(Error::UnexpectedEnd),
        };
        if !data.starts_with(b"MAGY") {
            return Err(Error::Invalid("the start of the frame"));
        }
        let head = data.get(..OFFSETS).ok_or(Error::UnexpectedEnd)?;
        if head[8] != 7 {
            return Err(Error::Unsupported("this version of MagicYUV"));
        }
        let kind = Kind::new(head[9])?;
        let flags = head[12];
        let (width, height) = (number(16)?, number(20)?);
        check_size(width, height)?;
        if number(24)? != width {
            return Err(Error::Unsupported("slices next to each other"));
        }
        let slice_height = number(28)?;
        let (_, y_shift) = kind.chroma.shifts(1);
        if slice_height == 0 || slice_height % (1 << y_shift) > 0 {
            return Err(Error::Invalid("the height of slices"));
        }

        // Places count from the end of the header, as it gives its own size.
        let base = number(4)?;
        let contents = data.get(base..).ok_or(Error::UnexpectedEnd)?;
        let count = height.div_ceil(slice_height);
        let planes = kind.planes();
        let mut at = OFFSETS;
        let mut first = 0;
        let mut slices = Vec::with_capacity(planes);
        for plane in 0..planes {
            let places = (0..count).map(|slice| number(at + 4 * slice));
            let places = places.collect::<Result<Vec<_>>>()?;
            at += 4 * count;
            if plane == 0 {
                first = places[0];
            }
            // The last one of a plane does not say where it ends.
            let ends = places[1..].iter().copied().chain([contents.len()]);
            let slice = |(&start, end)| contents.get(start..end);
            let plane: Option<Vec<_>> = places.iter().zip(ends).map(slice).collect();
            slices.push(plane.ok_or(Error::Invalid("the place of a slice"))?);
        }
        if usize::from(*data.get(at).ok_or(Error::UnexpectedEnd)?) != planes {
            return Err(Error::Invalid("the number of planes"));
        }
        // After that there is a byte for each slice, and the lengths of the codes fill the
        // space up to the first slice.
        let lengths = data.get(at + 1 + count * planes..base + first);
        let lengths = lengths.ok_or(Error::Invalid("the place of a slice"))?;
        Ok(Header {
            kind,
            matrix: match (kind.is_rgb, head[11]) {
                (true, _) => 0,
                (_, 1) => 5,
                (_, 2) => 1,
                _ => 2,
            },
            is_full_range: kind.is_rgb || flags & 4 > 0,
            interlaced: flags & 2 > 0,
            width,
            height,
            slice_height,
            slices,
            codes: read_codes(lengths, planes, 1 << kind.bit_depth)?,
        })
    }
}

/// Reads the codes of all planes, each for this many values.
fn read_codes(data: &[u8], planes: usize, values: usize) -> Result<Vec<Codes>> {
    let wrong = Error::Invalid("the lengths of codes");
    let mut bytes = data.iter().copied();
    let mut next = || bytes.next().ok_or(Error::UnexpectedEnd);
    let mut all = Vec::with_capacity(planes);
    for _ in 0..planes {
        let mut lengths = Vec::with_capacity(values);
        while lengths.len() < values {
            let byte = next()?;
            let length = byte & 0x7f;
            // With the highest bit, several values in a row have codes of this length.
            let run = match byte & 0x80 {
                0 => 1,
                _ => 1 + usize::from(next()?),
            };
            if !(1..=32).contains(&length) || lengths.len() + run > values {
                return Err(wrong);
            }
            lengths.resize(lengths.len() + run, length);
        }
        all.push(Codes::from_lengths(&lengths)?);
    }
    Ok(all)
}

/// What a sample is expected to be like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prediction {
    /// The sample to the left.
    Left,
    /// The sum of the one to the left and the one above, without the one between them.
    Gradient,
    /// What is in the middle of the left one, the one above, and the sum of `Gradient`.
    Median,
}

impl Prediction {
    /// Turns the differences of a slice into samples. `distance` tells how many rows further
    /// up the row above is.
    fn add<S: Sample>(self, samples: &mut [S], width: usize, distance: usize, bit_depth: u8) {
        let mask = (1 << bit_depth) - 1;
        // The sum for the median is only cut off if there are 8 bits.
        let sum_mask = if bit_depth == 8 { 0xff } else { !0 };
        let (first, _) = samples.split_at_mut((distance * width).min(samples.len()));
        for row in first.chunks_exact_mut(width) {
            add_left(row, 0, mask);
        }
        for start in (distance * width..samples.len()).step_by(width) {
            let (above, row) = samples.split_at_mut(start);
            let above = &above[start - distance * width..][..width];
            let row = &mut row[..width];
            if self == Prediction::Left {
                add_left(row, above[0].to_word().into(), mask);
                continue;
            }
            // The first sample is like the one above.
            let mut left_above = i32::from(above[0].to_word());
            let mut left = left_above;
            for (sample, above) in row.iter_mut().zip(above) {
                let above = i32::from(above.to_word());
                let sum = left + above - left_above;
                let expected = match self {
                    Prediction::Median => {
                        let sum = sum & sum_mask;
                        left.max(above).min(left.min(above).max(sum))
                    }
                    _ => sum,
                };
                left = (expected + i32::from(sample.to_word())) & mask;
                left_above = above;
                *sample = S::from_word(left as u16);
            }
        }
    }
}

fn add_left<S: Sample>(row: &mut [S], mut left: i32, mask: i32) {
    for sample in row {
        left = (left + i32::from(sample.to_word())) & mask;
        *sample = S::from_word(left as u16);
    }
}

/// A slice of a plane, ready to be decoded.
struct Slice<'a, S> {
    samples: &'a mut [S],
    width: usize,
    codes: &'a Codes,
    data: &'a [u8],
}

impl<S: Sample> Slice<'_, S> {
    fn decode(self, header: &Header) -> Result<()> {
        let &[flags, prediction, ref data @ ..] = self.data else {
            return Err(Error::UnexpectedEnd);
        };
        let prediction = match prediction {
            1 => Prediction::Left,
            2 => Prediction::Gradient,
            3 => Prediction::Median,
            _ => return Err(Error::Unsupported("this kind of prediction")),
        };
        let bit_depth = header.kind.bit_depth;
        let mut bits = BitReader::new(data);
        // Codes do not make everything smaller.
        if flags & 1 > 0 {
            for sample in self.samples.iter_mut() {
                *sample = S::from_word(bits.take(bit_depth.into()) as u16);
            }
        } else {
            for sample in self.samples.iter_mut() {
                *sample = S::from_word(self.codes.read(&mut bits));
            }
        }
        // The fields of interlaced video are predicted on their own.
        let distance = 1 + usize::from(header.interlaced);
        prediction.add(self.samples, self.width, distance, bit_depth);
        bits.check()
    }
}

pub(crate) struct Decoder {
    threads: usize,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder { threads }
    }

    /// Decodes a frame. The result tells whether all of it was there.
    fn decode_frame<S: Sample + Default + Send>(
        &self,
        header: &Header,
    ) -> Result<(Picture<S>, Result<()>)> {
        let kind = header.kind;
        let (width, height) = (header.width, header.height);
        let mut picture = Picture::tight(width, height, kind.chroma, kind.planes(), S::default())?;
        let mut slices = Vec::new();
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let (_, y_shift) = kind.chroma.shifts(index);
            let size = (header.slice_height >> y_shift).min(plane.height) * plane.width;
            let samples = plane.samples.chunks_mut(size);
            for (samples, &data) in samples.zip(&header.slices[index]) {
                slices.push(Slice {
                    samples,
                    width: plane.width,
                    codes: &header.codes[index],
                    data,
                });
            }
        }
        let result = Mutex::new(Ok(()));
        parallel::for_each(self.threads, slices, |slice| {
            let read = slice.decode(header);
            if read.is_err() {
                *result.lock().unwrap() = read;
            }
        });
        if kind.is_rgb {
            // Blue and red are stored as the difference to green, which comes between them.
            picture.planes.swap(0, 1);
            let mask = (1 << kind.bit_depth) - 1;
            let (green, others) = picture.planes.split_at_mut(1);
            for plane in others.iter_mut().take(2) {
                for (sample, green) in plane.samples.iter_mut().zip(&green[0].samples) {
                    let sum = sample.to_word().wrapping_add(green.to_word());
                    *sample = S::from_word(sum & mask);
                }
            }
        }
        Ok((picture, result.into_inner().unwrap()))
    }
}

impl Format for Decoder {
    /// Every frame has all that is needed.
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let header = Header::parse(data)?;
        let kind = header.kind;
        let (samples, result) = if kind.bit_depth == 8 {
            let (picture, result) = self.decode_frame::<u8>(&header)?;
            (Samples::Bytes(Arc::new(picture)), result)
        } else {
            let (picture, result) = self.decode_frame::<u16>(&header)?;
            (Samples::Words(Arc::new(picture)), result)
        };
        let mut info = FrameInfo::new(header.width, header.height, timestamp);
        info.bit_depth = kind.bit_depth;
        if kind.has_alpha {
            info.alpha_depth = kind.bit_depth;
        }
        info.color = Color {
            matrix: header.matrix,
            full_range: Some(header.is_full_range),
            ..Color::default()
        };
        // Which field comes first is not known.
        info.interlaced = header.interlaced.then_some(FieldOrder::TopFirst);
        info.is_key = true;
        info.is_damaged = result.is_err();
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_come_from_their_neighbors() {
        let differences = [2u8, 1, 5, 0, 1, 255, 1, 0, 9];
        let add = |prediction: Prediction, distance| {
            let mut samples = differences;
            prediction.add(&mut samples, 3, distance, 8);
            samples
        };
        assert_eq!(add(Prediction::Left, 1), [2, 3, 8, 2, 3, 2, 3, 3, 12]);
        assert_eq!(add(Prediction::Left, 2), [2, 3, 8, 0, 1, 0, 3, 3, 12]);
        assert_eq!(add(Prediction::Gradient, 1), [2, 3, 8, 2, 4, 8, 3, 5, 18]);
        assert_eq!(add(Prediction::Median, 1), [2, 3, 8, 2, 4, 7, 3, 4, 16]);
    }

    #[test]
    fn lengths_can_be_repeated() {
        // A run of two, one more, and nothing for the last value.
        assert!(read_codes(&[0x82, 1, 2], 1, 4).is_err());
        // All four have two bits.
        assert!(read_codes(&[0x82, 3], 1, 4).is_ok());
        assert!(read_codes(&[0x82, 4], 1, 4).is_err());
        assert!(read_codes(&[1, 2, 0x83, 1], 1, 4).is_ok());
        assert!(read_codes(&[1, 2, 0x83], 1, 4).is_err());
        assert!(read_codes(&[0, 2, 2, 1], 1, 4).is_err());
    }
}
