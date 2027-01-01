//! PNG (ISO/IEC 15948). Rows are predicted and then packed in the zlib format.

use std::borrow::Cow;

use super::{Image, Numbers, Order, Rows, Store, check_found, unpack};
use crate::error::{Error, Result};
use crate::frame::Color;
use crate::inflate;
use crate::picture::check_size;

/// For each of the seven pictures of interlaced images: the first column and row, and the steps
/// to the next ones.
pub(super) const PASSES: [[usize; 4]; 7] = [
    [0, 0, 8, 8],
    [4, 0, 8, 8],
    [0, 4, 4, 8],
    [2, 0, 4, 4],
    [0, 2, 2, 4],
    [1, 0, 2, 2],
    [0, 1, 1, 2],
];

const MISSING: Error = Error::Missing("the header of the image");

struct Header {
    size: (usize, usize),
    bits: u8,
    kind: u8,
    /// Whether green was taken away from red and blue.
    has_difference: bool,
    is_interlaced: bool,
}

impl Header {
    fn new(data: &[u8]) -> Result<Header> {
        let &[
            a,
            b,
            c,
            d,
            e,
            f,
            g,
            h,
            bits,
            kind,
            compression,
            filter,
            interlaced,
            ..,
        ] = data
        else {
            return Err(Error::UnexpectedEnd);
        };
        let size = [[a, b, c, d], [e, f, g, h]].map(|n| u32::from_be_bytes(n) as usize);
        check_size(size[0], size[1])?;
        let fits = match kind {
            0 => matches!(bits, 1 | 2 | 4 | 8 | 16),
            3 => matches!(bits, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(bits, 8 | 16),
            _ => false,
        };
        if !fits || compression != 0 || interlaced > 1 {
            return Err(Error::Invalid("the header of the image"));
        }
        Ok(Header {
            size: size.into(),
            bits,
            kind,
            has_difference: filter == 64 && matches!(kind, 2 | 6),
            is_interlaced: interlaced == 1,
        })
    }

    fn channels(&self) -> usize {
        match self.kind {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    fn row_size(&self, width: usize) -> usize {
        (width * self.channels() * usize::from(self.bits)).div_ceil(8)
    }
}

/// Undoes the prediction of a row. `last` is the one above it.
fn restore(kind: u8, row: &mut [u8], last: &[u8], distance: usize) -> Result<()> {
    /// The same for a distance that the compiler knows. `predict` gets the byte on the left, the
    /// one above and the one left of that.
    #[inline(always)]
    fn each<const N: usize>(row: &mut [u8], last: &[u8], predict: impl Fn(u8, u8, u8) -> u8) {
        let (mut left, mut corner) = ([0; N], [0; N]);
        let pixels = row.as_chunks_mut::<N>().0.iter_mut();
        for (pixel, &above) in pixels.zip(last.as_chunks::<N>().0) {
            for index in 0..N {
                let predicted = predict(left[index], above[index], corner[index]);
                pixel[index] = pixel[index].wrapping_add(predicted);
            }
            left = *pixel;
            corner = above;
        }
    }
    fn paeth(left: u8, above: u8, corner: u8) -> u8 {
        let (a, b, c) = (i16::from(left), i16::from(above), i16::from(corner));
        let (from_a, from_b, from_c) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
        let other = if from_b <= from_c { above } else { corner };
        if from_a <= from_b && from_a <= from_c {
            left
        } else {
            other
        }
    }
    macro_rules! with_distance {
        ($predict:expr) => {
            match distance {
                1 => each::<1>(row, last, $predict),
                2 => each::<2>(row, last, $predict),
                3 => each::<3>(row, last, $predict),
                4 => each::<4>(row, last, $predict),
                6 => each::<6>(row, last, $predict),
                _ => each::<8>(row, last, $predict),
            }
        };
    }
    match kind {
        0 => {}
        1 => with_distance!(|left, _, _| left),
        2 => {
            for (byte, &above) in row.iter_mut().zip(last) {
                *byte = byte.wrapping_add(above);
            }
        }
        3 => with_distance!(|left, above, _| ((u16::from(left) + u16::from(above)) / 2) as u8),
        4 => with_distance!(paeth),
        _ => return Err(Error::Invalid("how a row is predicted")),
    }
    Ok(())
}

/// Undoes the prediction of a picture. Each row has a byte before it, which tells how it was
/// predicted. Rows from an impossible one on become empty, and then this returns false.
fn restore_all(data: &mut [u8], row_size: usize, distance: usize) -> bool {
    let zeros = vec![0; row_size];
    let mut start = 0;
    while start < data.len() {
        let (before, rest) = data.split_at_mut(start);
        let last = match start {
            0 => &zeros[..],
            _ => &before[start - row_size..],
        };
        let (kind, row) = rest[..row_size + 1].split_at_mut(1);
        if restore(kind[0], row, last, distance).is_err() {
            rest.fill(0);
            return false;
        }
        start += row_size + 1;
    }
    true
}

/// Undoes the prediction of each of the seven pictures, and puts them together. Every sample
/// has one byte or two then.
fn interlaced(data: &mut [u8], header: &Header) -> (Vec<u8>, bool) {
    let (width, height) = header.size;
    let distance = header.row_size(1);
    let mut output = vec![0; width * height * distance];
    let mut rest = data;
    let mut is_fine = true;
    for [left, top, right, down] in PASSES {
        let columns = width.saturating_sub(left).div_ceil(right);
        let rows = height.saturating_sub(top).div_ceil(down);
        if columns == 0 || rows == 0 {
            continue;
        }
        let row_size = header.row_size(columns);
        let (pass, others) = rest.split_at_mut((row_size + 1) * rows);
        rest = others;
        is_fine &= restore_all(pass, row_size, distance);
        let mut samples = Vec::new();
        for (row, y) in pass.chunks_exact(row_size + 1).zip((top..).step_by(down)) {
            let mut row = &row[1..];
            if header.bits < 8 {
                samples.clear();
                unpack(row, header.bits, |value| samples.push(value as u8));
                row = &samples;
            }
            let places = output[y * width * distance..][..width * distance]
                .chunks_exact_mut(distance)
                .skip(left)
                .step_by(right);
            for (place, pixel) in places.zip(row.chunks_exact(distance)) {
                place.copy_from_slice(pixel);
            }
        }
    }
    (output, is_fine)
}

/// Adds a sample to each pixel, which tells whether it is not the one that cannot be seen.
fn add_opacity(rows: &Rows, size: (usize, usize), hidden: &[u8]) -> Vec<u8> {
    let bytes = hidden.len() / rows.channels;
    let mut output = Vec::with_capacity(size.0 * size.1 * (hidden.len() + bytes));
    for row in rows.data[rows.start..].chunks(rows.stride).take(size.1) {
        for pixel in row.chunks_exact(hidden.len()).take(size.0) {
            output.extend(pixel);
            let opacity = if pixel == hidden { 0 } else { 255 };
            output.extend([opacity, opacity].iter().take(bytes));
        }
    }
    output
}

fn color(chunk: &[u8; 4], data: &[u8], color: &mut Color) {
    let numbers = Numbers { data, is_big: true };
    match chunk {
        b"cICP" if data.len() >= 4 => {
            (color.primaries, color.transfer) = (data[0], data[1]);
            color.full_range = Some(data[3] != 0);
        }
        b"sRGB" => (color.primaries, color.transfer) = (1, 13),
        // The power that turns light into samples, times 100000.
        b"gAMA" => {
            color.transfer = match numbers.long(0) {
                45355..=45555 => 4,
                35614..=35814 => 5,
                38362..=38562 => 17,
                99900..=100_100 => 8,
                _ => return,
            }
        }
        _ => {}
    }
}

pub(super) fn read(data: &[u8]) -> Result<Image<'_>> {
    // The second one is for MNG, which QuickTime files can have.
    let (b"\x89PNG\r\n\x1a\n" | b"\x8aMNG\r\n\x1a\n", mut rest) =
        data.split_first_chunk::<8>().ok_or(Error::UnexpectedEnd)?
    else {
        return Err(Error::Invalid("the start of the image"));
    };
    let mut header = None;
    let mut packed = Cow::Borrowed(&[][..]);
    let mut palette = Box::new([[0, 0, 0, 255]; 256]);
    let mut hidden = None;
    // The later ones of these matter more.
    let mut colors = [None; 3];
    let mut is_damaged = false;
    loop {
        let Some((&[a, b, c, d], after)) = rest.split_first_chunk() else {
            is_damaged = true;
            break;
        };
        let size = u32::from_be_bytes([a, b, c, d]) as usize;
        let (name, after) = after.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let contents = match after.get(..size) {
            Some(contents) => contents,
            None => {
                is_damaged = true;
                after
            }
        };
        match name {
            b"IHDR" => header = Some(Header::new(contents)?),
            b"PLTE" => {
                for (color, &[red, green, blue]) in palette.iter_mut().zip(contents.as_chunks().0) {
                    *color = [red, green, blue, color[3]];
                }
            }
            b"tRNS" => match &header {
                None => return Err(MISSING),
                Some(Header { kind: 3, .. }) => {
                    for (color, &opacity) in palette.iter_mut().zip(contents) {
                        color[3] = opacity;
                    }
                }
                Some(_) => hidden = Some(contents),
            },
            b"IDAT" if packed.is_empty() => packed = Cow::Borrowed(contents),
            b"IDAT" => packed.to_mut().extend(contents),
            b"gAMA" => colors[0] = Some((name, contents)),
            b"sRGB" => colors[1] = Some((name, contents)),
            b"cICP" => colors[2] = Some((name, contents)),
            b"IEND" => break,
            _ => {}
        }
        // A checksum follows, which is not looked at.
        rest = after.get(size + 4..).unwrap_or_default();
    }
    let header = header.ok_or(MISSING)?;
    let (width, height) = header.size;
    let (channels, row_size) = (header.channels(), header.row_size(width));
    let needed = match header.is_interlaced {
        false => (row_size + 1) * height,
        true => PASSES
            .iter()
            .map(|&[left, top, right, down]| {
                let columns = width.saturating_sub(left).div_ceil(right);
                let rows = height.saturating_sub(top).div_ceil(down);
                match columns {
                    0 => 0,
                    _ => (header.row_size(columns) + 1) * rows,
                }
            })
            .sum(),
    };
    let mut unpacked = Vec::new();
    let result = inflate::unpack(inflate::skip_header(&packed)?, &mut unpacked, needed);
    if unpacked.len() < needed {
        check_found(unpacked.len(), needed).map_err(|error| result.err().unwrap_or(error))?;
        is_damaged = true;
    }
    unpacked.resize(needed, 0);
    let bytes = usize::from(header.bits).div_ceil(8);
    let store = match header.bits {
        16 => Store::Words {
            is_big: true,
            depth: 16,
        },
        _ if header.is_interlaced => Store::Packed(8),
        bits => Store::Packed(bits),
    };
    let mut rows = if header.is_interlaced {
        let (mut output, is_fine) = interlaced(&mut unpacked, &header);
        is_damaged |= !is_fine;
        if header.bits < 8 && header.kind == 0 {
            let factor = 255 / (255 >> (8 - header.bits));
            output.iter_mut().for_each(|value| *value *= factor);
        }
        Rows::new(output.into(), width * channels * bytes, store, channels)
    } else {
        is_damaged |= !restore_all(&mut unpacked, row_size, header.row_size(1));
        let rows = Rows::new(unpacked.into(), row_size + 1, store, channels);
        Rows { start: 1, ..rows }
    };
    if header.has_difference {
        let start = rows.start;
        for row in rows.data.to_mut().chunks_mut(rows.stride) {
            for pixel in row[start..].chunks_exact_mut(channels * bytes) {
                add_green(pixel);
            }
        }
    }
    if header.kind == 3 {
        rows.palette = Some(palette);
    }
    if let (Some(hidden), 0 | 2) = (hidden, header.kind)
        && header.bits >= 8
    {
        // It always has two bytes for each sample.
        let hidden: Vec<u8> = match bytes {
            1 => hidden.iter().skip(1).step_by(2).copied().collect(),
            _ => hidden.to_vec(),
        };
        if hidden.len() == channels * bytes {
            let data = add_opacity(&rows, header.size, &hidden);
            let order = rows.order;
            let stride = width * (channels + 1) * bytes;
            rows = Rows::new(data.into(), stride, store, channels + 1);
            rows.order = order;
        }
    }
    debug_assert!(header.kind != 2 || rows.order == Order::Rgb);
    let mut image = Image::new(header.size, rows);
    for (name, contents) in colors.iter().flatten() {
        color(name, contents, &mut image.color);
    }
    image.is_damaged = is_damaged;
    Ok(image)
}

fn add_green(pixel: &mut [u8]) {
    match *pixel {
        [red, green, blue] | [red, green, blue, _] => {
            pixel[0] = red.wrapping_add(green);
            pixel[2] = blue.wrapping_add(green);
        }
        [a, b, c, d, e, f, ..] => {
            let green = u16::from_be_bytes([c, d]);
            let [red, blue] = [[a, b], [e, f]]
                .map(|bytes| u16::from_be_bytes(bytes).wrapping_add(green).to_be_bytes());
            pixel[..2].copy_from_slice(&red);
            pixel[4..6].copy_from_slice(&blue);
        }
        _ => {}
    }
}
