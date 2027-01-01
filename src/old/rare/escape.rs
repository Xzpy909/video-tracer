//! Escape 124 and 130, from games. Both put small blocks over the last picture.

use super::*;
use crate::picture::ChromaFormat;

/// A block of 2x2 pixels.
type Small = [u16; 4];

/// The small blocks of a list, which a number with `bits` bits chooses from.
#[derive(Default)]
struct List {
    bits: u32,
    blocks: Vec<Small>,
}

/// Escape 124, with blocks of 8x8 pixels.
#[derive(Default)]
pub(crate) struct Escape124 {
    /// The second list has its own blocks for each block of the picture.
    lists: [List; 3],
}

/// How many of the blocks with 2x2 pixels from the front are left out before one that is not.
fn read_skips(bits: &mut LowBits) -> usize {
    let mut count = 0;
    for (size, most) in [(1, 1), (3, 8), (7, 135), (12, usize::MAX)] {
        count += bits.take(size) as usize;
        if count < most {
            break;
        }
    }
    count
}

/// The small blocks that a mask chooses, by rows. The mask has them by quarters of the block.
fn chosen(mask: u32) -> impl Iterator<Item = usize> {
    let bit = |at: usize| at & 9 | at >> 1 & 2 | at << 1 & 4;
    (0..16).filter(move |&at| mask >> bit(at) & 1 == 1)
}

impl Escape124 {
    /// Reads the lists that are new.
    fn read_lists(&mut self, bits: &mut LowBits, flags: u32, count: usize) -> Result<()> {
        for (index, list) in self.lists.iter_mut().enumerate() {
            if flags >> (17 + index) & 1 == 0 {
                continue;
            }
            *list = List::default();
            let (size, length) = if index == 2 {
                let length = bits.take(20) as usize;
                let last = length
                    .checked_sub(1)
                    .ok_or(Error::Invalid("an empty list"))?;
                (last.max(1).ilog2() + 1, length)
            } else {
                let size = bits.take(4);
                (size, if index == 1 { count } else { 1 } << size)
            };
            if bits.position + 34 * length > 8 * bits.data.len() {
                return Err(Error::UnexpectedEnd);
            }
            let blocks = (0..length).map(|_| {
                let mask = bits.take(4);
                let colors = [bits.take(15) as u16, bits.take(15) as u16];
                std::array::from_fn(|at| colors[(mask >> at & 1) as usize])
            });
            *list = List {
                bits: size,
                blocks: blocks.collect(),
            };
        }
        Ok(())
    }

    /// Reads which small block comes next. `list` is the one to take it from, which can change.
    fn read(&self, bits: &mut LowBits, list: &mut usize, number: usize) -> Small {
        if bits.take(1) == 1 {
            *list = [[2, 1], [0, 2], [1, 0]][*list][bits.take(1) as usize];
        }
        let List { bits: size, blocks } = &self.lists[*list];
        let mut block = bits.take(*size) as usize;
        if *list == 1 {
            block += number << size;
        }
        blocks.get(block).copied().unwrap_or_default()
    }
}

impl Draw for Escape124 {
    const BLOCK: usize = 8;
    const IS_QUICKTIME: bool = false;
    const USUAL_BITS: u16 = 16;

    fn pixels(_: u16) -> Option<Pixels> {
        Some(Pixels::Bits15)
    }

    fn has_picture(&self, data: &[u8]) -> bool {
        !data.is_empty()
    }

    fn draw(
        &mut self,
        data: &[u8],
        canvas: &mut Canvas,
        (width, height): (usize, usize),
        _: u16,
    ) -> Result<IsWhole> {
        let (header, _) = data.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        let flags = u32::from_le_bytes(*header);
        if flags & 0x114 == 0 || flags & 0x780_0000 == 0 {
            // The last picture stays.
            return Ok(false);
        }
        let bits = &mut LowBits::new(data);
        // The size of the packet comes after the flags.
        bits.position = 64;
        let (across, down) = (width / 8, height / 8);
        self.read_lists(bits, flags, across * down)?;
        let (mut list, mut skips, mut is_whole) = (1, None, true);
        for number in 0..across * down {
            if bits.position >= 8 * data.len() {
                // The rest stays.
                is_whole = false;
                break;
            }
            let count = skips.take().unwrap_or_else(|| read_skips(bits));
            if count > 0 {
                skips = Some(count - 1);
                is_whole = false;
                continue;
            }
            let (left, top) = (number % across * 8, number / across * 8);
            let mut drawn = 0;
            let mut draw = |at: usize, block: Small| {
                let (x, y) = (at % 4 * 2, at / 4 * 2);
                for (row, pixels) in block.as_chunks::<2>().0.iter().enumerate() {
                    let places = &mut canvas.row(top + y + row)[left + x..][..2];
                    places.copy_from_slice(&pixels.map(u32::from));
                }
                drawn |= 1 << at;
            };
            // First blocks for several places, then different ones.
            let mut all = 0;
            while bits.take(1) == 0 {
                bits.check()?;
                let block = self.read(bits, &mut list, number);
                let mask = bits.take(16);
                all |= mask;
                chosen(mask).for_each(|at| draw(at, block));
            }
            if bits.take(1) == 0 {
                let whole = bits.take(4);
                for quarter in 0..4 {
                    let mask = match whole >> quarter & 1 {
                        1 => 15,
                        _ => bits.take(4),
                    };
                    all ^= mask << (4 * quarter);
                }
                for at in chosen(all) {
                    draw(at, self.read(bits, &mut list, number));
                }
            } else if flags >> 16 & 1 == 1 {
                while bits.take(1) == 0 {
                    bits.check()?;
                    let block = self.read(bits, &mut list, number);
                    draw(bits.take(4) as usize, block);
                }
            }
            is_whole &= drawn == 0xffff;
        }
        bits.check()?;
        Ok(is_whole)
    }
}

/// How much larger or smaller than the average the luma of each pixel is.
#[rustfmt::skip]
const SIGNS: [[i32; 4]; 54] = [
    [0, 0, 0, 0],
    [-1, 1, 0, 0],
    [1, -1, 0, 0],
    [-1, 0, 1, 0],
    [-1, 1, 1, 0],
    [0, -1, 1, 0],
    [1, -1, 1, 0],
    [-1, -1, 1, 0],
    [1, 0, -1, 0],
    [0, 1, -1, 0],
    [1, 1, -1, 0],
    [-1, 1, -1, 0],
    [1, -1, -1, 0],
    [-1, 0, 0, 1],
    [-1, 1, 0, 1],
    [0, -1, 0, 1],
    [0, 0, 0, 0],
    [1, -1, 0, 1],
    [-1, -1, 0, 1],
    [-1, 0, 1, 1],
    [-1, 1, 1, 1],
    [0, -1, 1, 1],
    [1, -1, 1, 1],
    [-1, -1, 1, 1],
    [0, 0, -1, 1],
    [1, 0, -1, 1],
    [-1, 0, -1, 1],
    [0, 1, -1, 1],
    [1, 1, -1, 1],
    [-1, 1, -1, 1],
    [0, -1, -1, 1],
    [1, -1, -1, 1],
    [0, 0, 0, 0],
    [-1, -1, -1, 1],
    [1, 0, 0, -1],
    [0, 1, 0, -1],
    [1, 1, 0, -1],
    [-1, 1, 0, -1],
    [1, -1, 0, -1],
    [0, 0, 1, -1],
    [1, 0, 1, -1],
    [-1, 0, 1, -1],
    [0, 1, 1, -1],
    [1, 1, 1, -1],
    [-1, 1, 1, -1],
    [0, -1, 1, -1],
    [1, -1, 1, -1],
    [-1, -1, 1, -1],
    [0, 0, 0, 0],
    [1, 0, -1, -1],
    [0, 1, -1, -1],
    [1, 1, -1, -1],
    [-1, 1, -1, -1],
    [1, -1, -1, -1],
];

/// What [`SIGNS`] is multiplied with.
const DISTANCES: [i32; 4] = [2, 4, 10, 20];

const CHROMA: [u8; 32] = [
    20, 28, 36, 44, 52, 60, 68, 76, 84, 92, 100, 106, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    150, 156, 164, 172, 180, 188, 196, 204, 212, 220, 228,
];

/// Small steps of Cb and Cr.
const STEPS: [[u8; 2]; 8] = [
    [1, 0],
    [1, 1],
    [0, 1],
    [31, 1],
    [31, 0],
    [31, 31],
    [0, 31],
    [1, 31],
];

/// Escape 130, with blocks of 2x2 pixels that have luma, Cb and Cr.
#[derive(Default)]
pub(crate) struct Escape130 {
    /// The average luma of each block.
    averages: Vec<u8>,
}

/// How many blocks stay as they are before one that changes.
fn read_kept(bits: &mut LowBits) -> Result<usize> {
    if bits.take(1) == 1 {
        return Ok(0);
    }
    let mut before = 0;
    for size in [3, 8, 15] {
        let count = bits.take(size) as usize;
        if count > 0 {
            return Ok(before + count);
        }
        before += (1 << size) - 1;
    }
    Err(Error::Invalid("the number of blocks that stay"))
}

impl Change for Escape130 {
    fn start(&mut self, (width, height): (usize, usize)) -> Result<Picture<u8>> {
        if width % 2 != 0 || height % 2 != 0 {
            return Err(Error::Invalid("the size of the video"));
        }
        self.averages = vec![0; width * height / 4];
        let mut picture = Picture::new(width, height, ChromaFormat::Yuv420, 3, 16)?;
        picture.planes[0].samples.fill(0);
        Ok(picture)
    }

    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        (width, _): (usize, usize),
    ) -> Result<IsWhole> {
        let bits = &mut LowBits::new(data);
        bits.position = 128;
        let [luma, blue, red] = &mut picture.planes[..] else {
            unreachable!("there are three planes");
        };
        let (mut kept, mut is_whole) = (None, true);
        // What the block before has.
        let (mut shades, mut average, mut colors) = ([0; 4], 0, [16; 2]);
        for (number, last) in self.averages.iter_mut().enumerate() {
            bits.check()?;
            let count = match kept.take() {
                Some(count) => count,
                None => read_kept(bits)?,
            };
            let (x, y) = (number % (width / 2) * 2, number / (width / 2) * 2);
            let places = [0, 1, width, width + 1].map(|at| y * width + x + at);
            if count > 0 {
                shades = places.map(|at| luma.samples[at]);
                average = *last;
                colors = [blue.samples[number], red.samples[number]];
                kept = Some(count - 1);
                is_whole = false;
                continue;
            }
            if bits.take(1) == 1 {
                let signs = bits.take(6) as usize;
                let distance = DISTANCES[bits.take(2) as usize];
                average = 2 * bits.take(5) as u8;
                let signs = SIGNS.get(signs).copied().unwrap_or_default();
                shades =
                    signs.map(|sign| (i32::from(average) + sign * distance).clamp(0, 63) as u8);
            } else if bits.take(1) == 1 {
                average = if bits.take(1) == 1 {
                    bits.take(6) as u8
                } else {
                    let step = bits.take(3) as u8;
                    // From -4 to 4 without 0.
                    (average + 60 + step + u8::from(step > 3)) & 63
                };
                shades = [average; 4];
            }
            if bits.take(1) == 1 {
                colors = if bits.take(1) == 1 {
                    [bits.take(5) as u8, bits.take(5) as u8]
                } else {
                    let [first, second] = STEPS[bits.take(3) as usize];
                    [(colors[0] + first) & 31, (colors[1] + second) & 31]
                };
            }
            *last = average;
            places
                .iter()
                .zip(shades)
                .for_each(|(&at, shade)| luma.samples[at] = shade);
            [blue.samples[number], red.samples[number]] = colors;
        }
        bits.check()?;
        Ok(is_whole)
    }

    fn finish(&self, picture: &Picture<u8>) -> Picture<u8> {
        let mut picture = picture.clone();
        for (index, plane) in picture.planes.iter_mut().enumerate() {
            for sample in &mut plane.samples {
                *sample = match index {
                    0 => *sample << 2,
                    _ => CHROMA[usize::from(*sample & 31)],
                };
            }
        }
        picture
    }
}
