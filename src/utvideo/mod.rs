//! Ut Video, which keeps every sample as it was, and is for recording and editing.
//!
//! Every plane is divided into slices. A sample is expected to be like those next to it, and
//! the difference has a code that is shorter the more often it occurs. One group of
//! variants, which is faster, stores groups of eight differences with as many bits as the
//! largest of them needs.

#[cfg(test)]
mod random;
mod slices;

use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

use slices::{Codes, Prediction};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// How the differences are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Storage {
    /// With codes for samples of 8 bits.
    Codes,
    /// The same for 10 bits.
    LongCodes,
    /// In groups of eight.
    Groups,
}

/// What the four characters of the format say.
#[derive(Debug, Clone, Copy)]
struct Kind {
    storage: Storage,
    chroma: ChromaFormat,
    has_alpha: bool,
    /// As in ITU-T H.273. 0 stands for red, green and blue.
    matrix: u8,
}

impl Kind {
    fn new(fourcc: [u8; 4]) -> Result<Kind> {
        let unknown = Error::Unsupported("this variant of Ut Video");
        let [b'U', storage, colors, detail] = fourcc.map(|c| c.to_ascii_uppercase()) else {
            return Err(unknown);
        };
        let storage = match storage {
            b'L' => Storage::Codes,
            b'Q' => Storage::LongCodes,
            b'M' => Storage::Groups,
            _ => return Err(unknown),
        };
        let chroma = match (colors, detail) {
            (b'R', b'G' | b'A') | (_, b'4') => ChromaFormat::Yuv444,
            (_, b'2') => ChromaFormat::Yuv422,
            (_, b'0') => ChromaFormat::Yuv420,
            _ => return Err(unknown),
        };
        Ok(Kind {
            storage,
            chroma,
            has_alpha: detail == b'A',
            matrix: match colors {
                b'R' => 0,
                // The variants with 10 bits do not tell.
                b'Y' if storage == Storage::LongCodes => 2,
                b'Y' => 5,
                b'H' => 1,
                _ => return Err(unknown),
            },
        })
    }

    fn planes(&self) -> usize {
        3 + usize::from(self.has_alpha)
    }
}

/// What the headers say.
#[derive(Debug, Clone, Copy)]
struct Setup {
    kind: Kind,
    /// Frames have their own number for 10 bits.
    slices: usize,
    interlaced: bool,
}

impl Setup {
    fn new(kind: Kind, config: &[u8]) -> Result<Setup> {
        let (slices, interlaced) = match (kind.storage, config) {
            (Storage::LongCodes, _) => (1, false),
            (_, []) => return Err(Error::Missing("the headers")),
            (Storage::Codes, config) if config.len() >= 16 => {
                (usize::from(config[15]) + 1, config[13] & 8 > 0)
            }
            (Storage::Groups, config) if config.len() >= 16 => {
                if config[8] != 2 {
                    return Err(Error::Unsupported("this kind of compression"));
                }
                (usize::from(config[9]) + 1, false)
            }
            _ => return Err(Error::Invalid("the header is too short")),
        };
        Ok(Setup {
            kind,
            slices,
            interlaced,
        })
    }

    /// The rows of each slice of a plane.
    fn rows(&self, plane: usize, height: usize, slices: usize) -> Vec<Range<usize>> {
        // Two rows of luma have the same chroma, and stay together.
        let has_pairs = self.kind.chroma == ChromaFormat::Yuv420 && plane == 0;
        let mut step = if has_pairs { 2 } else { 1 };
        if self.kind.storage == Storage::LongCodes {
            step = 1;
        } else if self.interlaced {
            step *= 2;
        }
        let end = |slice: usize| height * slice / slices / step * step;
        (0..slices)
            .map(|slice| end(slice)..end(slice + 1))
            .collect()
    }
}

/// A slice of a plane, ready to be decoded.
struct Slice<'a, S> {
    samples: &'a mut [S],
    width: usize,
    data: SliceData<'a>,
}

enum SliceData<'a> {
    Codes {
        codes: Arc<Codes>,
        data: &'a [u8],
    },
    Groups {
        /// Three bits for each group.
        sizes: &'a [u8],
        data: &'a [u8],
    },
}

/// Takes bytes from the front of some data.
fn split<'a>(data: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (first, rest) = data.split_at_checked(count).ok_or(Error::UnexpectedEnd)?;
    *data = rest;
    Ok(first)
}

fn take_number(data: &mut &[u8]) -> Result<usize> {
    let bytes = split(data, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}

/// Finds the data of all slices of each plane, and how samples are predicted.
fn find_slices<'a>(
    setup: &Setup,
    mut data: &'a [u8],
) -> Result<(Prediction, Vec<Vec<SliceData<'a>>>)> {
    let planes = setup.kind.planes();
    let mut slices = setup.slices;
    if setup.kind.storage == Storage::Groups {
        if split(&mut data, 4)?[0] != 1 {
            return Err(Error::Invalid("the kind of frame"));
        }
        let size = take_number(&mut data)?;
        let mut contents = split(&mut data, size)?;
        let sizes = take_number(&mut data)?;
        let numbers = (0..2 * planes * slices).map(|_| take_number(&mut data));
        let numbers = numbers.collect::<Result<Vec<_>>>()?;
        let place = size.checked_sub(sizes);
        let place = place.ok_or(Error::Invalid("the size of the frame"))?;
        let mut groups = split(&mut contents, place)?;
        let mut sizes = contents;
        let (group_sizes, size_sizes) = numbers.split_at(planes * slices);
        let mut all = Vec::with_capacity(planes * slices);
        for (&group, &size) in group_sizes.iter().zip(size_sizes) {
            all.push(SliceData::Groups {
                sizes: split(&mut sizes, size)?,
                data: split(&mut groups, group)?,
            });
        }
        let mut all = all.into_iter();
        let planes = (0..planes).map(|_| all.by_ref().take(slices).collect());
        return Ok((Prediction::Gradient, planes.collect()));
    }

    let has_long_codes = setup.kind.storage == Storage::LongCodes;
    let mut info = 0;
    if has_long_codes {
        info = take_number(&mut data)?;
        slices = (info >> 16 & 0xff) + 1;
    }
    let mut all = Vec::with_capacity(planes);
    for _ in 0..planes {
        // The lengths of the codes are before or after the data.
        let mut lengths: &[u8] = &[];
        if !has_long_codes {
            lengths = split(&mut data, 256)?;
        }
        let ends = (0..slices).map(|_| take_number(&mut data));
        let ends = ends.collect::<Result<Vec<_>>>()?;
        let contents = split(&mut data, ends[slices - 1])?;
        if has_long_codes {
            lengths = split(&mut data, 1024)?;
        }
        let codes = Arc::new(Codes::new(lengths)?);
        let mut start = 0;
        let mut plane = Vec::with_capacity(slices);
        for end in ends {
            let data = contents.get(start..end);
            plane.push(SliceData::Codes {
                codes: codes.clone(),
                data: data.ok_or(Error::Invalid("the size of a slice"))?,
            });
            start = end;
        }
        all.push(plane);
    }
    if !has_long_codes {
        info = take_number(&mut data)?;
    }
    let prediction = match info >> 8 & 3 {
        0 => Prediction::None,
        1 => Prediction::Left,
        2 => Prediction::Gradient,
        _ => Prediction::Median,
    };
    if has_long_codes && matches!(prediction, Prediction::Gradient | Prediction::Median) {
        return Err(Error::Unsupported("this kind of prediction with 10 bits"));
    }
    Ok((prediction, all))
}

pub(crate) struct Decoder {
    threads: usize,
    fourcc: Option<[u8; 4]>,
    size: Option<(usize, usize)>,
    config: Vec<u8>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            fourcc: None,
            size: None,
            config: Vec::new(),
        }
    }

    /// Decodes a frame. The result tells whether all of it was there.
    fn decode_frame<S: Sample + Default + Send>(
        &self,
        setup: &Setup,
        data: &[u8],
        (width, height): (usize, usize),
    ) -> Result<(Picture<S>, Result<()>)> {
        let kind = setup.kind;
        let (prediction, all) = find_slices(setup, data)?;
        let mut picture = Picture::new(width, height, kind.chroma, kind.planes(), S::default())?;
        let mut slices = Vec::new();
        for (index, (plane, data)) in picture.planes.iter_mut().zip(all).enumerate() {
            let mut rest = &mut plane.samples[..];
            for (rows, data) in setup.rows(index, plane.height, data.len()).iter().zip(data) {
                let (samples, others) = rest.split_at_mut(rows.len() * plane.width);
                rest = others;
                // Slices of small pictures can be empty.
                if !samples.is_empty() {
                    slices.push(Slice {
                        samples,
                        width: plane.width,
                        data,
                    });
                }
            }
        }
        let result = Mutex::new(Ok(()));
        parallel::for_each(self.threads, slices, |slice| {
            let read = match slice.data {
                SliceData::Codes { codes, data } => codes.read_slice(data, slice.samples),
                SliceData::Groups { sizes, data } => {
                    slices::read_groups(sizes, data, slice.samples, slice.width)
                }
            };
            // Two rows of interlaced video count as one.
            let width = slice.width << u32::from(setup.interlaced);
            prediction.add(slice.samples, width);
            if read.is_err() {
                *result.lock().unwrap() = read;
            }
        });
        if kind.matrix == 0 {
            // Blue and red are stored as the difference to green.
            let [green, others @ ..] = &mut picture.planes[..] else {
                return Err(Error::Invalid("the number of planes"));
            };
            for plane in others.iter_mut().take(2) {
                for (sample, green) in plane.samples.iter_mut().zip(&green.samples) {
                    *sample = slices::sum(*sample, *green);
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

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.fourcc = Some(fourcc);
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.config = config.to_vec();
        match self.fourcc {
            Some(fourcc) => Setup::new(Kind::new(fourcc)?, config).map(|_| ()),
            // This may still follow.
            None => Ok(()),
        }
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let fourcc = self.fourcc.ok_or(Error::Missing("the variant"))?;
        let setup = Setup::new(Kind::new(fourcc)?, &self.config)?;
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let (width, height) = size;
        check_size(width, height)?;
        let kind = setup.kind;
        let (x, y) = kind.chroma.shifts(1);
        if width % (1 << x) > 0 || height % (1 << y << u32::from(setup.interlaced)) > 0 {
            return Err(Error::Unsupported("this size with this kind of samples"));
        }

        let mut info = FrameInfo::new(width, height, timestamp);
        let (samples, result) = match kind.storage {
            Storage::LongCodes => {
                info.bit_depth = 10;
                let (picture, result) = self.decode_frame::<u16>(&setup, data, size)?;
                (Samples::Words(Arc::new(picture)), result)
            }
            _ => {
                let (picture, result) = self.decode_frame::<u8>(&setup, data, size)?;
                (Samples::Bytes(Arc::new(picture)), result)
            }
        };
        if kind.has_alpha {
            info.alpha_depth = info.bit_depth;
        }
        info.color = Color {
            matrix: kind.matrix,
            full_range: Some(kind.matrix == 0),
            ..Color::default()
        };
        // Which field comes first is not known.
        info.interlaced = setup.interlaced.then_some(FieldOrder::TopFirst);
        info.is_key = true;
        info.is_damaged = result.is_err();
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
