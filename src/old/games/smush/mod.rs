//! LucasArts SMUSH. Files `ANIM` have pictures with a palette, which several ways of compression
//! put together. Files `SANM` have pixels with 16 bits and only one way.

mod blocks;
mod objects;
mod tables;
mod wide;

use std::sync::LazyLock;

use super::super::{Bytes, Canvas, Palette, Pixels};
use super::show;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;
use objects::{Screen, Tiles};
#[cfg(test)]
pub(super) use tables::{SMALL_VECTORS, VECTORS};

/// The version, and a palette.
const HEADER: usize = 2 + 1024;

/// The changes of the palette.
const CHANGES: usize = 768;

/// The size of the pictures in the first game.
const FIRST_SIZE: (usize, usize) = (384, 242);

/// The largest picture in an object.
const MOST: (usize, usize) = (640, 480);

/// Which pixels of a block have the first of two colors, for each byte.
type Glyphs<const N: usize> = [[bool; N]; 256];

static SMALL_GLYPHS: LazyLock<Box<Glyphs<16>>> = LazyLock::new(|| {
    let places = [0, 1, 2, 3, 7, 11, 15, 14, 13, 12, 8, 4, 5, 6, 10, 9];
    glyphs(4, &places)
});

static LARGE_GLYPHS: LazyLock<Box<Glyphs<64>>> = LazyLock::new(|| {
    let places = [0, 2, 5, 7, 15, 31, 39, 55, 63, 61, 58, 56, 48, 32, 24, 8];
    glyphs(8, &places)
});

/// Draws a line between each two of 16 places, and fills one side of it.
fn glyphs<const N: usize>(size: usize, places: &[usize; 16]) -> Box<Glyphs<N>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Edge {
        Top,
        Bottom,
        Left,
        Right,
        None,
    }
    let edge = |(x, y): (usize, usize)| match (x, y) {
        (_, 0) => Edge::Top,
        (_, y) if y == size - 1 => Edge::Bottom,
        (0, _) => Edge::Left,
        (x, _) if x == size - 1 => Edge::Right,
        _ => Edge::None,
    };
    let mut glyphs = Box::new([[false; N]; 256]);
    for (number, glyph) in glyphs.iter_mut().enumerate() {
        let [start, end] = [number / 16, number % 16].map(|at| {
            let place = places[at];
            (place % size, place / size)
        });
        let edges = [edge(start), edge(end)];
        let has = |edge| edges.contains(&edge);
        // The first that fits says where to fill: what is above, below, left or right.
        let toward = if has(Edge::Left) && has(Edge::Right) || has(Edge::Top) && !has(Edge::Bottom)
        {
            Edge::Top
        } else if has(Edge::Bottom) && !has(Edge::Top) {
            Edge::Bottom
        } else if has(Edge::Left) {
            Edge::Left
        } else if has(Edge::Top) || has(Edge::Right) {
            Edge::Right
        } else {
            continue;
        };
        let steps = start.0.abs_diff(end.0).max(start.1.abs_diff(end.1));
        for step in 0..=steps {
            let between = |start: usize, end: usize| {
                let sum = start * step + end * (steps - step) + steps / 2;
                sum.checked_div(steps).unwrap_or(start)
            };
            let (x, y) = (between(start.0, end.0), between(start.1, end.1));
            match toward {
                Edge::Top => (0..=y).for_each(|y| glyph[y * size + x] = true),
                Edge::Bottom => (y..size).for_each(|y| glyph[y * size + x] = true),
                Edge::Left => glyph[y * size..][..=x].fill(true),
                _ => glyph[y * size..][x..size].fill(true),
            }
        }
    }
    glyphs
}

/// The bits of a glyph. Blocks of 2x2 pixels have the first ones of 4x4.
fn glyph(number: u8, size: usize) -> &'static [bool] {
    match size {
        8 => &LARGE_GLYPHS[usize::from(number)],
        _ => &SMALL_GLYPHS[usize::from(number)],
    }
}

/// Fills `pixels` with runs of the same byte, and with bytes as they are.
fn unpack(bytes: &mut Bytes, mut pixels: &mut [u8]) -> Result<()> {
    while !pixels.is_empty() {
        let code = bytes.byte()?;
        let count = usize::from(code >> 1) + 1;
        let (run, rest) = (pixels.split_at_mut_checked(count))
            .ok_or(Error::Invalid("a run behind the end of the picture"))?;
        match code & 1 {
            0 => run.copy_from_slice(bytes.take(count)?),
            _ => run.fill(bytes.byte()?),
        }
        pixels = rest;
    }
    Ok(())
}

/// The rows of a block that starts at `at`.
fn rows<T>(
    pixels: &mut [T],
    at: usize,
    stride: usize,
    size: usize,
) -> impl Iterator<Item = &mut [T]> {
    let rows = pixels[at..].chunks_mut(stride).take(size);
    rows.map(move |row| {
        let size = size.min(row.len());
        &mut row[..size]
    })
}

/// Copies a block. Returns whether it is inside.
fn copy<T: Copy>(
    new: &mut [T],
    old: &[T],
    (at, offset): (usize, isize),
    stride: usize,
    size: usize,
) -> bool {
    let Some(start) = at.checked_add_signed(offset) else {
        return false;
    };
    if start + (size - 1) * stride + size > old.len() {
        return false;
    }
    for (row, old) in rows(new, at, stride, size).zip(old[start..].chunks(stride)) {
        row.copy_from_slice(&old[..row.len()]);
    }
    true
}

/// Pictures with a size, where blocks may stand out a bit at the bottom.
struct Frames<T> {
    size: (usize, usize),
    /// The new picture, and two from before.
    frames: [Vec<T>; 3],
}

impl<T: Copy + Default> Frames<T> {
    fn new(size: (usize, usize)) -> Frames<T> {
        let count = size.0.next_multiple_of(8) * size.1.next_multiple_of(8);
        let empty = vec![T::default(); count];
        Frames {
            size,
            frames: [empty.clone(), empty.clone(), empty],
        }
    }

    /// Makes the new picture an old one. `kind` says which.
    fn rotate(&mut self, kind: u8) {
        if kind == 2 {
            self.frames.swap(1, 2);
        }
        if kind != 0 {
            self.frames.swap(0, 2);
        }
    }

    fn canvas(pixels: &[T], size: (usize, usize), number: impl Fn(T) -> u32) -> Canvas {
        let mut canvas = Canvas::new(size.0, size.1);
        for (new, &old) in canvas.pixels.iter_mut().zip(pixels) {
            *new = number(old);
        }
        canvas
    }
}

/// What the pictures of `ANIM` files need.
struct Small {
    frames: Frames<u8>,
    /// What is shown.
    screen: Vec<u8>,
    /// A picture for later.
    stored: Vec<u8>,
    /// Whether the size does not change any more.
    is_sized: bool,
    /// The number of the last picture with blocks.
    number: Option<u16>,
    /// Whether there was a picture that others with blocks can use.
    has_blocks: bool,
    /// The colors between two others.
    between: Box<[[u8; 256]; 256]>,
}

impl Small {
    fn new(size: (usize, usize)) -> Small {
        let frames = Frames::new(size);
        Small {
            screen: frames.frames[0].clone(),
            stored: frames.frames[0].clone(),
            frames,
            is_sized: false,
            number: None,
            has_blocks: false,
            between: Box::new([[0; 256]; 256]),
        }
    }

    fn set_size(&mut self, size: (usize, usize)) {
        self.frames = Frames::new(size);
        self.screen.clone_from(&self.frames.frames[0]);
        self.stored.clone_from(&self.screen);
        self.has_blocks = false;
    }
}

/// A picture, or a part of one.
struct Object {
    kind: u8,
    /// The first color.
    first: u8,
    place: (i32, i32),
    size: (usize, usize),
    parameter: u16,
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: (usize, usize),
    version: Option<u16>,
    first_palette: Option<Box<Palette>>,
    palette: Option<Box<Palette>>,
    changes: Vec<i16>,
    small: Option<Small>,
    tiles: Tiles,
    /// The new colors for old ones.
    colors: Option<Box<[u8; 256]>>,
    /// An object for later.
    object: Vec<u8>,
    wide: Option<Frames<u16>>,
    is_damaged: bool,
}

/// Bytes as colors with red first.
fn read_palette(data: &[u8], version: u16) -> Box<Palette> {
    let mut palette = Box::new([[0; 3]; 256]);
    palette.copy_from_slice(&data.as_chunks().0[..256]);
    if version < 2 {
        palette[0] = [0; 3];
    }
    palette
}

impl Decoder {
    fn change_palette(&mut self, palette: &mut Box<Palette>, data: &[u8]) -> Result<()> {
        let mut bytes = Bytes(data);
        bytes.take(2)?;
        match bytes.word()? {
            1 => {
                let changes = self.changes.iter().chain(std::iter::repeat(&0));
                for (value, &change) in palette.as_flattened_mut().iter_mut().zip(changes) {
                    let sum = i32::from(*value) * 129 + i32::from(change);
                    *value = (sum / 128).clamp(0, 255) as u8;
                }
            }
            2 => {
                let changes = bytes.take(2 * CHANGES)?.as_chunks().0;
                self.changes = changes.iter().map(|v| i16::from_le_bytes(*v)).collect();
                if let Ok(colors) = bytes.take(768) {
                    *palette = read_palette(colors, self.version.unwrap_or(0));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Finds the size of the whole picture, which the file does not say.
    fn find_size(&mut self, object: &mut Object, version: u16) -> Result<()> {
        let small = self.small.get_or_insert_with(|| Small::new(self.size));
        let (size, place) = (object.size, object.place);
        let old = small.frames.size;
        let right = (size.0 as i32 + place.0) as usize;
        let bottom = (size.1 as i32 + place.1) as usize;
        if small.is_sized {
            // Some files have a few pictures that are too large.
            if (right > old.0 || bottom > old.1) && (object.has_blocks() || object.kind == 20) {
                object.size = old;
            }
            return Ok(());
        }
        let new = if version < 2 {
            if size.0 > FIRST_SIZE.0 || size.1 > FIRST_SIZE.1 {
                return Err(Error::Invalid("the size of an object"));
            }
            small.is_sized = true;
            FIRST_SIZE
        } else if object.has_blocks() {
            small.is_sized = true;
            size
        } else {
            small.is_sized = [(424, 260), (320, 200), (640, 480)].contains(&(right, bottom));
            (right.max(old.0), bottom.max(old.1))
        };
        if old.0 < new.0 || old.1 < new.1 {
            check_size(new.0, new.1)?;
            small.set_size(new);
        }
        Ok(())
    }

    /// Draws an object. Returns whether all pixels are new. `is_first` says whether nothing was
    /// drawn in this picture yet.
    fn draw(&mut self, data: &[u8], offset: (i32, i32), is_first: &mut bool) -> Result<bool> {
        let mut bytes = Bytes(data);
        let [kind, first] = bytes.array()?;
        let mut place = [0; 2];
        for (place, offset) in place.iter_mut().zip([offset.0, offset.1]) {
            let sum = i32::from(bytes.small_word()?).wrapping_add(offset);
            *place = i32::from(sum as i16);
        }
        let size = (bytes.small_word()?.into(), bytes.small_word()?.into());
        bytes.take(2)?;
        let mut object = Object {
            kind,
            first,
            place: place.into(),
            size,
            parameter: bytes.small_word()?,
        };
        let is_empty = size.0 == 0 || size.1 == 0;
        let is_behind = object.place.0 > MOST.0 as i32 || object.place.1 > MOST.1 as i32;
        let is_before = object.place.0 + size.0 as i32 <= 0 || object.place.1 + size.1 as i32 <= 0;
        if is_empty || size.0 > MOST.0 || size.1 > MOST.1 || is_behind || is_before {
            return Ok(false);
        }
        if object.has_blocks() {
            // The later games do this, whatever the file says.
            self.version = Some(2);
            if kind == 47 && size == (640, 272) {
                // The game shows these in the middle of the screen.
                object.place = (0, 0);
            }
        }
        let version = self.version.unwrap_or(0);
        self.find_size(&mut object, version)?;
        let Some(small) = &mut self.small else {
            return Ok(false);
        };
        let was_first = std::mem::take(is_first);
        if was_first && !object.has_blocks() {
            small.screen.fill(0);
        }
        if object.has_blocks() {
            let is_new = small.read_blocks(&mut bytes, &object)?;
            return Ok(is_new && object.size == small.frames.size);
        }
        let (width, height) = small.frames.size;
        let mut screen = Screen {
            pixels: &mut small.screen[..width * height],
            width,
        };
        let screen = &mut screen;
        let does_change = object.kind == 23;
        match object.kind {
            1 | 3 | 31 | 32 => objects::read_runs(&mut bytes, &object, screen)?,
            2 => objects::read_points(&mut bytes, &object, screen)?,
            4 | 5 | 33 | 34 => self.tiles.read(&mut bytes, &object, screen)?,
            20 => {
                for row in screen.pixels.chunks_mut(width).take(object.size.1) {
                    row[..object.size.0].copy_from_slice(bytes.take(object.size.0)?);
                }
            }
            21 => objects::read_pieces(&mut bytes, &object, screen)?,
            23 => {
                let colors = match object.parameter {
                    _ if version < 2 => objects::add(first.wrapping_add(0xd0)),
                    256 => {
                        let colors = Box::new(bytes.array()?);
                        **self.colors.insert(colors)
                    }
                    0..256 => objects::add(object.parameter as u8),
                    _ => **self.colors.as_ref().ok_or(Error::Missing("the colors"))?,
                };
                objects::change_colors(&mut bytes, &object, &colors, screen)?;
            }
            45 => {}
            _ => return Err(Error::Unsupported("this kind of object")),
        }
        Ok(was_first && !does_change)
    }

    /// Reads the chunks of a picture. Returns whether there is one, and whether all of it is new.
    fn read(&mut self, data: &[u8], palette: &mut Box<Palette>) -> (bool, Result<bool>) {
        let (mut has_picture, mut is_first, mut is_new) = (false, true, false);
        let mut does_store = false;
        let mut result = Ok(());
        let mut at = 0;
        while let Some((header, rest)) = data.get(at..).and_then(|rest| rest.split_at_checked(8)) {
            let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
            let Some(chunk) = rest.get(..size) else {
                result = Err(Error::UnexpectedEnd);
                break;
            };
            let version = self.version.unwrap_or(0);
            let new = match &header[..4] {
                b"NPAL" if size == CHANGES => {
                    *palette = read_palette(chunk, version);
                    Ok(())
                }
                b"NPAL" => Err(Error::Invalid("the size of a palette")),
                b"XPAL" => self.change_palette(palette, chunk),
                b"FOBJ" => {
                    has_picture = true;
                    let all = self.draw(chunk, (0, 0), &mut is_first);
                    // Other objects can be above one that is new.
                    is_new = match (&all, chunk.first()) {
                        (Ok(true), _) => true,
                        (Ok(false), Some(37 | 47 | 48)) => false,
                        _ => is_new,
                    };
                    if all.is_ok() && std::mem::take(&mut does_store) {
                        match &mut self.small {
                            Some(small) if self.version >= Some(2) => {
                                small.stored.clone_from(&small.screen);
                            }
                            _ => self.object = chunk.to_vec(),
                        }
                    }
                    all.map(|_| ())
                }
                b"STOR" => {
                    does_store = true;
                    Ok(())
                }
                b"FTCH" if version < 2 => {
                    has_picture = true;
                    is_new = false;
                    let object = std::mem::take(&mut self.object);
                    let offset = match *chunk {
                        [_, _, x0, x1, y0, y1] => Some((
                            i32::from(u16::from_le_bytes([x0, x1])),
                            i32::from(u16::from_le_bytes([y0, y1])),
                        )),
                        [_, _, _, _, _, _, x0, x1, _, _, y0, y1] => Some((
                            i32::from(u16::from_be_bytes([x0, x1])),
                            i32::from(u16::from_be_bytes([y0, y1])),
                        )),
                        _ => None,
                    };
                    // Some files expect an object from the file before, which is not an error.
                    let all = match offset {
                        Some(_) if object.is_empty() => Ok(false),
                        Some(offset) => self.draw(&object, offset, &mut is_first),
                        None => Err(Error::Invalid("the place of an object")),
                    };
                    self.object = object;
                    all.map(|_| ())
                }
                b"FTCH" => {
                    has_picture = true;
                    is_new = false;
                    if let Some(small) = &mut self.small {
                        small.screen.clone_from(&small.stored);
                    }
                    Ok(())
                }
                _ => Ok(()),
            };
            result = result.and(new);
            at += 8 + size;
            // Chunks start at an even place, but some encoders forgot that.
            if at % 2 == 1 && data.get(at) == Some(&0) {
                at += 1;
            }
        }
        (has_picture, result.map(|()| is_new))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = (width, height);
        self.reset();
    }

    /// Takes the version and the palette of an `ANIM` file.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.reset();
        self.version = None;
        self.first_palette = None;
        if config.is_empty() {
            return Ok(());
        }
        let config: &[u8; HEADER] = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        let version = u16::from_le_bytes([config[0], config[1]]);
        let colors: Vec<u8> = (config[2..].as_chunks::<4>().0.iter())
            .flat_map(|color| [color[2], color[1], color[0]])
            .collect();
        self.version = Some(version);
        self.first_palette = Some(read_palette(&colors, version));
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let Some(first_palette) = &self.first_palette else {
            let frames = self.wide.take();
            let (frames, kind, result) = wide::read(data, frames)?;
            let pixels = &frames.frames[0];
            let canvas = Frames::canvas(pixels, frames.size, u32::from);
            self.wide.insert(frames).rotate(kind);
            let look = (Pixels::Bits16, &[[0; 3]; 256]);
            let is_damaged = &mut self.is_damaged;
            return show(&canvas, look, result, is_damaged, timestamp, output);
        };
        if self.small.is_none() && self.size != (0, 0) {
            check_size(self.size.0, self.size.1)?;
            self.small = Some(Small::new(self.size));
        }
        let palette = self.palette.take();
        let mut palette = palette.unwrap_or_else(|| first_palette.clone());
        let (has_picture, result) = self.read(data, &mut palette);
        let palette = self.palette.insert(palette);
        let (true, Some(small)) = (has_picture, &self.small) else {
            return result.map(|_| ());
        };
        let size = small.frames.size;
        check_size(size.0, size.1)?;
        let canvas = Frames::canvas(&small.screen, size, u32::from);
        let look = (Pixels::Numbers, &**palette);
        let is_damaged = &mut self.is_damaged;
        show(&canvas, look, result, is_damaged, timestamp, output)
    }

    fn reset(&mut self) {
        self.palette = None;
        self.changes.clear();
        self.small = None;
        self.tiles = Tiles::default();
        self.colors = None;
        self.object.clear();
        self.wide = None;
        self.is_damaged = false;
    }
}

/// Where a block comes from.
fn offset((x, y): (i8, i8), stride: usize) -> isize {
    isize::from(x) + isize::from(y) * stride as isize
}
