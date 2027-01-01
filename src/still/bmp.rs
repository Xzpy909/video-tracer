//! The bitmaps of Windows and OS/2, as whole files.

use super::{Image, Numbers, Order, Rows, Store, widen};
use crate::error::{Error, Result};
use crate::old::bitmap_runs;
use crate::picture::check_size;

const LAYOUT: Error = Error::Unsupported("this layout of pixels");

pub(super) fn read(data: &[u8]) -> Result<Image<'_>> {
    if !data.starts_with(b"BM") {
        return Err(Error::Invalid("the start of the image"));
    }
    let numbers = Numbers {
        data,
        is_big: false,
    };
    let start = numbers.long(10) as usize;
    let header = numbers.long(14) as usize;
    let (width, height, rest) = match header {
        // OS/2 version 1
        12 => (numbers.short(18).into(), numbers.short(20).into(), 22),
        40 | 52 | 56 | 64 | 108 | 124 => (numbers.long(18) as i32, numbers.long(22) as i32, 26),
        _ => return Err(Error::Unsupported("this size of a header")),
    };
    let is_upside_down = height > 0;
    let width = usize::try_from(width).map_err(|_| Error::Invalid("the size of the picture"))?;
    let height = height.unsigned_abs() as usize;
    check_size(width, height)?;
    let bits = numbers.short(rest + 2);
    let compression = if header == 12 { 0 } else { numbers.long(30) };
    let pixels = data.get(start..).ok_or(Error::UnexpectedEnd)?;
    let mut is_damaged = false;
    let mut rows = match (compression, bits) {
        (1, 8) | (2, 4) => {
            let (numbers, is_fine) = bitmap_runs(pixels, (width, height), bits);
            is_damaged = !is_fine;
            Rows::new(numbers.into(), width, Store::Packed(8), 1)
        }
        (0, 1 | 2 | 4 | 8 | 16 | 24 | 32) | (3, 16 | 32) => {
            let row_size = (width * usize::from(bits)).div_ceil(8);
            // Some files lack what makes the size of a row a multiple of four.
            let stride = match row_size.next_multiple_of(4) {
                stride if stride * height <= pixels.len() => stride,
                _ => row_size,
            };
            if stride * height > pixels.len() {
                return Err(Error::UnexpectedEnd);
            }
            let masks = [54, 58, 62].map(|at| numbers.long(at));
            match bits {
                16 => {
                    let sizes = match (compression, masks) {
                        (0, _) | (_, [0x7c00, 0x3e0, 0x1f]) => [5, 5, 5],
                        (_, [0xf800, 0x7e0, 0x1f]) => [5, 6, 5],
                        (_, [0xf00, 0xf0, 0xf]) => [4, 4, 4],
                        _ => return Err(LAYOUT),
                    };
                    let words = pixels.chunks_exact(stride).take(height).flat_map(|row| {
                        let words = row[..row_size].as_chunks().0.iter();
                        words.map(|&pair| u16::from_le_bytes(pair))
                    });
                    Rows::new(widen(words, sizes).into(), 3 * width, Store::Packed(8), 3)
                }
                24 => {
                    let rows = Rows::new(pixels.into(), stride, Store::Packed(8), 3);
                    Rows {
                        order: Order::Bgr,
                        ..rows
                    }
                }
                32 => {
                    // The places of red, green, blue and how opaque it is.
                    let places = match (compression, masks) {
                        (0, _) => [2, 1, 0, 3],
                        _ => {
                            let mut places = [0; 4];
                            for (place, mask) in places.iter_mut().zip(masks) {
                                *place = match mask.to_le_bytes() {
                                    [255, 0, 0, 0] => 0,
                                    [0, 255, 0, 0] => 1,
                                    [0, 0, 255, 0] => 2,
                                    [0, 0, 0, 255] => 3,
                                    _ => return Err(LAYOUT),
                                };
                            }
                            // The one that is left.
                            places[3] = (0..4)
                                .find(|place| !places[..3].contains(place))
                                .unwrap_or(3);
                            places
                        }
                    };
                    let pixels = pixels[..stride * height].as_chunks::<4>().0;
                    // Old programs leave zeros there, which should not hide the whole picture.
                    let is_told = compression == 0 || header > 52 && numbers.long(66) != 0;
                    let has_opacity = is_told && pixels.iter().any(|pixel| pixel[places[3]] > 0);
                    let channels = if has_opacity { 4 } else { 3 };
                    let bytes: Vec<u8> = pixels
                        .iter()
                        .flat_map(|pixel| places.iter().take(channels).map(|&at| pixel[at]))
                        .collect();
                    Rows::new(bytes.into(), channels * width, Store::Packed(8), channels)
                }
                _ => Rows::new(pixels.into(), stride, Store::Packed(bits as u8), 1),
            }
        }
        (4 | 5, _) => return Err(Error::Unsupported("JPEG and PNG in a bitmap")),
        _ => return Err(LAYOUT),
    };
    rows.is_upside_down = is_upside_down;
    if compression == 1 || compression == 2 {
        // The runs have the last row first, and are in order already.
        rows.is_upside_down = !is_upside_down;
    }
    if bits <= 8 {
        let first = 14 + header;
        let room = start.saturating_sub(first);
        let all = 1usize << bits;
        let count = match numbers.long(46) as usize {
            _ if header == 12 => all.min(room / 3),
            0 => all,
            count => count.min(all),
        };
        // OS/2 has three bytes for each color.
        let size = if header == 12 || room < 4 * count {
            3
        } else {
            4
        };
        let colors = data.get(first..first + size * count);
        let colors = colors.ok_or(Error::UnexpectedEnd)?;
        if room > 0 {
            let mut palette = Box::new([[0, 0, 0, 255]; 256]);
            for (color, bytes) in palette.iter_mut().zip(colors.chunks_exact(size)) {
                *color = [bytes[2], bytes[1], bytes[0], 255];
            }
            rows.palette = Some(palette);
        } else if bits < 8 {
            return Err(Error::Missing("the palette"));
        }
    }
    let mut image = Image::new((width, height), rows);
    image.is_damaged = is_damaged;
    Ok(image)
}
