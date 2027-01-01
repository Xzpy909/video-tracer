//! MidiVid Archive, which keeps every sample as it was. All rows are from the bottom to the top.

use super::*;
use crate::bits::BitReader;
use crate::inflate::inflate;
use crate::picture::ChromaFormat;
use crate::vlc::Vlc;

/// Makes codes from how often each value is there. This follows the order that the format has if
/// some of them are there equally often. Returns the bits, the length and the value of each one.
pub(super) fn codes(counts: &[(u8, u32)]) -> Vec<(u32, u8, u16)> {
    if let [(value, _)] = counts {
        // The next value is what a single one stands for.
        return vec![(1, 1, value.wrapping_add(1).into())];
    }
    let mut nodes: Vec<u32> = counts.iter().map(|&(_, count)| count).collect();
    // The two below each node after the values: the one that is there more often comes first.
    let mut children = Vec::new();
    loop {
        // The smallest and the one after it.
        let [mut small, mut large] = [None::<usize>; 2];
        for (node, &count) in nodes.iter().enumerate().filter(|(_, count)| **count > 0) {
            let is_below = |other: Option<usize>| other.is_none_or(|other| count < nodes[other]);
            if is_below(small) {
                (small, large) = (Some(node), small);
            } else if is_below(large) {
                large = Some(node);
            }
        }
        let (Some(small), Some(large)) = (small, large) else {
            break;
        };
        nodes.push(nodes[small] + nodes[large]);
        nodes[small] = 0;
        nodes[large] = 0;
        children.push([large, small]);
    }
    let mut codes = Vec::new();
    let mut open = vec![(nodes.len() - 1, 0u32, 0u8)];
    while let Some((node, code, length)) = open.pop() {
        match node.checked_sub(counts.len()) {
            None => codes.push((code, length, counts[node].0.into())),
            // No code is longer, because the counts have 12 bits.
            Some(_) if length == 32 => {}
            Some(node) => {
                let [first, second] = children[node];
                open.push((first, code << 1 | 1, length + 1));
                open.push((second, code << 1, length + 1));
            }
        }
    }
    codes
}

/// Reads all samples with their own codes.
fn read(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let bits = &mut BitReader::new(data);
    bits.skip(24);
    let mut value = bits.take(8) as u8;
    let count = bits.take(8) as usize + 1;
    let mut counts = Vec::with_capacity(count);
    while counts.len() < count {
        bits.check()?;
        let count = match bits.flag() {
            true => bits.take(12),
            false => bits.take(3),
        };
        if count > 0 {
            counts.push((value, count));
        }
        value = value.wrapping_add(1);
    }
    let codes = Vlc::new(codes(&counts));
    if bits.left() < size {
        return Err(Error::UnexpectedEnd);
    }
    let samples = (0..size).map(|_| Ok(codes.read(bits)? as u8));
    let samples = samples.collect::<Result<_>>()?;
    bits.check()?;
    Ok(samples)
}

pub(super) fn decode(
    data: &[u8],
    (width, height): (usize, usize),
) -> Result<(Picture<u8>, Result<()>)> {
    if width % 2 != 0 {
        return Err(Error::Unsupported("an odd width"));
    }
    let (header, data) = data.split_first_chunk::<8>().ok_or(Error::UnexpectedEnd)?;
    let size = 2 * width * height;
    let samples = match &header[..4] {
        b"VYZL" => {
            let mut samples = inflate(data, size)?;
            samples.resize(size, 0);
            samples
        }
        b"YFUH" => read(data, size)?,
        _ => return Err(Error::Unsupported("this kind of packet")),
    };
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv422, 3, 0)?;
    let mut rest = &samples[..];
    for plane in &mut picture.planes {
        let (changes, more) = rest.split_at(plane.samples.len());
        rest = more;
        let width = plane.width;
        // The first row depends on the sample to the left, the others on the median.
        let mut last: Vec<u8> = Vec::new();
        let rows = plane.samples.chunks_exact_mut(width).rev();
        for (row, changes) in rows.zip(changes.chunks_exact(width)) {
            let mut left = 0u8;
            for (x, (sample, change)) in row.iter_mut().zip(changes).enumerate() {
                let guess = match (x, last.get(x)) {
                    (_, None) => left,
                    (0, Some(&above)) => above,
                    (_, Some(&above)) => {
                        let slope = left.wrapping_add(above).wrapping_sub(last[x - 1]);
                        left.min(above).max(left.max(above).min(slope))
                    }
                };
                left = guess.wrapping_add(*change);
                *sample = left;
            }
            last = row.to_vec();
        }
    }
    Ok((picture, Ok(())))
}
