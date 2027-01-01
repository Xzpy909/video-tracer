//! TrueMotion 1. A row has numbers that are added to each other from left to right, and the sum
//! is added to the row above. Each byte of the stream stands for up to four pairs of these
//! numbers.

use super::tables::{CHROMA, LARGE_CHROMA, LARGE_LUMA, LUMA, PAIRS};
use super::{read_header, show};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};

/// What a byte of the stream adds to luma or to chroma, up to four times. The lowest bit is set
/// for the last one, and the others are the number.
type Steps = [[u32; 4]; 256];

/// The kind of numbers, which pairs each byte stands for, and whether pixels have 24 bits.
type Key = (usize, usize, bool);

struct Tables {
    key: Key,
    /// For luma and for chroma.
    small: Box<[Steps; 2]>,
    /// For large differences.
    large: Box<[Steps; 2]>,
}

impl Tables {
    fn new(key: Key) -> Tables {
        let (kind, _, has_24_bits) = key;
        let halves = LUMA[kind].map(|step| step >> 1);
        Tables {
            key,
            small: make_steps(key, halves, CHROMA[kind], 1),
            large: match has_24_bits {
                true => make_steps(key, LARGE_LUMA[kind], LARGE_CHROMA[kind], 1),
                false => make_steps(key, halves, CHROMA[kind], 5),
            },
        }
    }
}

/// Finds what each pair adds to two pixels with 15 bits, or to a single one with 24 bits. Carries
/// from one color to the next belong to the format.
fn make_steps(
    (_, pairs, has_24_bits): Key,
    luma: [i16; 8],
    chroma: [i16; 8],
    factor: u32,
) -> Box<[Steps; 2]> {
    let times = |step: i16, factor: u32| (i32::from(step) as u32).wrapping_mul(factor);
    let luma_step = |first: i16, second: i16| match has_24_bits {
        true => times(first, 1).wrapping_add(times(second, 0x01_01_00)),
        false => {
            let gray = 1 | (1 << 5) | (1 << 10);
            times(first, gray).wrapping_add(times(second, gray << 16))
        }
    };
    let chroma_step = |red: i16, blue: i16| match has_24_bits {
        true => times(blue, 1).wrapping_add(times(red, 1 << 16)),
        false => {
            let both = times(blue, 1).wrapping_add(times(red, 1 << 10));
            both.wrapping_add(both << 16)
        }
    };
    let steps = |is_chroma: bool| {
        PAIRS[pairs].map(|pairs| {
            let count = pairs.iter().take_while(|&&pair| pair != 0xff).count();
            std::array::from_fn(|place| {
                let [first, second] = [pairs[place] >> 4 & 7, pairs[place] & 7].map(usize::from);
                let step = match is_chroma {
                    true => chroma_step(chroma[first], chroma[second]),
                    false => luma_step(luma[first], luma[second]),
                };
                (step.wrapping_mul(factor) << 1) | u32::from(place + 1 >= count)
            })
        })
    };
    Box::new([steps(false), steps(true)])
}

/// The bytes that stand for steps.
struct Stream<'a> {
    data: std::slice::Iter<'a, u8>,
    byte: usize,
    /// Which of its steps is next.
    place: usize,
}

impl Stream<'_> {
    #[inline(always)]
    fn next_byte(&mut self) -> Result<()> {
        self.byte = usize::from(*self.data.next().ok_or(Error::UnexpectedEnd)?);
        self.place = 0;
        Ok(())
    }

    /// The next step for luma, or for chroma if `kind` is 1.
    #[inline(always)]
    fn step(&mut self, tables: &Tables, kind: usize) -> Result<u32> {
        let step = tables.small[kind][self.byte][self.place & 3];
        self.place += 1;
        let mut sum = step >> 1;
        if step & 1 == 1 {
            self.next_byte()?;
            // After a 0 there is a large one, which adds to the same pixels.
            if self.byte == 0 {
                self.next_byte()?;
                let step = tables.large[kind][self.byte][0];
                self.place = 1;
                sum = sum.wrapping_add(step >> 1);
                if step & 1 == 1 {
                    self.next_byte()?;
                }
            }
        }
        Ok(sum)
    }
}

/// How the pixels of a picture are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    width: usize,
    height: usize,
    /// Each unit is one pixel with 24 bits, or two with 15.
    has_24_bits: bool,
}

impl Layout {
    /// Pixels always come four at a time, or two with 24 bits.
    fn units(self) -> usize {
        match self.has_24_bits {
            true => self.width,
            false => (self.width / 2).next_multiple_of(2),
        }
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    tables: Option<Tables>,
    last: Option<(Layout, Vec<u32>)>,
    is_damaged: bool,
}

/// Changes a picture. `changes` has a bit for each block that stays the same. `colors` tells
/// whether blocks have chroma for every second pair of columns and of rows.
fn draw(
    (layout, units): (Layout, &mut [u32]),
    tables: &Tables,
    changes: Option<(&[u8], usize)>,
    colors: [bool; 2],
    data: &[u8],
) -> Result<()> {
    let mut stream = Stream {
        data: data.iter(),
        byte: 0,
        place: 0,
    };
    stream.next_byte()?;
    let width = layout.units();
    let mut above = vec![0; width];
    for (y, row) in units.chunks_exact_mut(width).enumerate() {
        let has_chroma = y % 4 == 0 || y % 4 == 2 && colors[1];
        let mut sum = 0u32;
        let pairs = row.as_chunks_mut::<2>().0.iter_mut();
        for (block, (units, above)) in pairs.zip(above.as_chunks::<2>().0).enumerate() {
            let stays = changes.is_some_and(|(bits, stride)| {
                bits[y / 4 * stride + block / 8] >> (block % 8) & 1 == 1
            });
            if stays {
                sum = units[1].wrapping_sub(above[1]);
                continue;
            }
            for (place, (unit, above)) in units.iter_mut().zip(above).enumerate() {
                if has_chroma && (place == 0 || colors[0]) {
                    sum = sum.wrapping_add(stream.step(tables, 1)?);
                }
                sum = sum.wrapping_add(stream.step(tables, 0)?);
                *unit = above.wrapping_add(sum);
            }
        }
        above.copy_from_slice(row);
    }
    Ok(())
}

impl Decoder {
    /// Returns whether it is a key frame, and the result of drawing it.
    fn draw(&mut self, data: &[u8]) -> Result<(bool, Result<()>)> {
        let (header, rest) = read_header(data)?;
        let [compression, kind, pairs] = [0, 1, 2].map(|at| usize::from(header[at]));
        let [height, width] =
            [3, 5].map(|at| usize::from(u16::from_le_bytes([header[at], header[at + 1]])));
        let (version, header_kind, flags) = (header[9], header[10], header[11]);
        let is_key = match (version, header_kind) {
            (0 | 1, _) | (_, 0 | 1) => true,
            (_, 2 | 3) if flags & 0x20 > 0 => return Err(Error::Unsupported("sprites")),
            (_, 2 | 3) => flags & 0x10 > 0 || flags & 8 == 0,
            _ => return Err(Error::Invalid("the kind of header")),
        };
        let has_24_bits = match compression {
            0 => {
                // Nothing changes.
                self.last.as_ref().ok_or(Error::Missing("a key frame"))?;
                return Ok((false, Ok(())));
            }
            1..=8 => false,
            10 | 12 | 14 | 16 => true,
            _ => return Err(Error::Unsupported("this kind of compression")),
        };
        let pairs = match pairs {
            _ if compression % 2 == 1 && header_kind > 0 => 0,
            1..=3 => pairs - 1,
            _ => return Err(Error::Invalid("the table")),
        };
        if kind >= LUMA.len() {
            return Err(Error::Invalid("the table"));
        }
        let layout = Layout {
            width: if has_24_bits { width / 2 } else { width },
            height,
            has_24_bits,
        };
        check_size(layout.width, height)?;
        if !layout.width.is_multiple_of(2) || !height.is_multiple_of(4) {
            return Err(Error::Unsupported("sizes that do not fit the blocks"));
        }

        // There is a bit for each block, even where it is not needed.
        let units = layout.units();
        let stride = match has_24_bits {
            true => layout.width / 2,
            false => layout.width / 4,
        }
        .div_ceil(8);
        let (changes, rest) = match is_key {
            true => (&[][..], rest),
            false => rest
                .split_at_checked(stride * (height / 4))
                .ok_or(Error::UnexpectedEnd)?,
        };
        if units > 16 * stride {
            return Err(Error::Unsupported("sizes that do not fit the blocks"));
        }
        // Each byte stands for no more than four units.
        if is_key && rest.len() < units * height / 16 {
            return Err(Error::UnexpectedEnd);
        }
        let key = (kind, pairs, has_24_bits);
        if self.tables.as_ref().is_none_or(|tables| tables.key != key) {
            self.tables = Some(Tables::new(key));
        }
        let tables = self.tables.as_ref().unwrap();
        let picture = match &mut self.last {
            Some((old, units)) if *old == layout => units,
            _ if !is_key => return Err(Error::Missing("a key frame")),
            last => &mut last.insert((layout, vec![0; units * height])).1,
        };
        let shape = (compression - 1) / 2 % 4;
        let result = draw(
            (layout, picture),
            tables,
            (!is_key).then_some((changes, stride)),
            [shape >= 2, shape % 2 == 1],
            rest,
        );
        Ok((is_key, result))
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let drawn = self.draw(data);
        if drawn.is_err() {
            self.is_damaged = true;
        }
        let (is_key, result) = drawn?;
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let Some((layout, units)) = &self.last else {
            return result;
        };
        let (width, height) = (layout.width, layout.height);
        let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, 0)?;
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            let rows = plane.samples.chunks_exact_mut(width);
            for (row, units) in rows.zip(units.chunks_exact(layout.units())) {
                if layout.has_24_bits {
                    let shift = [8, 0, 16][index];
                    for (sample, unit) in row.iter_mut().zip(units) {
                        *sample = (unit >> shift) as u8;
                    }
                    continue;
                }
                let shift = [5, 0, 10][index];
                for (samples, unit) in row.as_chunks_mut::<2>().0.iter_mut().zip(units) {
                    *samples = [0, 16].map(|pixel| {
                        let value = unit >> (pixel + shift) & 31;
                        ((value << 3) | (value >> 2)) as u8
                    });
                }
            }
        }
        // With 24 bits there are half as many pixels in a row.
        let aspect = layout.has_24_bits.then_some((2, 1));
        let flags = (is_key, self.is_damaged);
        show(picture, aspect, timestamp, flags, output);
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.is_damaged = false;
    }
}
