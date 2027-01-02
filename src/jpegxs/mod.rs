//! JPEG XS (ISO/IEC 21122), which is for live pictures: a picture becomes smaller and smaller ones
//! with the details that these lack, and a few rows are enough to decode the next ones.

mod entropy;
mod header;
#[cfg(test)]
mod random;
mod sensor;
mod wavelet;

use std::sync::{Arc, Mutex};

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel::for_each;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

use entropy::{Precinct, Slice};
use header::{Curve, Details, Header};
use wavelet::Grid;

/// Takes numbers from a segment.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (part, rest) = (self.0.split_at_checked(count)).ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(part)
    }

    /// A number with the most significant byte first.
    fn number(&mut self, bytes: usize) -> Result<u32> {
        let bytes = self.take(bytes)?;
        Ok(bytes
            .iter()
            .fold(0, |all, &byte| all << 8 | u32::from(byte)))
    }

    /// Takes a marker and the segment behind it.
    fn segment(&mut self) -> Result<(u8, Reader<'a>)> {
        let [0xff, marker] = *self.take(2)? else {
            return Err(Error::Invalid("there is no marker"));
        };
        // That for the end has none.
        if marker == 0x11 {
            return Ok((marker, Reader(&[])));
        }
        let size = (self.number(2)? as usize).checked_sub(2);
        let segment = self.take(size.ok_or(Error::UnexpectedEnd)?)?;
        Ok((marker, Reader(segment)))
    }
}

/// Finds the precincts of each slice.
fn read_slices<'a>(
    header: &Header,
    data: &mut Reader<'a>,
    slices: &mut Vec<Vec<Precinct<'a>>>,
) -> Result<()> {
    let columns = header.width.div_ceil(header.precinct.0);
    let rows = header.height.div_ceil(header.precinct.1);
    for first in (0..rows).step_by(header.slice) {
        let (0x20, mut segment) = data.segment()? else {
            return Err(Error::Invalid("there is no slice"));
        };
        if segment.number(2)? != slices.len() as u32 & 0xffff {
            return Err(Error::Invalid("the number of a slice"));
        }
        slices.push(Vec::new());
        for _ in 0..columns * header.slice.min(rows - first) {
            let precinct = Precinct::read(data, header)?;
            slices.last_mut().unwrap().push(precinct);
        }
    }
    // The end has a marker, which can be missing.
    if let [0xff, 0x11, rest @ ..] = data.0 {
        data.0 = rest;
    }
    Ok(())
}

/// Reads the values of all bands. Slices do not need each other.
fn read_bands(
    header: &Header,
    threads: usize,
    slices: &[Vec<Precinct>],
) -> (Vec<Grid>, Result<()>) {
    let mut grids: Vec<Grid> = (header.bands.iter())
        .map(|band| Grid {
            samples: vec![0; band.stride() * band.height],
            stride: band.stride(),
            width: band.width,
            height: band.height,
        })
        .collect();
    let mut parts: Vec<_> = (grids.iter_mut().zip(&header.bands))
        .map(|(grid, band)| {
            let size = (grid.stride * band.rows * header.slice).max(1);
            grid.samples.chunks_mut(size)
        })
        .collect();
    let columns = header.width.div_ceil(header.precinct.0);
    let work = slices.iter().enumerate().map(|(number, precincts)| {
        let bands = parts.iter_mut().map(|part| part.next().unwrap_or(&mut []));
        (number, precincts, Slice::new(header, bands.collect()))
    });
    let result = Mutex::new(Ok(()));
    for_each(
        threads,
        work.collect(),
        |(number, precincts, mut slice): (usize, &Vec<Precinct>, Slice)| {
            for (place, precinct) in precincts.iter().enumerate() {
                let (column, row) = (place % columns, place / columns);
                let new = slice.read(precinct, (column, row), number * header.slice + row);
                if new.is_err() {
                    *result.lock().unwrap() = new;
                    return;
                }
            }
        },
    );
    (grids, result.into_inner().unwrap())
}

/// Puts the bands of each component together.
fn merge_bands(header: &Header, threads: usize, grids: Vec<Grid>) -> Vec<Grid> {
    let mut grids: Vec<Option<Grid>> = grids.into_iter().map(Some).collect();
    let components = header.channels.iter().enumerate();
    let components = components.map(|(component, channel)| {
        let mut take = |level: u32, across: bool, down: bool| {
            let number = header.bands.iter().position(|band| {
                let is_own = (band.component, band.level) == (component, level);
                is_own && band.details == Details { across, down }
            });
            grids[number.unwrap()].take().unwrap()
        };
        let (most, down) = channel.levels;
        let mut picture = take(most, false, false);
        for level in (1..=most).rev() {
            let across = take(level, true, false);
            picture = match level > down {
                true => wavelet::merge_across(threads, &picture, &across),
                false => {
                    let others = (take(level, false, true), take(level, true, true));
                    wavelet::merge(threads, &picture, [&across, &others.0, &others.1])
                }
            };
        }
        picture
    });
    components.collect()
}

/// Turns brightness and two differences back into red, green and blue.
fn add_differences(grids: &mut [Grid]) -> Result<()> {
    let [a, b, c, ..] = grids else {
        return Err(Error::Invalid("the differences of the colors"));
    };
    if [&b, &c]
        .iter()
        .any(|grid| (grid.width, grid.height) != (a.width, a.height))
    {
        return Err(Error::Invalid("the differences of the colors"));
    }
    for y in 0..a.height {
        let row = |grid: &Grid| y * grid.stride..y * grid.stride + grid.width;
        let (rows_b, rows_c) = (row(b), row(c));
        let rows = row(a);
        let others = b.samples[rows_b].iter_mut().zip(&mut c.samples[rows_c]);
        for (a, (b, c)) in a.samples[rows].iter_mut().zip(others) {
            let green = a.wrapping_sub(b.wrapping_add(*c) >> 2);
            [*a, *b, *c] = [c.wrapping_add(green), green, b.wrapping_add(green)];
        }
    }
    Ok(())
}

/// Gives the samples their final size. All planes have `bits` then.
fn finish<S: Sample>(header: &Header, component: usize, bits: u32, row: &[i32], to: &mut [S]) {
    let own = header.channels[component].bits;
    let (all, shift) = (header.bits, bits - own);
    let most = (1_i64 << own) - 1;
    let middle = 1_i64 << (all - 1);
    let largest = (1_i64 << all) - 1;
    let square = 2 * all - own;
    let half = 1_i64 << (square - 1);
    let mut each = |change: &dyn Fn(i64) -> i64| {
        for (to, &value) in to.iter_mut().zip(row) {
            let value = change(i64::from(value) + middle).clamp(0, most);
            *to = S::from_word((value as u16) << shift);
        }
    };
    match header.curve {
        Curve::Line => {
            let cut = all - own;
            let (middle, most) = (1 << (all - 1) | 1 << cut >> 1, most as i32);
            for (to, &value) in to.iter_mut().zip(row) {
                let value = (value.saturating_add(middle) >> cut).clamp(0, most);
                *to = S::from_word((value as u16) << shift);
            }
        }
        Curve::Square(offset) => each(&|value| {
            let value = value.clamp(0, largest);
            ((value * value + half) >> square) + offset
        }),
        Curve::Parts { ends, power } => {
            let width = all - power;
            let (near, far) = (1_i64 << (width - 1), 1_i64 << (2 * width - 2));
            let base = ends.0 * ends.0;
            let low = (base + (ends.0 << width) + far, ends.0 + near);
            let high = (base + (ends.1 << width) - far, ends.1 - near);
            each(&|value| {
                let value = if value < ends.0 {
                    let value = (low.1 - value).clamp(0, largest);
                    low.0 - value * value
                } else if value < ends.1 {
                    (value << width) + base
                } else {
                    let value = (value - high.1).clamp(0, largest);
                    high.0 + value * value
                };
                (value + half) >> square
            });
        }
    }
}

/// What the components are.
struct Kind {
    chroma: ChromaFormat,
    has_alpha: bool,
    color: Color,
}

impl Kind {
    fn new(header: &Header, color: &Color) -> Result<Kind> {
        const ERROR: Error = Error::Unsupported("such sizes of the components");
        let scales: Vec<_> = header
            .channels
            .iter()
            .map(|channel| channel.scale)
            .collect();
        if header.sensor.is_some() {
            return Ok(Kind {
                chroma: ChromaFormat::Gray,
                has_alpha: false,
                color: *color,
            });
        }
        let (chroma, has_alpha) = match scales[..] {
            [(1, 1)] => (ChromaFormat::Gray, false),
            [(1, 1), (1, 1)] => (ChromaFormat::Gray, true),
            [(1, 1), small, other, ref rest @ ..]
                if other == small && matches!(rest, [] | [(1, 1)]) =>
            {
                let chroma =
                    ChromaFormat::from_shifts(small.0.ilog2() as usize, small.1.ilog2() as usize);
                (chroma.ok_or(ERROR)?, !rest.is_empty())
            }
            _ => return Err(ERROR),
        };
        let mut color = *color;
        if header.has_differences && scales.len() > 2 {
            color.matrix = 0;
        }
        if color.matrix == 0 {
            if chroma == ChromaFormat::Yuv444 {
                color.full_range = color.full_range.or(Some(true));
            } else {
                color.matrix = 2;
            }
        }
        Ok(Kind {
            chroma,
            has_alpha,
            color,
        })
    }

    fn picture<S: Sample + Send>(
        &self,
        header: &Header,
        grids: &[Grid],
        bits: u32,
        threads: usize,
    ) -> Result<Picture<S>> {
        if let Some(pattern) = header.sensor {
            return sensor::mosaic(header, pattern, grids, bits, threads);
        }
        let size = (header.width, header.height);
        let count = header.channels.len();
        let mut picture = Picture::tight(size.0, size.1, self.chroma, count, S::from_word(0))?;
        let mut order = [0, 1, 2, 3];
        if self.color.matrix == 0 && count > 2 {
            order[..3].rotate_left(1);
        }
        for (plane, &component) in picture.planes.iter_mut().zip(&order) {
            let rows = plane.samples.chunks_exact_mut(plane.width).enumerate();
            for_each(threads, rows.collect(), |(y, row): (usize, &mut [S])| {
                finish(header, component, bits, grids[component].row(y), row);
            });
        }
        Ok(picture)
    }
}

/// Decodes the picture at the start, and takes it from the data.
fn decode(
    data: &mut Reader,
    color: &Color,
    threads: usize,
    timestamp: Option<i64>,
) -> Result<(Frame, Result<()>)> {
    let header = Header::read(data)?;
    let scale = if header.sensor.is_some() { 2 } else { 1 };
    let size = (scale * header.width, scale * header.height);
    check_size(size.0, size.1)?;
    let kind = Kind::new(&header, color)?;
    let mut slices = Vec::new();
    let mut result = read_slices(&header, data, &mut slices);
    let (grids, new) = read_bands(&header, threads, &slices);
    result = result.and(new);
    let mut grids = merge_bands(&header, threads, grids);
    if header.has_differences {
        add_differences(&mut grids)?;
    }
    if let (Some(pattern), Some(prediction)) = (header.sensor, header.prediction) {
        grids = prediction.undo(threads, pattern, grids)?;
    }
    let bits = header.channels.iter().map(|channel| channel.bits);
    let bits = bits.max().unwrap_or(8);
    let mut info = FrameInfo::new(size.0, size.1, timestamp);
    let samples = match bits {
        8 => Samples::Bytes(Arc::new(kind.picture(&header, &grids, bits, threads)?)),
        _ => Samples::Words(Arc::new(kind.picture(&header, &grids, bits, threads)?)),
    };
    info.color = kind.color;
    info.sensor = header.sensor;
    info.bit_depth = bits as u8;
    info.alpha_depth = if kind.has_alpha { bits as u8 } else { 0 };
    info.is_key = true;
    info.is_damaged = result.is_err();
    Ok((Frame { samples, info }, result))
}

/// Reads what a file or container says about the colors, if there is something.
fn read_color(data: &[u8]) -> Option<Color> {
    let place = data.windows(4).position(|name| name == b"colr")?;
    let mut data = Reader(&data[place + 4..]);
    let mut color = Color::default();
    match data.0 {
        // In MOV files.
        [b'n', b'c', b'l', b'c' | b'x', ..] => _ = data.take(4),
        [5, ..] => _ = data.take(3),
        // Red, green and blue.
        [1, _, _, 0, 0, 0, 16, ..] => {
            (color.primaries, color.transfer, color.matrix) = (1, 13, 0);
            return Some(color);
        }
        _ => return None,
    }
    let mut number = || data.number(2).ok()?.try_into().ok();
    color.primaries = number()?;
    color.transfer = number()?;
    color.matrix = number()?;
    color.full_range = data.number(1).ok().map(|flags| flags >> 7 != 0);
    Some(color)
}

pub(crate) struct Decoder {
    threads: usize,
    /// What the container says.
    color: Color,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            color: Color::default(),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.color = read_color(config).unwrap_or_default();
        Ok(())
    }

    fn decode(
        &mut self,
        mut data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (mut result, mut has_any) = (Ok(()), false);
        // There can be boxes before the picture, and a picture for each field.
        let start = [0xff, 0x10, 0xff, 0x50];
        while let Some(at) = data.windows(4).position(|bytes| bytes == start) {
            let color = read_color(&data[..at]);
            let color = color.as_ref().unwrap_or(&self.color);
            let mut rest = Reader(&data[at + 2..]);
            let timestamp = timestamp.filter(|_| !has_any);
            match decode(&mut rest, color, self.threads, timestamp) {
                Ok((frame, new)) => {
                    output.show(frame);
                    has_any = true;
                    result = result.and(new);
                    data = rest.0;
                }
                Err(error) => {
                    result = result.and(Err(error));
                    data = &data[at + 4..];
                }
            }
        }
        match has_any {
            true => result,
            false => result.and(Err(Error::Invalid("there is no picture"))),
        }
    }

    fn reset(&mut self) {}
}
