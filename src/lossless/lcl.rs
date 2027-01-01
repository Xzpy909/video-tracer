//! LCL, the LossLess Codec Library, which has two formats. One packs the picture as zlib does, and
//! MSZH in a simpler way.

use super::{Lossless, Read, rgb, turn_over, yuv};
use crate::error::{Error, Result};
use crate::frame::FrameInfo;
use crate::inflate::{copy, inflate};
use crate::picture::{ChromaFormat, Picture};

/// How the samples of a picture are mixed. In each group, all bytes of one color have the same
/// number: 0 for Y, 1 for Cb, 2 for Cr, and 3 for Y in the row above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Rgb,
    Yuv(ChromaFormat, &'static [u8]),
}

impl Layout {
    fn new(number: u8) -> Result<Layout> {
        Ok(match number {
            0 => Layout::Yuv(ChromaFormat::Yuv444, &[0, 1, 2]),
            1 => Layout::Yuv(ChromaFormat::Yuv422, &[0, 0, 0, 0, 1, 1, 2, 2]),
            2 => Layout::Rgb,
            3 => Layout::Yuv(ChromaFormat::Yuv411, &[0, 0, 0, 0, 1, 2]),
            4 => Layout::Yuv(ChromaFormat::Yuv422, &[0, 0, 1, 2]),
            5 => Layout::Yuv(ChromaFormat::Yuv420, &[0, 0, 3, 3, 1, 2]),
            _ => return Err(Error::Unsupported("this kind of samples")),
        })
    }

    /// How many pixels a group has in each direction.
    fn group(self) -> (usize, usize) {
        match self {
            Layout::Rgb => (1, 1),
            Layout::Yuv(_, numbers) => (
                numbers.iter().filter(|&&number| number == 0).count(),
                1 + usize::from(numbers.contains(&3)),
            ),
        }
    }

    /// How many bytes come in a row, or in two if they are mixed. `is_wide` is for RGB, where
    /// each row can have a few bytes more.
    fn row(self, width: usize, is_wide: bool) -> usize {
        match self {
            Layout::Rgb if is_wide => (3 * width).next_multiple_of(4),
            Layout::Rgb => 3 * width,
            Layout::Yuv(_, numbers) => width / self.group().0 * numbers.len(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Setup {
    layout: Layout,
    compression: i8,
    /// The picture is in two parts, so that two threads can work on it.
    has_halves: bool,
    /// Samples are stored as the difference to the one before.
    has_differences: bool,
}

/// `IS_ZLIB` tells which one of the two formats it is.
#[derive(Default)]
pub(crate) struct Lcl<const IS_ZLIB: bool> {
    setup: Option<Setup>,
}

/// Unpacks up to `most` bytes of MSZH. They are copied four at a time.
fn unpack(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut data = data.iter().copied();
    let mut take = || data.next().ok_or(Error::UnexpectedEnd);
    while output.len() < most {
        let Ok(kinds) = take() else {
            break;
        };
        for bit in (0..8).rev() {
            if output.len() >= most {
                break;
            }
            let Ok(first) = take() else {
                return Ok(output);
            };
            if kinds >> bit & 1 == 0 {
                output.extend([first, take()?, take()?, take()?]);
                continue;
            }
            let number = usize::from(u16::from_le_bytes([first, take()?]));
            let (distance, count) = (number & 0x7ff, 4 * (number >> 11) + 4);
            if distance == 0 {
                return Err(Error::Invalid("a copy from nowhere"));
            }
            let count = count.min(most - output.len());
            copy(&mut output, distance, count)?;
        }
    }
    Ok(output)
}

/// Samples were stored as the difference to the one before in the same row. This turns them back.
fn add_up(data: &mut [u8], layout: Layout, row: usize) {
    for row in data.chunks_exact_mut(row) {
        match layout {
            Layout::Yuv(_, numbers) if numbers.len() > 3 => {
                let mut last = [0u8; 4];
                for (byte, &number) in row.iter_mut().zip(numbers.iter().cycle()) {
                    let last = &mut last[usize::from(number)];
                    *last = last.wrapping_sub(*byte);
                    *byte = *last;
                }
            }
            _ => {
                // The last two are a single number. The first pixel is stored as it is.
                let mut pixels = row.as_chunks_mut::<3>().0.iter_mut();
                let Some(&mut [mut a, b, c]) = pixels.next() else {
                    continue;
                };
                let mut both = u16::from_le_bytes([b, c]);
                for pixel in pixels {
                    a = a.wrapping_sub(pixel[0]);
                    both = both.wrapping_sub(u16::from_le_bytes([pixel[1], pixel[2]]));
                    let [b, c] = both.to_le_bytes();
                    *pixel = [a, b, c];
                }
            }
        }
    }
}

/// Takes the groups apart. The last row comes first.
fn take_apart(
    data: &[u8],
    layout: Layout,
    row: usize,
    (width, height): (usize, usize),
) -> Result<Picture<u8>> {
    let Layout::Yuv(chroma, numbers) = layout else {
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, 0)?;
        for (y, row) in data.chunks_exact(row).take(height).enumerate() {
            for (x, &pixel) in row.as_chunks::<3>().0.iter().take(width).enumerate() {
                let [blue, green, red] = pixel;
                for (plane, sample) in picture.planes.iter_mut().zip([green, blue, red]) {
                    plane.samples[y * width + x] = sample;
                }
            }
        }
        turn_over(&mut picture);
        return Ok(picture);
    };
    // Some columns on the right are left out if they make no whole group.
    let (across, down) = layout.group();
    let whole = width / across * across;
    if whole == 0 {
        return Err(Error::Unsupported("such a narrow picture"));
    }
    let mut picture = Picture::tight(width, height, chroma, 3, 0x80)?;
    let counts = [0, 1, 2, 3].map(|n| numbers.iter().filter(|&&number| number == n).count());
    for (y, row) in data.chunks_exact(row).take(height / down).enumerate() {
        for (x, group) in row.chunks_exact(numbers.len()).enumerate() {
            let mut group = group.iter().copied();
            // The row that is above comes second, as the last one is the first.
            let mut store = |plane: usize, y: usize, count: usize, middle: u8| {
                let plane = &mut picture.planes[plane];
                let start = y * plane.width + x * count;
                let samples = &mut plane.samples[start..start + count];
                (samples.iter_mut().zip(&mut group)).for_each(|(sample, b)| *sample = b ^ middle);
            };
            store(0, down * y, counts[0], 0);
            if counts[3] > 0 {
                store(0, down * y + 1, counts[3], 0);
            }
            store(1, y, counts[1], 0x80);
            store(2, y, counts[2], 0x80);
        }
    }
    if whole < width {
        for plane in &mut picture.planes {
            let whole = whole * plane.width / width;
            for row in plane.samples.chunks_exact_mut(plane.width) {
                let last = row[whole - 1];
                row[whole..].fill(last);
            }
        }
    }
    turn_over(&mut picture);
    Ok(picture)
}

impl<const IS_ZLIB: bool> Lcl<IS_ZLIB> {
    /// Unpacks the bytes of a picture.
    fn unpack(data: &[u8], most: usize) -> Result<Vec<u8>> {
        match IS_ZLIB {
            true => inflate(data, most),
            false => unpack(data, most),
        }
    }
}

impl<const IS_ZLIB: bool> Lossless for Lcl<IS_ZLIB> {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let Some(&[layout, compression, flags, _]) = config.get(4..).and_then(<[u8]>::first_chunk)
        else {
            return Err(Error::UnexpectedEnd);
        };
        let compression = compression as i8;
        let is_known = match IS_ZLIB {
            true => (-1..=9).contains(&compression),
            false => (0..=1).contains(&compression),
        };
        if !is_known {
            return Err(Error::Unsupported("this kind of compression"));
        }
        self.setup = Some(Setup {
            layout: Layout::new(layout)?,
            compression,
            has_halves: flags & 1 > 0,
            has_differences: IS_ZLIB && flags & 4 > 0,
        });
        Ok(())
    }

    fn read(&self, data: &[u8], size: (usize, usize), info: &mut FrameInfo) -> Result<Read> {
        let setup = self.setup.ok_or(Error::Missing("the configuration"))?;
        let layout = setup.layout;
        let (width, height) = size;
        if let Layout::Yuv(chroma @ (ChromaFormat::Yuv420 | ChromaFormat::Yuv422), numbers) = layout
            && numbers.len() < 8
        {
            yuv(size, chroma)?;
        }
        let rows = height / layout.group().1;
        let whole = rows * layout.row(width, true);
        // If it would not get smaller, the picture is stored as it is.
        let is_plain = match (IS_ZLIB, layout) {
            (true, _) => {
                let size = rows * layout.row(width, false);
                setup.compression == -1 && layout == Layout::Rgb && data.len() == size
            }
            (_, Layout::Rgb | Layout::Yuv(ChromaFormat::Yuv444, _)) if data.len() == whole => true,
            _ => setup.compression == 1,
        };
        let mut bytes = if is_plain {
            data.to_vec()
        } else if setup.has_halves {
            let (sizes, data) = data.split_first_chunk::<8>().ok_or(Error::UnexpectedEnd)?;
            let [packed, half] = [0, 4].map(|at| {
                let bytes = sizes[at..].first_chunk().unwrap();
                u32::from_le_bytes(*bytes) as usize
            });
            if half > whole {
                return Err(Error::Invalid("the size of a half"));
            }
            let (first, second) = data.split_at_checked(packed).ok_or(Error::UnexpectedEnd)?;
            let mut bytes = Self::unpack(first, half)?;
            bytes.resize(half, 0);
            bytes.extend(Self::unpack(second, whole - half)?);
            bytes
        } else {
            Self::unpack(data, whole)?
        };
        // RGB sometimes has nothing between the rows.
        let row = layout.row(width, bytes.len() >= whole);
        let needed = rows * row;
        // MSZH leaves out the last two bytes if they are less than four.
        if bytes.len() + 2 < needed {
            return Err(Error::UnexpectedEnd);
        }
        bytes.resize(needed, 0);
        if setup.has_differences {
            add_up(&mut bytes, layout, row);
        }
        if layout == Layout::Rgb {
            info.color = rgb();
        }
        Ok((take_apart(&bytes, layout, row, size)?, Ok(())))
    }
}
