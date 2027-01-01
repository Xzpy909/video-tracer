//! JPEG-LS (ITU-T T.87), which keeps every sample as it was, or nearly so. Each sample is guessed
//! from its neighbors, and only the error is stored.

mod model;
#[cfg(test)]
mod random;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

use model::{Model, Parameters};

/// A number with two bytes.
fn number(data: &[u8], at: usize) -> usize {
    usize::from(data[at]) << 8 | usize::from(data[at + 1])
}

/// Takes the next marker and the segment behind it. Markers without one have an empty segment.
fn next_segment<'a>(data: &mut &'a [u8]) -> Result<Option<(u8, &'a [u8])>> {
    let is_marker = |pair: &[u8]| pair[0] == 0xff && !matches!(pair[1], 0 | 0xff);
    let Some(at) = data.windows(2).position(is_marker) else {
        return Ok(None);
    };
    let marker = data[at + 1];
    let rest = &data[at + 2..];
    if matches!(marker, 0x01 | 0xd0..=0xd9) {
        *data = rest;
        return Ok(Some((marker, &[])));
    }
    if rest.len() < 2 {
        return Err(Error::UnexpectedEnd);
    }
    let (segment, rest) = rest
        .split_at_checked(number(rest, 0).max(2))
        .ok_or(Error::UnexpectedEnd)?;
    *data = rest;
    Ok(Some((marker, &segment[2..])))
}

/// Whether an image is JPEG-LS and not another kind of JPEG.
pub(crate) fn is_image(mut data: &[u8]) -> bool {
    while let Ok(Some((marker, _))) = next_segment(&mut data) {
        match marker {
            0xf7 => return true,
            0xc0..=0xc3 | 0xda => return false,
            _ => {}
        }
    }
    false
}

/// What the header of an image says.
struct Header {
    bits: u32,
    width: usize,
    height: usize,
    /// What scans call the components.
    names: Vec<u8>,
}

impl Header {
    fn read(data: &[u8]) -> Result<Header> {
        let (head, list) = data.split_at_checked(6).ok_or(Error::UnexpectedEnd)?;
        let list = list.as_chunks::<3>().0.get(..head[5].into());
        let list = list.ok_or(Error::UnexpectedEnd)?;
        let bits = head[0].into();
        if !(2..=16).contains(&bits) {
            return Err(Error::Invalid("the number of bits"));
        }
        if !matches!(list.len(), 1 | 3) {
            return Err(Error::Unsupported("JPEG-LS with 2 or 4 components"));
        }
        if list.iter().any(|component| component[1] != list[0][1]) {
            return Err(Error::Unsupported("small color planes in JPEG-LS"));
        }
        let (width, height) = (number(head, 3), number(head, 1));
        check_size(width, height)?;
        Ok(Header {
            bits,
            width,
            height,
            names: list.iter().map(|component| component[0]).collect(),
        })
    }
}

/// Data without the bits that were put in after bytes with 255. Gives the size up to the next
/// marker too, which is not for a restart.
fn split(data: &[u8]) -> (Vec<Vec<u8>>, usize) {
    let mut parts = Vec::new();
    let mut at = 0;
    loop {
        let (mut part, mut last) = (Vec::new(), 0);
        let (mut word, mut count) = (0u32, 0);
        let marker = loop {
            let Some(&byte) = data.get(at) else {
                break None;
            };
            if last == 0xff && byte & 0x80 != 0 {
                break Some(byte);
            }
            let bits = if last == 0xff { 7 } else { 8 };
            word = word << bits | u32::from(byte);
            count += bits;
            while count >= 8 {
                count -= 8;
                part.push((word >> count) as u8);
            }
            last = byte;
            at += 1;
        };
        if count > 0 {
            part.push((word << (8 - count)) as u8);
        }
        parts.push(part);
        match marker {
            // There can be more of the first byte.
            Some(0xff) => at += data[at..].iter().take_while(|byte| **byte == 0xff).count(),
            Some(_) => {}
            None => return (parts, at),
        }
        match data.get(at) {
            Some(0xd0..=0xd7) => at += 1,
            _ => return (parts, at - 1),
        }
    }
}

/// An image while it is read.
struct Image {
    header: Header,
    /// The rows of each component, one after the other.
    planes: Vec<Vec<u16>>,
    /// Which components were there.
    has_plane: Vec<bool>,
}

/// What is in front of the header of a scan.
#[derive(Default)]
struct Extras {
    parameters: Option<Parameters>,
    restart_interval: usize,
    /// How the colors were changed to make them smaller.
    transform: u8,
    /// Red, green and blue for each number, if the image has numbers.
    palette: Vec<[u8; 3]>,
}

impl Extras {
    /// Reads a segment that only JPEG-LS has.
    fn read(&mut self, data: &[u8]) -> Result<()> {
        let (&kind, data) = data.split_first().ok_or(Error::UnexpectedEnd)?;
        match kind {
            1 => {
                let data = data.get(..10).ok_or(Error::UnexpectedEnd)?;
                let word = |at: usize| number(data, 2 * at) as i32;
                self.parameters = Some(Parameters {
                    largest: word(0),
                    limits: [word(1), word(2), word(3)],
                    reset: word(4),
                });
            }
            2 | 3 => {
                let &[_, size, ref colors @ ..] = data else {
                    return Err(Error::UnexpectedEnd);
                };
                if kind == 2 {
                    self.palette.clear();
                }
                match size {
                    1 => (self.palette).extend(colors.iter().map(|&gray| [gray; 3])),
                    3 => (self.palette).extend(colors.as_chunks::<3>().0),
                    _ => return Err(Error::Unsupported("such a palette in JPEG-LS")),
                }
                self.palette.truncate(256);
            }
            4 => return Err(Error::Unsupported("such a large image in JPEG-LS")),
            _ => return Err(Error::Invalid("the kind of a segment")),
        }
        Ok(())
    }
}

impl Image {
    fn new(header: Header) -> Image {
        let count = header.names.len();
        Image {
            planes: vec![vec![0; header.width * header.height]; count],
            has_plane: vec![false; count],
            header,
        }
    }

    /// Reads a scan, and returns the size of its data.
    fn read_scan(&mut self, head: &[u8], extras: &Extras, data: &[u8]) -> (usize, Result<()>) {
        let (parts, size) = split(data);
        (size, self.read_parts(head, extras, &parts))
    }

    fn read_parts(&mut self, head: &[u8], extras: &Extras, parts: &[Vec<u8>]) -> Result<()> {
        let count = usize::from(*head.first().ok_or(Error::UnexpectedEnd)?);
        let (list, rest) = (head[1..].split_at_checked(2 * count)).ok_or(Error::UnexpectedEnd)?;
        let &[near, order, shift, ..] = rest else {
            return Err(Error::UnexpectedEnd);
        };
        let mut components = Vec::new();
        for [name, _] in list.as_chunks().0 {
            let index = self.header.names.iter().position(|own| own == name);
            let index = index.filter(|index| !components.contains(index));
            components.push(index.ok_or(Error::Invalid("a scan has an unknown component"))?);
        }
        let is_mixed = match (order, count) {
            (_, 0) | (3.., _) | (0, 2..) => return Err(Error::Invalid("the order of a scan")),
            (2, 2..) => true,
            _ => false,
        };
        let (near, shift) = (i32::from(near), u32::from(shift & 15));
        if shift >= self.header.bits {
            return Err(Error::Invalid("the header of a scan"));
        }
        let largest = match extras.parameters {
            Some(Parameters { largest, .. }) if largest > 0 => largest,
            _ => (1 << self.header.bits) - 1,
        };
        if largest >= 1 << self.header.bits {
            return Err(Error::Invalid("the largest sample"));
        }
        let usual = Parameters::usual(largest, near);
        let parameters = extras.parameters.map_or(usual, |new| new.or(usual));
        let model = Model::new(parameters, near)?;
        let (width, height) = (self.header.width, self.header.height);
        let interval = match extras.restart_interval {
            0 => height,
            interval => interval,
        };
        let mut result = Ok(());
        for (number, first) in (0..height).step_by(interval).enumerate() {
            let data = parts.get(number).ok_or(Error::UnexpectedEnd)?;
            let mut bits = BitReader::new(data);
            let mut model = model.clone();
            let mut last = vec![vec![0i32; width + 2]; count];
            let mut rows = last.clone();
            for y in first..height.min(first + interval) {
                for (last, row) in last.iter_mut().zip(&mut rows) {
                    last[width + 1] = last[width];
                    row[0] = last[1];
                }
                let read = if is_mixed {
                    model.read_mixed_row(&mut bits, &last, &mut rows)
                } else {
                    let mut pairs = last.iter().zip(&mut rows).enumerate();
                    pairs.try_for_each(|(index, (last, row))| {
                        model.read_row(&mut bits, index, last, row)
                    })
                };
                if read.is_err() {
                    result = result.and(read);
                    break;
                }
                for (row, &component) in rows.iter().zip(&components) {
                    let samples = &mut self.planes[component][y * width..][..width];
                    for (sample, &value) in samples.iter_mut().zip(&row[1..]) {
                        *sample = (value << shift) as u16;
                    }
                }
                std::mem::swap(&mut last, &mut rows);
            }
        }
        for index in components {
            self.has_plane[index] = true;
        }
        result
    }

    /// Turns the colors back. Those of programs by Hewlett-Packard are differences.
    fn transform(&mut self, kind: u8) -> Result<()> {
        let [red, green, blue] = &mut self.planes[..] else {
            return Ok(());
        };
        if kind > 0 && self.header.bits != 8 {
            return Err(Error::Unsupported("changed colors with more than 8 bits"));
        }
        for ((red, green), blue) in red.iter_mut().zip(green).zip(blue) {
            let [a, b, c] = [*red, *green, *blue].map(i32::from);
            let new = match kind {
                0 => return Ok(()),
                1 => [a + b + 128, b, c + b + 128],
                2 => {
                    let a = (a + b + 128) & 255;
                    [a, b, c + ((a + b) >> 1) + 128]
                }
                3 => {
                    let green = a - ((b + c) >> 2) + 64;
                    [c + green + 128, green, b + green + 128]
                }
                _ => return Err(Error::Unsupported("this change of colors")),
            };
            [*red, *green, *blue] = new.map(|value| (value & 255) as u16);
        }
        Ok(())
    }

    /// The planes as frames have them. Samples with less than 8 bits get more.
    fn samples(&self, palette: &[[u8; 3]]) -> Result<Samples> {
        let Header {
            bits,
            width,
            height,
            ..
        } = self.header;
        if !palette.is_empty() && self.planes.len() == 1 && bits <= 8 {
            let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, 0u8)?;
            for (plane, place) in picture.planes.iter_mut().zip([1, 2, 0]) {
                for (sample, &number) in plane.samples.iter_mut().zip(&self.planes[0]) {
                    let color = palette.get(usize::from(number));
                    *sample = color.map_or(0, |color| color[place]);
                }
            }
            return Ok(Samples::Bytes(Arc::new(picture)));
        }
        Ok(match bits {
            ..=8 => Samples::Bytes(Arc::new(self.picture(8 - bits)?)),
            _ => Samples::Words(Arc::new(self.picture(0)?)),
        })
    }

    fn picture<S: Sample>(&self, shift: u32) -> Result<Picture<S>> {
        let chroma = match self.planes.len() {
            1 => ChromaFormat::Gray,
            _ => ChromaFormat::Yuv444,
        };
        let Header { width, height, .. } = self.header;
        let mut picture =
            Picture::tight(width, height, chroma, self.planes.len(), S::from_word(0))?;
        // Green comes first in frames.
        let places: &[usize] = if self.planes.len() == 1 {
            &[0]
        } else {
            &[1, 2, 0]
        };
        for (plane, &place) in picture.planes.iter_mut().zip(places) {
            for (sample, &value) in plane.samples.iter_mut().zip(&self.planes[place]) {
                *sample = S::from_word(value << shift);
            }
        }
        Ok(picture)
    }
}

/// Decodes an image, even if some of it is damaged.
pub(crate) fn decode(mut data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
    let mut extras = Extras::default();
    let mut image: Option<Image> = None;
    let mut result = Ok(());
    loop {
        let (marker, segment) = match next_segment(&mut data) {
            Ok(Some(next)) => next,
            Ok(None) => break,
            Err(error) => {
                result = result.and(Err(error));
                break;
            }
        };
        let read = match marker {
            0xd9 => break,
            0xf7 if image.is_some() => Err(Error::Invalid("an image has two headers")),
            0xf7 => {
                image = Some(Image::new(Header::read(segment)?));
                Ok(())
            }
            0xf8 => extras.read(segment),
            0xdd => {
                let bytes = segment.iter().take(4);
                let interval = bytes.fold(0u32, |all, &byte| all << 8 | u32::from(byte));
                extras.restart_interval = interval as usize;
                Ok(())
            }
            0xe0..=0xef => {
                if let [b'm', b'r', b'f', b'x', kind, ..] = *segment {
                    extras.transform = kind;
                }
                Ok(())
            }
            0xda => {
                let image = image.as_mut();
                let image = image.ok_or(Error::Missing("the header of an image"))?;
                let (size, read) = image.read_scan(segment, &extras, data);
                data = &data[size..];
                read
            }
            _ => Ok(()),
        };
        result = result.and(read);
    }
    let mut image = image.ok_or(Error::Invalid("there is no image"))?;
    if image.has_plane.contains(&false) {
        result = result.and(Err(Error::Invalid("a part of the image is missing")));
    }
    result = result.and(image.transform(extras.transform));
    let mut info = FrameInfo::new(image.header.width, image.header.height, timestamp);
    let samples = image.samples(&extras.palette)?;
    let is_gray = image.planes.len() == 1 && (image.header.bits > 8 || extras.palette.is_empty());
    if matches!(samples, Samples::Words(_)) {
        info.bit_depth = image.header.bits as u8;
    }
    info.color = Color {
        // Three components are red, green and blue.
        matrix: if is_gray { 2 } else { 0 },
        full_range: Some(true),
        ..Color::default()
    };
    info.is_key = true;
    info.is_damaged = result.is_err();
    output.show(Frame { samples, info });
    result
}

#[derive(Default)]
pub(crate) struct Decoder;

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        match data.is_empty() {
            true => Ok(()),
            false => decode(data, timestamp, output),
        }
    }

    fn reset(&mut self) {}
}
