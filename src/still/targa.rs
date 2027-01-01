//! Truevision Targa.

use super::{Image, Numbers, Order, Palette, Rows, Store, check_found, widen};
use crate::error::{Error, Result};
use crate::picture::check_size;

/// Repeats pixels, until there are `size` bytes, or fewer if there is not enough.
fn expand(mut data: &[u8], bytes: usize, size: usize) -> Vec<u8> {
    let mut output = Vec::new();
    while output.len() < size {
        let Some((&code, rest)) = data.split_first() else {
            break;
        };
        let count = usize::from(code & 127) + 1;
        let found = if code & 128 > 0 { 1 } else { count } * bytes;
        let Some((pixels, rest)) = rest.split_at_checked(found) else {
            break;
        };
        match code & 128 > 0 {
            true => (0..count).for_each(|_| output.extend(pixels)),
            false => output.extend(pixels),
        }
        data = rest;
    }
    output.truncate(size);
    output
}

fn read_palette(data: &[u8], first: usize, bits: u8) -> Result<Box<Palette>> {
    let mut palette = Box::new([[0, 0, 0, 255]; 256]);
    let colors = palette.iter_mut().skip(first);
    match bits {
        15 | 16 => {
            let pixels = data.as_chunks().0.iter();
            let bytes = widen(pixels.map(|&pair| u16::from_le_bytes(pair)), [5; 3]);
            for (color, &[red, green, blue]) in colors.zip(bytes.as_chunks().0) {
                *color = [red, green, blue, 255];
            }
        }
        24 => {
            for (color, &[blue, green, red]) in colors.zip(data.as_chunks().0) {
                *color = [red, green, blue, 255];
            }
        }
        32 => {
            for (color, &[blue, green, red, opacity]) in colors.zip(data.as_chunks().0) {
                *color = [red, green, blue, opacity];
            }
        }
        _ => return Err(Error::Unsupported("this size of a color")),
    }
    Ok(palette)
}

pub(super) fn read(data: &[u8]) -> Result<Image<'_>> {
    let &[name_size, has_palette, kind, ..] = data else {
        return Err(Error::UnexpectedEnd);
    };
    let numbers = Numbers {
        data,
        is_big: false,
    };
    let (width, height) = (numbers.short(12).into(), numbers.short(14).into());
    check_size(width, height)?;
    let [bits, flags] = numbers.bytes(16);
    let (colors, color_bits) = match has_palette {
        0 => (0, 0),
        _ => (usize::from(numbers.short(5)), numbers.bytes::<1>(7)[0]),
    };
    let is_gray = kind & 7 == 3;
    if kind & !8 > 3 || kind & 7 == 0 {
        return Err(Error::Unsupported("this kind of Targa image"));
    }
    let start = 18 + usize::from(name_size);
    let palette_size = colors * usize::from(color_bits).div_ceil(8);
    let pixels = data
        .get(start + palette_size..)
        .ok_or(Error::UnexpectedEnd)?;
    let (bytes, channels) = match bits {
        8 => (1, 1),
        15 | 16 => (2, 3),
        24 => (3, 3),
        32 => (4, 4),
        _ => return Err(Error::Unsupported("this number of bits per pixel")),
    };
    let size = width * height * bytes;
    let mut pixels = match kind & 8 {
        0 => pixels[..pixels.len().min(size)].to_vec(),
        _ => expand(pixels, bytes, size),
    };
    check_found(pixels.len(), size)?;
    let is_whole = pixels.len() == size;
    pixels.resize(size, 0);
    // Every second or every fourth row can come first, and then the others.
    let step = match flags >> 6 {
        1 => 2,
        2 | 3 => 4,
        _ => 1,
    };
    if step > 1 {
        let row_size = width * bytes;
        let mut sorted = vec![0; size];
        let places = (0..step).flat_map(|first| (first..height).step_by(step));
        // FFmpeg takes both bits for two rows.
        for (row, y) in pixels.chunks_exact(row_size).zip(places) {
            sorted[y * row_size..][..row_size].copy_from_slice(row);
        }
        pixels = sorted;
    }
    let is_mirrored = flags & 16 > 0;
    if is_mirrored {
        for row in pixels.chunks_exact_mut(width * bytes) {
            // This turns the bytes of each pixel around too.
            row.reverse();
            row.chunks_exact_mut(bytes).for_each(<[u8]>::reverse);
        }
    }
    let mut order = if bits == 8 { Order::Gray } else { Order::Bgr };
    if bytes == 2 {
        let words = pixels.as_chunks().0.iter();
        pixels = widen(words.map(|&pair| u16::from_le_bytes(pair)), [5; 3]);
        order = Order::Rgb;
    }
    let mut rows = Rows::new(pixels.into(), width * channels, Store::Packed(8), channels);
    rows.order = order;
    rows.is_upside_down = flags & 32 == 0;
    if bits == 8 && !is_gray {
        let colors = &data[start..start + palette_size];
        if colors.is_empty() {
            return Err(Error::Missing("the palette"));
        }
        rows.palette = Some(read_palette(colors, numbers.short(3).into(), color_bits)?);
    }
    let mut image = Image::new((width, height), rows);
    image.is_damaged = !is_whole;
    Ok(image)
}
