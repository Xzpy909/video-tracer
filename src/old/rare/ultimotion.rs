//! IBM UltiMotion. A block of 8x8 pixels has four parts, and each one can stay as it is, have up to
//! four shades in a direction, or one of two shades for each pixel.

use super::*;
use crate::picture::ChromaFormat;

/// Which of four shades each pixel has, for each direction. The last one is for quarters.
const DIRECTIONS: [[usize; 16]; 9] = [
    [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3],
    [1, 2, 3, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 0, 1, 2],
    [1, 2, 3, 3, 1, 2, 2, 3, 0, 1, 1, 2, 0, 0, 1, 2],
    [2, 3, 3, 3, 1, 2, 2, 3, 0, 1, 1, 2, 0, 0, 0, 1],
    [3, 3, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1, 0, 0, 0, 0],
    [3, 3, 3, 2, 3, 2, 2, 1, 2, 1, 1, 0, 1, 0, 0, 0],
    [3, 3, 2, 2, 3, 2, 1, 1, 2, 2, 1, 0, 1, 1, 0, 0],
    [3, 3, 2, 1, 3, 2, 1, 0, 3, 2, 1, 0, 2, 1, 0, 0],
    [0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3],
];

/// Shades that are often next to each other: how much larger than the first one the others are.
const STEPS: [[u8; 3]; 91] = [
    [1, 1, 2],
    [1, 2, 3],
    [2, 3, 4],
    [1, 3, 4],
    [1, 2, 4],
    [2, 3, 5],
    [2, 4, 5],
    [1, 4, 5],
    [1, 3, 5],
    [2, 4, 6],
    [3, 5, 6],
    [1, 5, 6],
    [1, 3, 6],
    [6, 6, 6],
    [0, 6, 6],
    [0, 0, 6],
    [3, 4, 7],
    [3, 6, 7],
    [1, 6, 7],
    [1, 4, 7],
    [3, 5, 8],
    [4, 6, 8],
    [2, 6, 8],
    [2, 4, 8],
    [8, 8, 8],
    [0, 8, 8],
    [0, 0, 8],
    [4, 7, 11],
    [5, 9, 11],
    [2, 9, 11],
    [2, 6, 11],
    [11, 11, 11],
    [0, 11, 11],
    [0, 0, 11],
    [5, 9, 14],
    [7, 11, 14],
    [3, 11, 14],
    [3, 7, 14],
    [14, 14, 14],
    [0, 14, 14],
    [0, 0, 14],
    [6, 11, 17],
    [8, 13, 17],
    [4, 13, 17],
    [4, 9, 17],
    [17, 17, 17],
    [0, 17, 17],
    [0, 0, 17],
    [7, 13, 20],
    [10, 15, 20],
    [5, 15, 20],
    [5, 10, 20],
    [20, 20, 20],
    [0, 20, 20],
    [0, 0, 20],
    [11, 18, 23],
    [5, 18, 23],
    [5, 12, 23],
    [23, 23, 23],
    [0, 23, 23],
    [0, 0, 23],
    [13, 20, 26],
    [6, 20, 26],
    [6, 13, 26],
    [26, 26, 26],
    [0, 26, 26],
    [0, 0, 26],
    [14, 22, 29],
    [7, 22, 29],
    [7, 15, 29],
    [29, 29, 29],
    [0, 29, 29],
    [0, 0, 29],
    [16, 24, 32],
    [8, 24, 32],
    [8, 16, 32],
    [32, 32, 32],
    [0, 32, 32],
    [0, 0, 32],
    [35, 35, 35],
    [0, 35, 35],
    [0, 0, 35],
    [18, 27, 36],
    [9, 27, 36],
    [9, 18, 36],
    [40, 40, 40],
    [0, 40, 40],
    [0, 0, 40],
    [46, 46, 46],
    [0, 46, 46],
    [0, 0, 46],
];

const LUMA: [u8; 64] = [
    0x10, 0x13, 0x17, 0x1A, 0x1E, 0x21, 0x25, 0x28, 0x2C, 0x2F, 0x33, 0x36, 0x3A, 0x3D, 0x41, 0x44,
    0x48, 0x4B, 0x4F, 0x52, 0x56, 0x59, 0x5C, 0x60, 0x63, 0x67, 0x6A, 0x6E, 0x71, 0x75, 0x78, 0x7C,
    0x7F, 0x83, 0x86, 0x8A, 0x8D, 0x91, 0x94, 0x98, 0x9B, 0x9F, 0xA2, 0xA5, 0xA9, 0xAC, 0xB0, 0xB3,
    0xB7, 0xBA, 0xBE, 0xC1, 0xC5, 0xC8, 0xCC, 0xCF, 0xD3, 0xD6, 0xDA, 0xDD, 0xE1, 0xE4, 0xE8, 0xEB,
];

const CHROMA: [u8; 16] = [
    0x60, 0x67, 0x6D, 0x73, 0x7A, 0x80, 0x86, 0x8D, 0x93, 0x99, 0xA0, 0xA6, 0xAC, 0xB3, 0xB9, 0xC0,
];

pub(crate) struct UltiMotion {
    /// All four shades that a number of 12 bits can stand for.
    shades: Vec<[u8; 4]>,
}

impl Default for UltiMotion {
    fn default() -> UltiMotion {
        let shades = (0..64).flat_map(|first| {
            let all = STEPS
                .iter()
                .map(move |[a, b, c]| [0, *a, *b, *c].map(|step| first + step));
            all.filter(|shades| shades[3] < 64)
        });
        UltiMotion {
            shades: shades.collect(),
        }
    }
}

/// Four shades in a direction. From 8 on they are the other way around.
fn spread(mut shades: [u8; 4], direction: usize) -> [u8; 16] {
    if (8..16).contains(&direction) {
        shades.reverse();
    }
    let places = match direction {
        16 => &DIRECTIONS[8],
        _ => &DIRECTIONS[direction & 7],
    };
    places.map(|place| shades[place])
}

/// Splits three bytes into four numbers with 6 bits.
fn split([a, b, c]: [u8; 3]) -> [u8; 4] {
    let all = u32::from_be_bytes([0, a, b, c]);
    [18, 12, 6, 0].map(|shift| (all >> shift & 63) as u8)
}

impl UltiMotion {
    /// Reads the shades of one part. `is_exact` says that all of them are there as they are.
    fn read(&self, bytes: &mut Bytes, kind: u8, is_exact: bool) -> Result<[u8; 16]> {
        Ok(match (kind, is_exact) {
            (1, _) => {
                let value = bytes.byte()?;
                let first = value & 63;
                match value >> 6 {
                    0 => [first; 16],
                    direction => {
                        let second = (first + 1).min(63);
                        let direction = [0, 2, 6, 12][usize::from(direction)];
                        spread([first, first, second, second], direction)
                    }
                }
            }
            (2, true) => spread(split(bytes.array()?), 16),
            (2, false) => {
                let value = usize::from(bytes.word()?);
                spread(self.shades[value & 0xfff], value >> 12)
            }
            (_, true) => {
                let mut shades = [0; 16];
                for four in shades.as_chunks_mut().0 {
                    *four = split(bytes.array()?);
                }
                shades
            }
            _ => {
                let [a, b, c, d] = bytes.array()?;
                if a & 0x80 != 0 {
                    let shades = [a << 2 | b >> 6, b, c, d].map(|shade| shade & 63);
                    return Ok(spread(shades, usize::from(a >> 4 & 7)));
                }
                let mask = u16::from_be_bytes([a, b]);
                let shade = |at: usize| if mask >> (15 - at) & 1 == 1 { d } else { c };
                std::array::from_fn(|at| shade(at) & 63)
            }
        })
    }
}

impl Change for UltiMotion {
    fn start(&mut self, (width, height): (usize, usize)) -> Result<Picture<u8>> {
        let (width, height) = (width.next_multiple_of(8), height.next_multiple_of(8));
        Picture::new(width, height, ChromaFormat::Yuv410, 3, 0)
    }

    fn change(
        &mut self,
        data: &[u8],
        picture: &mut Picture<u8>,
        (width, height): (usize, usize),
    ) -> Result<IsWhole> {
        let mut bytes = Bytes(data);
        let across = width.div_ceil(8);
        let count = (width / 8) * (height / 8);
        let (mut is_exact, mut has_colors, mut has_colors_once) = (false, false, false);
        let (mut at, mut is_whole) = (0, true);
        while at < count {
            let code = bytes.byte()?;
            match code {
                0x70 => is_exact = bytes.byte()? != 0,
                0x71 => has_colors_once = true,
                0x72 => has_colors = !has_colors,
                0x73 => return Ok(false),
                0x74 => {
                    let skip = usize::from(bytes.byte()?);
                    if at + skip < count {
                        at += skip;
                        is_whole &= skip == 0;
                    }
                }
                0x75..=0x77 => return Err(Error::Invalid("there is no such code")),
                _ => {
                    let has_own = has_colors | std::mem::take(&mut has_colors_once);
                    let mut colors = 0;
                    if !has_own && code != 0 {
                        colors = bytes.byte()?;
                    }
                    let (x, y) = (at % across * 8, at / across * 8);
                    for (part, (right, down)) in
                        [(0, 0), (0, 4), (4, 4), (4, 0)].into_iter().enumerate()
                    {
                        let kind = code >> (6 - 2 * part) & 3;
                        if kind == 0 {
                            is_whole = false;
                            continue;
                        }
                        if has_own {
                            colors = bytes.byte()?;
                        }
                        let shades = self.read(&mut bytes, kind, is_exact)?;
                        let (x, y) = (x + right, y + down);
                        let [luma, blue, red] = &mut picture.planes[..] else {
                            unreachable!("there are three planes");
                        };
                        for (row, shades) in shades.as_chunks::<4>().0.iter().enumerate() {
                            let places = &mut luma.samples[(y + row) * luma.width + x..][..4];
                            places.copy_from_slice(&shades.map(|shade| LUMA[usize::from(shade)]));
                        }
                        let place = y / 4 * blue.width + x / 4;
                        blue.samples[place] = CHROMA[usize::from(colors >> 4)];
                        red.samples[place] = CHROMA[usize::from(colors & 15)];
                    }
                    at += 1;
                }
            }
        }
        Ok(is_whole)
    }
}
