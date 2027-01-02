//! Pictures without a transform. Each sample is the difference from the one before, and later from
//! the same one in the last picture.

use crate::error::{Error, Result};
use crate::picture::{ChromaFormat, Picture};

/// The byte that tells that the next four are repeated.
const REPEAT: u8 = 0x77;

/// Where the bytes of a picture go, in the order of the data.
struct Places {
    width: usize,
    height: usize,
    is_rgb: bool,
}

impl Places {
    /// How many bytes there are.
    fn count(&self) -> usize {
        match self.is_rgb {
            true => 3 * self.width * self.height,
            false => self.width * self.height / 4 * 6,
        }
    }

    /// The plane of a byte and the sample there.
    #[inline(always)]
    fn find(&self, number: usize) -> (usize, usize) {
        let Places { width, height, .. } = *self;
        if self.is_rgb {
            let (x, y) = (number / 3 % width, height - 1 - number / 3 / width);
            // Blue, green and red.
            return ([1, 0, 2][number % 3], y * width + x);
        }
        // Four samples of luma in two rows, and one of each other plane.
        let (group, part) = (number / 6, number % 6);
        let (x, y) = (group % (width / 2), group / (width / 2));
        match part {
            0..4 => (
                0,
                (height - 1 - 2 * y - part / 2) * width + 2 * x + part % 2,
            ),
            _ => (part - 3, (height / 2 - 1 - y) * (width / 2) + x),
        }
    }
}

pub(super) fn read(
    data: &[u8],
    (width, height): (usize, usize),
    is_rgb: bool,
    last: Option<&Picture<u8>>,
) -> Result<(Picture<u8>, Result<()>)> {
    if !is_rgb && (width % 2 > 0 || height % 2 > 0) {
        return Err(Error::Invalid("the size of the picture"));
    }
    let places = Places {
        width,
        height,
        is_rgb,
    };
    let count = places.count();
    let Some(last) = last else {
        let chroma = match is_rgb {
            true => ChromaFormat::Yuv444,
            false => ChromaFormat::Yuv420,
        };
        let mut picture = Picture::tight(width, height, chroma, 3, 0)?;
        let group = if is_rgb { 3 } else { 6 };
        let mut before = [0u8; 6];
        for number in 0..count {
            let (plane, place) = places.find(number);
            let sample = &mut before[number % group];
            *sample = sample.wrapping_add(data.get(number).copied().unwrap_or(0));
            picture.planes[plane].samples[place] = *sample;
        }
        let result = match data.len() < count {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        };
        return Ok((picture, result));
    };
    if (last.planes[0].width, last.planes[0].samples.len()) != (width, width * height) {
        return Err(Error::Invalid("the size of the picture changes"));
    }
    let mut picture = last.clone();
    let (mut data, mut number) = (data, 0);
    while number < count && !data.is_empty() {
        let mut times = 1;
        if let [low, middle, high, REPEAT, rest @ ..] = data {
            times = u32::from_le_bytes([*low, *middle, *high, 0]);
            data = rest;
        }
        let fill = [0, 1, 2, 3].map(|place| data.get(place).copied().unwrap_or(0));
        data = data.get(4..).unwrap_or_default();
        if fill == [0; 4] {
            number += 4 * times as usize;
            continue;
        }
        for byte in fill.iter().cycle().take(4 * times as usize) {
            if number == count {
                break;
            }
            let (plane, place) = places.find(number);
            let sample = &mut picture.planes[plane].samples[place];
            *sample = sample.wrapping_add(*byte);
            number += 1;
        }
    }
    Ok((picture, Ok(())))
}
