//! Flash Screen Video, for recordings of the screen in Flash. It packs blocks on their own, and
//! leaves out those that stay the same. The second version can also take rows from the last key
//! frame. Blocks and rows start at the bottom left.

use super::{Bytes, Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::{skip_header, unpack};
use crate::output::Output;
use crate::picture::check_size;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Version {
    One,
    Two,
}

/// What the second version needs from the last key frame.
struct Key {
    canvas: Canvas,
    /// The size of its blocks, and what was unpacked for each of them.
    block: (usize, usize),
    unpacked: Vec<Vec<u8>>,
}

pub(crate) struct Decoder {
    version: Version,
    canvas: Option<Canvas>,
    key: Option<Key>,
    is_damaged: bool,
}

/// The colors for pixels of a single byte.
fn usual_palette() -> Palette {
    let mut palette = [[0; 3]; 256];
    let colors = COLORS.iter().map(|&color| {
        let digits = [color >> 8, color >> 4 & 15, color & 15];
        digits.map(|digit| 17 * digit as u8)
    });
    palette.iter_mut().zip(colors).for_each(|(a, b)| *a = b);
    palette
}

/// All of these have the same two digits for each of red, green and blue.
const COLORS: [u16; 128] = [
    0x000, 0x333, 0x666, 0x999, 0xccc, 0xfff, 0x300, 0x600, 0x900, 0xc00, 0xf00, 0x030, 0x060,
    0x090, 0x0c0, 0x0f0, 0x003, 0x006, 0x009, 0x00c, 0x00f, 0x330, 0x660, 0x990, 0xcc0, 0xff0,
    0x033, 0x066, 0x099, 0x0cc, 0x0ff, 0x303, 0x606, 0x909, 0xc0c, 0xf0f, 0xff3, 0xff6, 0xff9,
    0xffc, 0xf3f, 0xf6f, 0xf9f, 0xfcf, 0x3ff, 0x6ff, 0x9ff, 0xcff, 0xcc3, 0xcc6, 0xcc9, 0xccf,
    0xc3c, 0xc6c, 0xc9c, 0xcfc, 0x3cc, 0x6cc, 0x9cc, 0xfcc, 0x993, 0x996, 0x99c, 0x99f, 0x939,
    0x969, 0x9c9, 0x9f9, 0x399, 0x699, 0xc99, 0xf99, 0x663, 0x669, 0x66c, 0x66f, 0x636, 0x696,
    0x6c6, 0x6f6, 0x366, 0x966, 0xc66, 0xf66, 0x336, 0x339, 0x33c, 0x33f, 0x363, 0x393, 0x3c3,
    0x3f3, 0x633, 0x933, 0xc33, 0xf33, 0x036, 0x360, 0x603, 0x063, 0x306, 0x630, 0x369, 0x693,
    0x936, 0x396, 0x639, 0x963, 0x69c, 0x9c6, 0xc69, 0x6c9, 0x96c, 0xc96, 0x9cf, 0xcf9, 0xf9c,
    0x9fc, 0xc9f, 0xfc9, 0x111, 0x222, 0x444, 0x555, 0xaaa, 0xbbb, 0xddd, 0xeee,
];

/// Where a block is.
struct Block {
    x: usize,
    /// How many rows are below it.
    below: usize,
    width: usize,
    height: usize,
}

/// Fills rows of a block from the lowest one on. Returns whether there was enough data.
fn draw(canvas: &mut Canvas, block: &Block, rows: (usize, usize), data: &[u8]) -> bool {
    for (number, row) in data.chunks(3 * block.width).take(rows.1).enumerate() {
        let y = canvas.height - 1 - block.below - rows.0 - number;
        let places = &mut canvas.row(y)[block.x..][..block.width];
        for (place, &[blue, green, red]) in places.iter_mut().zip(row.as_chunks().0) {
            *place = u32::from_be_bytes([0, red, green, blue]);
        }
    }
    data.len() >= 3 * block.width * rows.1
}

/// The same with pixels of one or two bytes.
fn draw_small(
    canvas: &mut Canvas,
    block: &Block,
    rows: (usize, usize),
    data: &[u8],
    palette: &Palette,
) -> Result<()> {
    let mut data = Bytes(data);
    for number in 0..rows.1 {
        let y = canvas.height - 1 - block.below - rows.0 - number;
        for place in &mut canvas.row(y)[block.x..][..block.width] {
            let first = data.byte()?;
            let [red, green, blue] = if first < 128 {
                palette[usize::from(first)]
            } else {
                let pixel = u16::from_be_bytes([first, data.byte()?]);
                [10, 5, 0].map(|shift| {
                    let value = pixel >> shift & 31;
                    (value << 3 | value >> 2) as u8
                })
            };
            *place = u32::from_be_bytes([0, red, green, blue]);
        }
    }
    Ok(())
}

impl Decoder {
    pub fn new(version: Version) -> Decoder {
        Decoder {
            version,
            canvas: None,
            key: None,
            is_damaged: false,
        }
    }

    /// Changes one block. `unpacked` gets what was packed in it.
    fn block(
        &self,
        canvas: &mut Canvas,
        block: &Block,
        number: usize,
        size: (usize, usize),
        data: &[u8],
        unpacked: &mut Vec<u8>,
    ) -> Result<()> {
        let most = 3 * size.0 * size.1;
        let mut data = Bytes(data);
        let all = (0, block.height);
        if self.version == Version::One {
            // Draw what there is, even if the rest is damaged.
            let result = unpack(skip_header(data.0)?, unpacked, most);
            let is_whole = draw(canvas, block, all, unpacked);
            result?;
            return is_whole.then_some(()).ok_or(Error::UnexpectedEnd);
        }
        let flags = data.byte()?;
        let is_small = match flags >> 3 & 3 {
            0 => false,
            2 => true,
            _ => return Err(Error::Invalid("the kind of pixels")),
        };
        let key = self.key.as_ref().ok_or(Error::Missing("a key frame"));
        let mut rows = all;
        if flags & 4 > 0 {
            rows = (data.byte()?.into(), data.byte()?.into());
            if rows.0 + rows.1 > block.height {
                return Err(Error::Invalid("the rows of a block"));
            }
            let from = &key?.canvas;
            if (from.width, from.height) != (canvas.width, canvas.height) {
                return Err(Error::Missing("a key frame of this size"));
            }
            for y in (0..canvas.height - block.below).rev().take(block.height) {
                let places = y * canvas.width + block.x..y * canvas.width + block.x + block.width;
                canvas.pixels[places.clone()].copy_from_slice(&from.pixels[places]);
            }
        }
        if flags & 2 > 0 {
            return Err(Error::Unsupported("data that continues another block"));
        }
        if data.0.is_empty() {
            return Ok(());
        }
        let mut start = 0;
        if flags & 1 > 0 {
            // This goes on where the same block in the key frame ended.
            let known = match key?.block == size {
                true => key?.unpacked.get(number),
                false => None,
            };
            unpacked.extend(known.ok_or(Error::Missing("a key frame with such blocks"))?);
            start = unpacked.len();
        } else {
            data.0 = skip_header(data.0)?;
        }
        let result = unpack(data.0, unpacked, start + most);
        unpacked.drain(..start);
        if is_small {
            draw_small(canvas, block, rows, unpacked, &usual_palette())?;
        } else if !draw(canvas, block, rows, unpacked) {
            result?;
            return Err(Error::UnexpectedEnd);
        }
        result.map(|_| ())
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut data = Bytes(data);
        let is_key = match self.version {
            Version::One => false,
            Version::Two => match data.byte()? {
                0x16 => true,
                first if first & 15 == 6 => false,
                _ => return Err(Error::Invalid("the first byte")),
            },
        };
        let [(across, width), (down, height)] = [data.word()?, data.word()?].map(|word| {
            (
                16 * usize::from(1 + (word >> 12)),
                usize::from(word & 0xfff),
            )
        });
        check_size(width, height)?;
        if self.version == Version::Two && data.byte()? & 3 > 0 {
            return Err(Error::Unsupported("another palette or a second picture"));
        }
        let mut canvas = match self.canvas.take() {
            Some(canvas) if (canvas.width, canvas.height) == (width, height) => canvas,
            _ => Canvas::new(width, height),
        };
        let mut all_unpacked = Vec::new();
        let (mut result, mut is_whole) = (Ok(()), true);
        let places = (0..height)
            .step_by(down)
            .flat_map(|below| (0..width).step_by(across).map(move |x| (x, below)));
        for (number, (x, below)) in places.enumerate() {
            let block = Block {
                x,
                below,
                width: across.min(width - x),
                height: down.min(height - below),
            };
            let size = data.word();
            let packed = size.and_then(|size| data.take(size.into()));
            let mut unpacked = Vec::new();
            let drawn = match packed {
                Ok([]) => {
                    is_whole = false;
                    Ok(())
                }
                Ok(packed) => {
                    let size = (across, down);
                    self.block(&mut canvas, &block, number, size, packed, &mut unpacked)
                }
                Err(error) => {
                    result = result.and(Err(error));
                    break;
                }
            };
            result = result.and(drawn);
            if is_key {
                all_unpacked.push(unpacked);
            }
        }
        let is_key = match self.version {
            Version::One => is_whole && result.is_ok(),
            Version::Two => is_key,
        };
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let flags = (is_key, self.is_damaged);
        let size = (width, height);
        canvas.show(size, Pixels::Rgb, &[[0; 3]; 256], timestamp, flags, output)?;
        if is_key && self.version == Version::Two {
            self.key = Some(Key {
                canvas: canvas.clone(),
                block: (across, down),
                unpacked: all_unpacked,
            });
        }
        self.canvas = Some(canvas);
        result
    }

    fn reset(&mut self) {
        *self = Decoder::new(self.version);
    }
}
