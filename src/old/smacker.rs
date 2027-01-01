//! Smacker, the videos of many games from the 1990s. Blocks of 4x4 pixels have one or two colors,
//! a color for each pixel, or what was there before. All codes are at the start of the file.

use super::{Blocks, Canvas, Palette, Pixels};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::inflate::Bits;
use crate::output::Output;
use crate::picture::check_size;

/// A packet starts with its kind and a palette.
const HEADER: usize = 1 + 768;

/// Marks a place in a [`Tree`] that is not a value.
const NODE: u32 = 1 << 31;

/// Codes as a tree. A 0 leads to the next place, and a 1 to the one that is stored.
#[derive(Clone)]
struct Tree {
    places: Vec<u32>,
    /// Where the last three values are. The first of them is the newest.
    last: [usize; 3],
}

impl Tree {
    /// Reads a tree with up to `most` places. `value` reads what a code stands for.
    fn places(
        bits: &mut Bits,
        most: usize,
        value: impl Fn(&mut Bits) -> Result<u32>,
    ) -> Result<Vec<u32>> {
        let mut places = Vec::new();
        // Nodes for which the way after a 1 comes later.
        let mut open = Vec::new();
        loop {
            if places.len() == most {
                return Err(Error::Invalid("the size of the codes"));
            }
            if bits.bit()? {
                open.push(places.len());
                places.push(NODE);
                continue;
            }
            places.push(value(bits)?);
            match open.pop() {
                Some(node) => places[node] |= places.len() as u32,
                None => break,
            }
        }
        // This bit has no meaning.
        bits.bit()?;
        Ok(places)
    }

    /// Reads a tree for two bytes at once, which have codes of their own.
    fn pairs(bits: &mut Bits, size: usize) -> Result<Tree> {
        if !bits.bit()? {
            // All values are 0.
            return Ok(Tree {
                places: vec![0; 2],
                last: [1; 3],
            });
        }
        let mut bytes = [vec![0], vec![0]];
        for places in &mut bytes {
            if bits.bit()? {
                *places = Tree::places(bits, 511, |bits| Ok(bits.number(8)? as u32))?;
            }
        }
        // These values stand for the last three.
        let mut marks = [0; 3];
        for mark in &mut marks {
            *mark = bits.number(16)? as u32;
        }
        let mut places = Tree::places(bits, size.div_ceil(4), |bits| {
            let low = walk(&bytes[0], bits)?;
            Ok(low | walk(&bytes[1], bits)? << 8)
        })?;
        let mut last = [None; 3];
        for (at, place) in places.iter_mut().enumerate() {
            if let Some(number) = marks.iter().position(|mark| mark == place) {
                last[number] = Some(at);
                *place = 0;
            }
        }
        let last = last.map(|at| {
            at.unwrap_or_else(|| {
                places.push(0);
                places.len() - 1
            })
        });
        Ok(Tree { places, last })
    }

    fn forget(&mut self) {
        self.last.iter().for_each(|&at| self.places[at] = 0);
    }

    fn read(&mut self, bits: &mut Bits) -> Result<u32> {
        let value = walk(&self.places, bits)?;
        let [first, second, third] = self.last;
        if value != self.places[first] {
            self.places[third] = self.places[second];
            self.places[second] = self.places[first];
            self.places[first] = value;
        }
        Ok(value)
    }
}

/// Reads a code and returns its value.
#[inline(always)]
fn walk(places: &[u32], bits: &mut Bits) -> Result<u32> {
    let mut at = 0;
    loop {
        let place = places[at];
        if place & NODE == 0 {
            return Ok(place);
        }
        at = match bits.bit()? {
            true => (place & !NODE) as usize,
            false => at + 1,
        };
    }
}

/// The codes of a video.
#[derive(Clone)]
struct Trees {
    /// Which pixels have which one of two colors.
    masks: Tree,
    /// Two colors.
    colors: Tree,
    /// Two pixels.
    pixels: Tree,
    /// The kinds of blocks, and how many follow.
    kinds: Tree,
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    /// Whether blocks can have larger pixels.
    is_version_4: bool,
    trees: Option<Trees>,
    canvas: Option<Canvas>,
    is_damaged: bool,
}

fn draw(data: &[u8], trees: &mut Trees, canvas: &mut Canvas, is_version_4: bool) -> Result<()> {
    let Trees {
        masks,
        colors,
        pixels,
        kinds,
    } = trees;
    for tree in [&mut *masks, colors, pixels, kinds] {
        tree.forget();
    }
    let bits = &mut Bits::new(data);
    let mut blocks = Blocks::new(canvas);
    while !blocks.is_at_end() {
        let kind = kinds.read(bits)?;
        let run = match kind >> 2 & 63 {
            run @ 0..59 => run as usize + 1,
            run => 128 << (run - 59),
        };
        let run = run.min(blocks.count - blocks.next);
        match kind & 3 {
            0 => {
                for _ in 0..run {
                    let pair = colors.read(bits)?;
                    let mask = masks.read(bits)?;
                    let (x, y) = blocks.next()?;
                    canvas.block(x, y, |i| pair >> (8 * (mask >> i & 1)) & 255);
                }
            }
            1 => {
                let has_large_pixels = is_version_4 && bits.bit()?;
                let has_same_rows = is_version_4 && !has_large_pixels && bits.bit()?;
                for _ in 0..run {
                    // Two pixels for each half of a row. The right half comes first.
                    let mut block = [0; 8];
                    if has_large_pixels {
                        for half in 0..2 {
                            let pair = pixels.read(bits)?;
                            let [left, right] = [pair & 255, pair >> 8].map(|pixel| pixel * 0x101);
                            block[4 * half..][..4].copy_from_slice(&[left, right, left, right]);
                        }
                    } else if has_same_rows {
                        for half in 0..2 {
                            let right = pixels.read(bits)?;
                            let left = pixels.read(bits)?;
                            block[4 * half..][..4].copy_from_slice(&[left, right, left, right]);
                        }
                    } else {
                        for row in block.as_chunks_mut::<2>().0 {
                            row[1] = pixels.read(bits)?;
                            row[0] = pixels.read(bits)?;
                        }
                    }
                    let (x, y) = blocks.next()?;
                    canvas.block(x, y, |i| block[i / 2] >> (8 * (i % 2)) & 255);
                }
            }
            2 => blocks.skip(run)?,
            _ => {
                for _ in 0..run {
                    let (x, y) = blocks.next()?;
                    canvas.block(x, y, |_| kind >> 8);
                }
            }
        }
    }
    Ok(())
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.is_version_4 = &fourcc == b"SMK4";
    }

    /// Takes the sizes of the codes and then the codes.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let (sizes, codes) = config
            .split_at_checked(16)
            .ok_or(Error::Invalid("the size of the header"))?;
        let bits = &mut Bits::new(codes);
        let mut sizes = sizes.as_chunks().0.iter();
        let mut next = || {
            let size = sizes.next().map_or(0, |&size| u32::from_le_bytes(size));
            Tree::pairs(bits, size as usize)
        };
        self.trees = Some(Trees {
            masks: next()?,
            colors: next()?,
            pixels: next()?,
            kinds: next()?,
        });
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        let trees = self.trees.as_mut().ok_or(Error::Missing("the codes"))?;
        let (header, data) = match data.split_at_checked(HEADER) {
            Some((header, data)) if !data.is_empty() => (header, data),
            _ => return Err(Error::UnexpectedEnd),
        };
        let is_key = header[0] & 2 > 0;
        let mut palette: Palette = [[0; 3]; 256];
        palette.as_flattened_mut().copy_from_slice(&header[1..]);
        let canvas = self
            .canvas
            .get_or_insert_with(|| Canvas::new(size.0, size.1));
        let result = draw(data, trees, canvas, self.is_version_4);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let flags = (is_key, self.is_damaged);
        canvas.show(size, Pixels::Numbers, &palette, timestamp, flags, output)?;
        result
    }

    fn reset(&mut self) {
        self.canvas = None;
        self.is_damaged = false;
    }
}
