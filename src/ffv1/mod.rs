//! FFV1 (RFC 9043), which keeps every sample as it was. Archives and many who edit video
//! use it. The RFC leaves version 2 out, which was an experiment, so that follows FFmpeg.
//!
//! A frame consists of slices that do not depend on each other. Each one has learned from
//! the same slice in earlier frames how its samples usually differ from what is expected.

mod header;
#[cfg(test)]
mod random;
pub(crate) mod range;
mod slice;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples as FrameSamples, reduce};
use crate::output::Output;
use crate::parallel;
use crate::picture::{Picture, Sample, check_size};

use header::{Coding, Header};
use range::{EVEN, RangeCoder, States, Transitions};
use slice::{Memory, Samples};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

type Range = std::ops::Range<usize>;

/// What a slice says about itself.
#[derive(Clone)]
struct SliceHeader {
    /// The left and right end, and the top and the bottom, in units of slices.
    columns: [usize; 2],
    rows: [usize; 2],
    /// The tables for luma, chroma, and how opaque samples are.
    tables: Vec<usize>,
    interlaced: Option<FieldOrder>,
    pixel_aspect: Option<(u32, u32)>,
}

impl SliceHeader {
    /// Reads what version 3 has at the start of each slice.
    fn read(header: &Header, coder: &mut RangeCoder) -> Result<SliceHeader> {
        let mut states = [EVEN; 32];
        let mut own = SliceHeader::read_place(header, coder, &mut states)?;
        own.interlaced = match coder.unsigned(&mut states) {
            1 => Some(FieldOrder::TopFirst),
            2 => Some(FieldOrder::BottomFirst),
            _ => None,
        };
        let aspect = (coder.unsigned(&mut states), coder.unsigned(&mut states));
        own.pixel_aspect = (aspect.0 > 0 && aspect.1 > 0).then(|| reduce(aspect.0, aspect.1));
        if coder.is_past_end() {
            return Err(Error::UnexpectedEnd);
        }
        Ok(own)
    }

    /// Reads what version 2 has at the start of a key frame, for all slices until the next
    /// one.
    fn read_all(header: &Header, coder: &mut RangeCoder) -> Result<Vec<SliceHeader>> {
        let mut states = [EVEN; 32];
        let count = coder.unsigned(&mut states) as usize;
        if !(1..=header.slices()).contains(&count) {
            return Err(Error::Invalid("the number of slices"));
        }
        let slices = (0..count).map(|_| SliceHeader::read_place(header, coder, &mut states));
        let slices = slices.collect::<Result<_>>()?;
        if coder.is_past_end() {
            return Err(Error::UnexpectedEnd);
        }
        Ok(slices)
    }

    fn read_place(
        header: &Header,
        coder: &mut RangeCoder,
        states: &mut States,
    ) -> Result<SliceHeader> {
        let mut numbers = [0; 4];
        for number in &mut numbers {
            *number = coder.unsigned(states) as usize;
        }
        let [x, y, width, height] = numbers;
        let columns = [x, x.saturating_add(width).saturating_add(1)];
        let rows = [y, y.saturating_add(height).saturating_add(1)];
        if columns[1] > header.columns || rows[1] > header.rows {
            return Err(Error::Invalid("the place of a slice"));
        }
        let mut tables = Vec::new();
        for _ in 0..header.table_count() {
            let table = coder.unsigned(states) as usize;
            if table >= header.contexts.len() {
                return Err(Error::Invalid("the table of a slice"));
            }
            tables.push(table);
        }
        Ok(SliceHeader {
            columns,
            rows,
            tables,
            interlaced: None,
            pixel_aspect: None,
        })
    }

    /// The only slice of versions 0 and 1.
    fn whole() -> SliceHeader {
        SliceHeader {
            columns: [0, 1],
            rows: [0, 1],
            tables: vec![0; 3],
            interlaced: None,
            pixel_aspect: None,
        }
    }

    /// The samples from left to right and from top to bottom.
    fn place(&self, header: &Header, (width, height): (usize, usize)) -> (Range, Range) {
        let [left, right] = self.columns.map(|column| width * column / header.columns);
        let [top, bottom] = self.rows.map(|row| height * row / header.rows);
        (left..right, top..bottom)
    }

    fn size(&self) -> usize {
        (self.columns[1] - self.columns[0]) * (self.rows[1] - self.rows[0])
    }
}

/// What stays from one frame to the next for a slice.
struct SliceState {
    tables: Vec<usize>,
    memory: Memory,
}

/// A slice that is being decoded.
struct Slice<'a> {
    data: &'a [u8],
    coder: RangeCoder<'a>,
    is_first: bool,
    header: Option<SliceHeader>,
    state: &'a mut Option<SliceState>,
    planes: Vec<Samples>,
    result: Result<()>,
}

impl<'a> Slice<'a> {
    fn read_header(&mut self, header: &Header) -> Result<()> {
        if header.has_checksums && header::checksum(self.data) != 0 {
            return Err(Error::Invalid("the checksum of a slice"));
        }
        self.header = Some(SliceHeader::read(header, &mut self.coder)?);
        Ok(())
    }

    /// Decodes the samples for a frame of this size.
    fn decode(&mut self, header: &'a Header, size: (usize, usize)) -> Result<()> {
        let Some(own) = &self.header else {
            return Ok(());
        };
        let state = self.state.as_mut();
        let state = state.ok_or(Error::Missing("the last key frame of a slice"))?;
        if state.tables != own.tables {
            return Err(Error::Invalid("a slice changes its tables"));
        }
        let (x, y) = own.place(header, size);
        let gray = 1 << (header.bit_depth - 1);
        for plane in 0..header.plane_count() {
            let (x_shift, y_shift) = header.chroma.shifts(plane);
            let width = (x.end - x.start).div_ceil(1 << x_shift);
            let height = (y.end - y.start).div_ceil(1 << y_shift);
            self.planes.push(Samples {
                width,
                height,
                samples: vec![gray; width * height],
            });
        }
        // Other slices of version 2 have only samples.
        let has_start = self.is_first || header.version > 2;
        let coder = self.coder.clone();
        let memory = &mut state.memory;
        slice::decode(
            header,
            &state.tables,
            coder,
            has_start,
            self.data,
            memory,
            &mut self.planes,
        )
    }
}

pub(crate) struct Decoder {
    threads: usize,
    size: Option<(usize, usize)>,
    /// The header from the container.
    config: Option<Arc<Header>>,
    /// That of the last key frame.
    header: Option<Arc<Header>>,
    /// Those of its slices, unless they have their own in each frame.
    slice_headers: Vec<SliceHeader>,
    /// Nothing, for slices that wait for a key frame after damage.
    slices: Vec<Option<SliceState>>,
    /// The last frame, for what is lost in the next one.
    last: Option<FrameSamples>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
            config: None,
            header: None,
            slice_headers: Vec::new(),
            slices: Vec::new(),
            last: None,
        }
    }

    fn decode_frame(&mut self, data: &[u8], timestamp: Option<i64>) -> Result<(Frame, Result<()>)> {
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let (width, height) = size;
        check_size(width, height)?;
        let default = Transitions::default();
        let mut coder = RangeCoder::new(data, &default);
        let is_key = coder.bit(&mut { EVEN });
        if is_key {
            self.slices.clear();
            let header = match &self.config {
                Some(config) => config.clone(),
                None => Arc::new(Header::from_frame(&mut coder)?),
            };
            if header.columns > width || header.rows > height {
                return Err(Error::Invalid("there are more slices than samples"));
            }
            self.slice_headers = match header.version {
                0 | 1 => vec![SliceHeader::whole()],
                2 => SliceHeader::read_all(&header, &mut coder)?,
                _ => Vec::new(),
            };
            self.slices.resize_with(header.slices(), || None);
            self.header = Some(header);
        }
        if self.slices.is_empty() {
            return Err(Error::Missing("the last key frame"));
        }
        let header = self
            .header
            .clone()
            .ok_or(Error::Missing("the last key frame"))?;
        let header = &*header;
        let has_own_headers = header.version > 2;
        // Even a picture with only one color needs about this much.
        let least = match header.coding {
            Coding::Golomb => height / 8,
            Coding::Range(_) => width * height / 1024,
        };
        if data.len() < least {
            return Err(Error::UnexpectedEnd);
        }

        let parts = match has_own_headers {
            true => split(data, header.has_checksums)?,
            false => split_after_first(data, self.slice_headers.len())?,
        };
        if parts.len() > self.slices.len() {
            return Err(Error::Invalid("the number of slices"));
        }
        let transitions = match &header.coding {
            Coding::Range(transitions) => transitions,
            Coding::Golomb => &default,
        };
        let mut slices = Vec::with_capacity(parts.len());
        for (index, (data, state)) in parts.into_iter().zip(&mut self.slices).enumerate() {
            // The first slice comes right after what is there for the whole frame.
            let mut own_coder = match index {
                0 => coder.clone(),
                _ => RangeCoder::new(data, &default),
            };
            own_coder.shorten(data.len());
            own_coder.transitions = transitions;
            slices.push(Slice {
                data,
                coder: own_coder,
                is_first: index == 0,
                header: self.slice_headers.get(index).cloned(),
                state,
                planes: Vec::new(),
                result: Ok(()),
            });
        }
        if has_own_headers {
            parallel::for_each(self.threads, slices.iter_mut().collect(), |slice| {
                slice.result = slice.read_header(header);
            });
        }
        let mut left = header.slices();
        for slice in &mut slices {
            let size = slice.header.as_ref().map_or(0, SliceHeader::size);
            match left.checked_sub(size) {
                Some(rest) => left = rest,
                // Damaged slices can claim to be much larger than they are.
                None => {
                    slice.header = None;
                    slice.result = Err(Error::Invalid("slices overlap"));
                }
            }
            if let (true, Some(own)) = (is_key, &slice.header) {
                *slice.state = Some(SliceState {
                    tables: own.tables.clone(),
                    memory: Memory::new(header, &own.tables),
                });
            }
        }
        parallel::for_each(self.threads, slices.iter_mut().collect(), |slice| {
            if slice.result.is_ok() {
                slice.result = slice.decode(header, size);
            }
            if slice.result.is_err() {
                *slice.state = None;
            }
        });

        let mut info = FrameInfo::new(width, height, timestamp);
        let mut missing = width * height;
        let mut result = Ok(());
        for slice in &slices {
            result = result.and(slice.result);
            if let (Some(own), Ok(())) = (&slice.header, slice.result) {
                info.interlaced = own.interlaced;
                info.pixel_aspect = own.pixel_aspect;
                let (x, y) = own.place(header, size);
                missing -= x.len() * y.len();
            }
        }
        if missing > 0 {
            result = result.and(Err(Error::Missing("a slice")));
        }
        info.bit_depth = header.bit_depth;
        if header.has_alpha {
            info.alpha_depth = header.bit_depth;
        }
        if header.is_rgb {
            info.color = Color {
                matrix: 0,
                full_range: Some(true),
                ..Color::default()
            };
        }
        info.is_key = is_key;
        info.missing_macroblocks = missing.div_ceil(256);
        info.is_damaged = result.is_err();

        let samples = match (header.bit_depth, self.last.take()) {
            (8, Some(FrameSamples::Bytes(last))) => {
                FrameSamples::Bytes(put(header, size, Some(last), &slices)?)
            }
            (8, _) => FrameSamples::Bytes(put(header, size, None, &slices)?),
            (_, Some(FrameSamples::Words(last))) => {
                FrameSamples::Words(put(header, size, Some(last), &slices)?)
            }
            (_, _) => FrameSamples::Words(put(header, size, None, &slices)?),
        };
        self.last = Some(samples.clone());
        Ok((Frame { samples, info }, result))
    }
}

/// Puts slices together. What is lost stays as it was in the last frame.
fn put<S: Sample>(
    header: &Header,
    (width, height): (usize, usize),
    last: Option<Arc<Picture<S>>>,
    slices: &[Slice],
) -> Result<Arc<Picture<S>>> {
    let planes = header.plane_count();
    let last = last.filter(|last| last.chroma == header.chroma && last.planes.len() == planes);
    let has_last = last.is_some();
    let mut picture = match last {
        // Nobody else may have this frame any more, and then it need not be copied.
        Some(last) => Arc::unwrap_or_clone(last),
        None => {
            let gray = S::from_word(1 << (header.bit_depth - 1));
            let mut picture = Picture::new(width, height, header.chroma, planes, gray)?;
            for (index, plane) in picture.planes.iter_mut().enumerate() {
                let (x_shift, y_shift) = header.chroma.shifts(index);
                plane.width = width.div_ceil(1 << x_shift);
                plane.height = height.div_ceil(1 << y_shift);
                plane.samples.resize(plane.width * plane.height, gray);
            }
            picture
        }
    };
    for slice in slices {
        let Some(own) = &slice.header else {
            continue;
        };
        if slice.result.is_err() && has_last {
            continue;
        }
        let (x, y) = own.place(header, (width, height));
        for (index, samples) in slice.planes.iter().enumerate() {
            let (x_shift, y_shift) = header.chroma.shifts(index);
            let plane = &mut picture.planes[index];
            let first = (y.start >> y_shift) * plane.width;
            let lines = plane.samples[first..].chunks_exact_mut(plane.width);
            for (line, row) in lines.zip(samples.samples.chunks_exact(samples.width)) {
                for (out, &sample) in line[x.start >> x_shift..].iter_mut().zip(row) {
                    *out = S::from_word(sample);
                }
            }
        }
    }
    Ok(Arc::new(picture))
}

/// Finds this many slices of a frame. Each one but the first ends with its size.
fn split_after_first(data: &[u8], count: usize) -> Result<Vec<&[u8]>> {
    let mut slices = Vec::with_capacity(count);
    let mut rest = data;
    for _ in 1..count {
        let start = last_slice(rest, 3)?;
        slices.push(&rest[start..]);
        rest = &rest[..start];
    }
    slices.push(rest);
    slices.reverse();
    Ok(slices)
}

/// Finds the slices of a frame. Each one ends with its size.
fn split(data: &[u8], has_checksums: bool) -> Result<Vec<&[u8]>> {
    let tail = if has_checksums { 8 } else { 3 };
    let mut slices = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let start = last_slice(rest, tail)?;
        slices.push(&rest[start..]);
        rest = &rest[..start];
    }
    slices.reverse();
    Ok(slices)
}

/// Where the last slice starts. Its size is this many bytes before the end.
fn last_slice(data: &[u8], tail: usize) -> Result<usize> {
    let number = data.len().checked_sub(tail).map(|at| &data[at..at + 3]);
    let size = match number {
        Some(&[a, b, c]) => usize::from(a) << 16 | usize::from(b) << 8 | usize::from(c),
        _ => return Err(Error::Invalid("the size of a slice")),
    };
    let start = data.len().checked_sub(size + tail);
    start.ok_or(Error::Invalid("the size of a slice"))
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        if self.size != Some((width, height)) {
            self.size = Some((width, height));
            self.reset();
        }
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // Older versions have nothing here.
        if !config.is_empty() {
            self.config = Some(Arc::new(Header::from_config(config)?));
            self.reset();
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (frame, result) = self.decode_frame(data, timestamp)?;
        output.show(frame);
        result
    }

    fn reset(&mut self) {
        self.slices.clear();
        self.last = None;
    }
}
