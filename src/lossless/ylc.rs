//! YLC, the YUY2 Lossless Codec. Two pixels with their chroma belong together. Each picture tells
//! how often each difference occurs, which gives the codes.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::{Lossless, Read, yuv};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::FrameInfo;
use crate::picture::{ChromaFormat, Plane};
use crate::vlc::Vlc;

#[derive(Default)]
pub(crate) struct Ylc;

/// Makes codes out of how often each value occurs. The two rarest ones become one again and
/// again, and the rarer one gets a 0. If some are as rare, the first one counts as rarer.
pub(super) fn make_codes(counts: &[u32]) -> Result<Vec<(u32, u8, u16)>> {
    let counts = (0..).zip(counts).filter(|&(_, &count)| count > 0);
    let mut open: BinaryHeap<_> = counts
        .map(|(value, &count)| Reverse((count, value)))
        .collect();
    let mut parts: Vec<[usize; 2]> = Vec::new();
    while open.len() > 1 {
        let [rarest, other] = [(); 2].map(|()| open.pop().unwrap().0);
        let count = rarest.0.checked_add(other.0).filter(|&sum| sum < u32::MAX);
        let count = count.ok_or(Error::Invalid("how often samples occur"))?;
        open.push(Reverse((count, 256 + parts.len())));
        parts.push([rarest.1, other.1]);
    }
    let Some(top) = parts.len().checked_sub(1) else {
        // There is a code even so.
        return Ok(vec![(1, 1, 0)]);
    };
    let mut codes = Vec::new();
    let mut open = vec![(256 + top, 0u32, 0u8)];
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

/// Reads how often each difference occurs.
fn read_counts(bits: &mut BitReader) -> Result<[u32; 256]> {
    let mut counts = [0; 256];
    for count in &mut counts {
        let length = bits.peek(31).leading_zeros() - 1;
        bits.skip((length + 1).min(31));
        *count = ((1u32 << length) - 1) + bits.take(length);
    }
    bits.check()?;
    Ok(counts)
}

/// Four bytes at a time are in the wrong order.
fn swap(data: &[u8]) -> Vec<u8> {
    let words = data.chunks(4).flat_map(|word| {
        let mut all = [0; 4];
        all[..word.len()].copy_from_slice(word);
        all.reverse();
        all
    });
    words.collect()
}

/// The differences of two pixels: Y, Cb, Y and Cr.
type Pair = [u8; 4];

/// Reads what is different from what is expected.
fn read_differences(bits: &mut BitReader, codes: &[Vlc], pairs: &mut [Pair]) -> Result<()> {
    let mut at = 0;
    while at < pairs.len() {
        bits.check()?;
        if !bits.flag() {
            let first = codes[1].read(bits)? as u8;
            let blue = codes[2].read(bits)? as u8;
            let second = codes[1].read(bits)? as u8;
            let red = codes[3].read(bits)? as u8;
            pairs[at] = [first, blue, first.wrapping_add(second), red];
            at += 1;
            continue;
        }
        let number = codes[0].read(bits)? as u8;
        if number > 224 {
            // Nothing is different for a while.
            at += usize::from(number) - 223;
            continue;
        }
        // Small differences share a code.
        let first = (number / 45).wrapping_sub(2);
        let blue = (number / 15 % 3).wrapping_sub(1);
        let second = first.wrapping_add(number / 3 % 5).wrapping_sub(2);
        let red = (number % 3).wrapping_sub(1);
        pairs[at] = [first, blue, second, red];
        at += 1;
    }
    bits.check()
}

/// Adds up the differences. All samples of a pair are expected to change like the row above did
/// since the end of the last pair. Before the start of a row comes the end of the one above.
fn add_up<const N: usize>(plane: &mut Plane<u8>, differences: impl Iterator<Item = [u8; N]>) {
    let width = plane.width;
    let samples = &mut plane.samples;
    let (mut last, mut corner) = (0x80u8, 0x80u8);
    for (pair, differences) in differences.enumerate() {
        let at = N * pair;
        let change = last.wrapping_sub(corner);
        for (at, difference) in (at..).zip(differences) {
            let above = at.checked_sub(width).map_or(0x80, |above| samples[above]);
            corner = above;
            last = above.wrapping_add(change).wrapping_add(difference);
            samples[at] = last;
        }
    }
}

impl Lossless for Ylc {
    fn read(&self, data: &[u8], size: (usize, usize), _: &mut FrameInfo) -> Result<Read> {
        let (start, _) = data.split_first_chunk::<16>().ok_or(Error::UnexpectedEnd)?;
        if !start.starts_with(b"YLC0\0\0\0\0") {
            return Err(Error::Invalid("the start of the frame"));
        }
        let [codes, pairs] = [8, 12].map(|at| {
            let bytes = start[at..].first_chunk().unwrap();
            u32::from_le_bytes(*bytes) as usize
        });
        if codes < 16 || codes >= pairs || pairs >= data.len() {
            return Err(Error::Invalid("where the parts of the frame are"));
        }
        let (first, second) = (swap(&data[codes..pairs]), swap(&data[pairs..]));
        let bits = &mut BitReader::new(&first);
        let codes = (0..4).map(|_| Ok(Vlc::new(make_codes(&read_counts(bits)?)?)));
        let codes = codes.collect::<Result<Vec<_>>>()?;

        let mut picture = yuv(size, ChromaFormat::Yuv422)?;
        let count = size.0 / 2 * size.1;
        // A code can stand for up to 32 pairs.
        if 8 * second.len() < count / 32 {
            return Err(Error::UnexpectedEnd);
        }
        let mut pairs = vec![[0; 4]; count];
        let result = read_differences(&mut BitReader::new(&second), &codes, &mut pairs);
        let [luma, blue, red] = &mut picture.planes[..] else {
            unreachable!("there are three planes");
        };
        add_up(luma, pairs.iter().map(|&[a, _, b, _]| [a, b]));
        add_up(blue, pairs.iter().map(|&[_, blue, _, _]| [blue]));
        add_up(red, pairs.iter().map(|&[.., red]| [red]));
        Ok((picture, result))
    }
}
