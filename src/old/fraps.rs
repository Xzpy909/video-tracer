//! Fraps, which records games. Each picture stands on its own. The first versions have plain
//! samples, and later ones the difference to the sample above with codes of variable length.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::{Canvas, Pixels, read_palette};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::vlc::Vlc;

pub(crate) struct Decoder {
    threads: usize,
    size: Option<(usize, usize)>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
        }
    }

    /// Decodes planes with codes. The result tells whether all of them were there.
    fn decode_planes(
        &self,
        data: &[u8],
        picture: &mut Picture<u8>,
        is_rgb: bool,
    ) -> Result<Result<()>> {
        let (start, _) = data.split_first_chunk::<16>().ok_or(Error::UnexpectedEnd)?;
        let (name, places) = start.split_at(4);
        if name != b"FPSx" {
            return Err(Error::Invalid("the start of the frame"));
        }
        let mut places: Vec<_> = places
            .as_chunks()
            .0
            .iter()
            .map(|&place| u32::from_le_bytes(place) as usize)
            .collect();
        places.push(data.len());
        // Blue, green and red.
        let order = if is_rgb { [1, 0, 2] } else { [0, 1, 2] };
        let mut planes = Vec::new();
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let place = places[order[index]]..places[order[index] + 1];
            let data = data.get(place).ok_or(Error::UnexpectedEnd)?;
            let first = if is_rgb || index == 0 { 0 } else { 0x80 };
            planes.push((data, plane, first));
        }
        let result = Mutex::new(Ok(()));
        parallel::for_each(self.threads, planes, |(data, plane, first)| {
            let read = decode_plane(data, plane, first);
            if is_rgb {
                // The last row comes first.
                let mut rows = plane.samples.chunks_exact_mut(plane.width);
                while let (Some(first), Some(last)) = (rows.next(), rows.next_back()) {
                    first.swap_with_slice(last);
                }
            }
            if read.is_err() {
                *result.lock().unwrap() = read;
            }
        });
        if is_rgb {
            // Blue and red are stored as the difference to green.
            let (green, others) = picture.planes.split_at_mut(1);
            for plane in others {
                for (sample, green) in plane.samples.iter_mut().zip(&green[0].samples) {
                    *sample = sample.wrapping_add(*green);
                }
            }
        }
        Ok(result.into_inner().unwrap())
    }
}

/// Makes codes for 256 values out of how often each of them occurs, with four bytes for each.
pub(super) fn make_codes(counts: &[u8; 1024]) -> Result<Vec<(u32, u8, u16)>> {
    let counts: Vec<_> = counts
        .as_chunks()
        .0
        .iter()
        .map(|&count| u64::from(u32::from_le_bytes(count)))
        .collect();
    if counts.iter().sum::<u64>() >= 1 << 31 {
        return Err(Error::Invalid("how often samples occur"));
    }
    // The two rarest ones become one, which goes after all others that are as rare. Those that
    // came together are always in the right order.
    let mut leaves: Vec<usize> = (0..256).collect();
    leaves.sort_by_key(|&value| Reverse((counts[value], value)));
    let mut pairs = VecDeque::new();
    let mut parts: Vec<[usize; 2]> = Vec::new();
    while parts.len() < 255 {
        let [first, second] = [0; 2].map(|_| match (leaves.last(), pairs.front()) {
            (Some(&leaf), Some(&(count, _))) if counts[leaf] <= count => {
                take_leaf(&mut leaves, &counts)
            }
            (Some(_), None) => take_leaf(&mut leaves, &counts),
            (_, Some(_)) => pairs.pop_front().unwrap(),
            (None, None) => unreachable!("there are 511 in total"),
        });
        pairs.push_back((first.0 + second.0, 256 + parts.len()));
        parts.push([first.1, second.1]);
    }

    let mut codes = Vec::with_capacity(256);
    let mut open = vec![(510, 0u32, 0u8)];
    while let Some((number, code, length)) = open.pop() {
        if number < 256 {
            codes.push((code, length, number as u16));
            continue;
        }
        if length == 32 {
            return Err(Error::Unsupported("codes with more than 32 bits"));
        }
        for (bit, part) in (0..).zip(parts[number - 256]) {
            open.push((part, code << 1 | bit, length + 1));
        }
    }
    Ok(codes)
}

fn take_leaf(leaves: &mut Vec<usize>, counts: &[u64]) -> (u64, usize) {
    let leaf = leaves.pop().unwrap();
    (counts[leaf], leaf)
}

/// Decodes a plane. Each sample is the difference to the one above, and in the first row to
/// `first`.
fn decode_plane(data: &[u8], plane: &mut Plane<u8>, first: u8) -> Result<()> {
    let (counts, data) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
    let codes = Vlc::new(make_codes(counts)?);
    // The bits are in numbers of 32 bits with the least significant byte first.
    let words = data.as_chunks::<4>().0.iter();
    let data: Vec<u8> = words.flat_map(|&[a, b, c, d]| [d, c, b, a]).collect();
    let mut bits = BitReader::new(&data);
    let mut above = vec![first; plane.width];
    for row in plane.samples.chunks_exact_mut(plane.width) {
        for (sample, above) in row.iter_mut().zip(&above) {
            *sample = above.wrapping_add(codes.read(&mut bits)? as u8);
        }
        bits.check()?;
        above.copy_from_slice(row);
    }
    Ok(())
}

/// The samples of the version 0: always eight of two rows, and then four for each chroma.
fn read_plain(data: &[u8], picture: &mut Picture<u8>) {
    let [luma, cb, cr] = &mut picture.planes[..] else {
        unreachable!("there are three planes");
    };
    let width = luma.width;
    let rows = data.chunks_exact(3 * width);
    let chroma = cb
        .samples
        .chunks_exact_mut(width / 2)
        .zip(cr.samples.chunks_exact_mut(width / 2));
    for ((data, luma), (cb, cr)) in rows
        .zip(luma.samples.chunks_exact_mut(2 * width))
        .zip(chroma)
    {
        let (first, second) = luma.split_at_mut(width);
        for (index, data) in data.as_chunks::<24>().0.iter().enumerate() {
            first[8 * index..][..8].copy_from_slice(&data[..8]);
            second[8 * index..][..8].copy_from_slice(&data[8..16]);
            cb[4 * index..][..4].copy_from_slice(&data[16..20]);
            cr[4 * index..][..4].copy_from_slice(&data[20..]);
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        let (width, height) = size;
        check_size(width, height)?;
        let &[version, kind, _, flags] = data.first_chunk().ok_or(Error::UnexpectedEnd)?;
        let is_same = match version {
            0 | 1 => flags & 0x80 > 0,
            2..=5 => data.len() == 8,
            _ => return Err(Error::Unsupported("this version of Fraps")),
        };
        if is_same {
            return Ok(());
        }
        let start = if flags & 0x40 > 0 { 8 } else { 4 };
        let data = data.get(start..).ok_or(Error::UnexpectedEnd)?;
        let has_length = |length: usize| match data.len() == length {
            true => Ok(()),
            false => Err(Error::Invalid("the length of the frame")),
        };
        if version == 1 {
            let mut canvas = Canvas::new(width, height);
            let palette;
            let kind = match kind {
                2 => {
                    has_length(1024 + width * height)?;
                    let (colors, data) = data.split_at(1024);
                    palette = read_palette(colors).ok_or(Error::Missing("the palette"))?;
                    let pairs = canvas.pixels.iter_mut().zip(data);
                    pairs.for_each(|(pixel, &number)| *pixel = number.into());
                    Pixels::Numbers
                }
                _ => {
                    has_length(3 * width * height)?;
                    palette = Box::new([[0; 3]; 256]);
                    for (y, row) in (0..height).rev().zip(data.chunks_exact(3 * width)) {
                        let pairs = canvas.row(y).iter_mut().zip(row.as_chunks().0);
                        pairs.for_each(|(pixel, &[blue, green, red])| {
                            *pixel = u32::from_le_bytes([blue, green, red, 0]);
                        });
                    }
                    Pixels::Rgb
                }
            };
            return canvas.show(size, kind, &palette, timestamp, (true, false), output);
        }

        let is_rgb = version % 2 == 1;
        let (chroma, matrix) = match is_rgb {
            true => (ChromaFormat::Yuv444, 0),
            false => (ChromaFormat::Yuv420, 1),
        };
        if !is_rgb && (width % 2 > 0 || height % 2 > 0) {
            return Err(Error::Unsupported("an odd size"));
        }
        let mut result = Ok(());
        let mut picture;
        if version == 0 {
            if width % 8 > 0 {
                return Err(Error::Unsupported("this width"));
            }
            has_length(width * height * 3 / 2)?;
            picture = Picture::tight(width, height, chroma, 3, 0)?;
            read_plain(data, &mut picture);
        } else {
            picture = Picture::tight(width, height, chroma, 3, 0)?;
            result = self.decode_planes(data, &mut picture, is_rgb)?;
        }
        let mut info = FrameInfo::new(width, height, timestamp);
        info.color = Color {
            matrix,
            full_range: Some(true),
            ..Color::default()
        };
        info.is_key = true;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(Arc::new(picture));
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {}
}
