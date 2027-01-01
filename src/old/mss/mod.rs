//! Formats with which Microsoft's programs record the screen.
//!
//! MSS1 and MSS2 divide pictures into rectangles, and the colors in these have codes that follow
//! the colors around them. In MSS2 parts can be WMV3, too. MSA1 and MTS2 are for blocks of 16x16
//! pixels, which can be stored in several ways.

mod coder;
mod expression;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_blocks;
mod runs;
mod screen_sharing;
mod transform;
mod v1;
mod v2;

use crate::error::{Error, Result};

use coder::{Coder, Model};

pub(crate) use expression::Decoder as DecoderMts2;
pub(crate) use screen_sharing::Decoder as DecoderMsa1;
pub(crate) use v1::Decoder as Decoder1;
pub(crate) use v2::Decoder as Decoder2;

/// What the container has about the video.
struct Setup {
    /// Row by row from the bottom.
    size: (usize, usize),
    palette: [u32; 256],
    /// How many colors at the end of the palette can change.
    free: usize,
    /// Where the picture is split into two parts that have models of their own. If it is negative,
    /// packets tell that, and if it is 0, there is only one part.
    split: i32,
    /// How many colors there are.
    colors: usize,
}

impl Setup {
    fn new(config: &[u8], size: Option<(usize, usize)>, is_second: bool) -> Result<Setup> {
        let number = |at: usize| {
            let bytes = config.get(at..).and_then(<[u8]>::first_chunk);
            bytes.map_or(Err(Error::UnexpectedEnd), |&bytes| {
                Ok(u32::from_be_bytes(bytes))
            })
        };
        if (number(4)? > 1) != is_second {
            return Err(Error::Invalid("the version"));
        }
        let free = number(48)? as usize;
        if free > 256 {
            return Err(Error::Invalid("the number of colors"));
        }
        let (split, colors, start) = match is_second {
            true => (number(52)? as i32, number(56)? as usize, 60),
            false => (0, 256, 52),
        };
        if !(2..=256).contains(&colors) {
            return Err(Error::Invalid("the number of colors"));
        }
        let all = config.get(start..).unwrap_or_default().as_chunks::<3>().0;
        if all.len() < 256 {
            return Err(Error::UnexpectedEnd);
        }
        let mut palette = [0; 256];
        for (color, &[red, green, blue]) in palette.iter_mut().zip(all) {
            *color = u32::from_be_bytes([0, red, green, blue]);
        }
        let size = match size {
            Some(size) => size,
            None => (number(20)? as usize, number(24)? as usize),
        };
        // Recursion and the sizes of some numbers depend on this.
        if size.0 > 4096 || size.1 > 4096 {
            return Err(Error::Unsupported("such a large picture"));
        }
        Ok(Setup {
            size,
            palette,
            free,
            split,
            colors,
        })
    }
}

/// The last colors and the models for them.
#[derive(Clone)]
struct Colors {
    last: [u8; 12],
    /// How many of them are used.
    size: usize,
    /// The last ones after a key frame, or those that count up if it is empty.
    first: &'static [u8],
    /// Which of the last ones it is. One value more stands for any other.
    recent: Model,
    any: Model,
    /// For 15 ways in which the colors around can be the same, and two further ones.
    around: Vec<[Model; 4]>,
}

impl Colors {
    fn new(count: usize, colors: usize, first: &'static [u8]) -> Colors {
        let around = (0..15).map(|kind| {
            let model = match kind {
                0 => Model::new(2, None),
                1..8 => Model::new(3, Some(15)),
                8..14 => Model::new(4, Some(15)),
                _ => Model::new(5, Some(15)),
            };
            [(); 4].map(|()| model.clone())
        });
        Colors {
            last: [0; 12],
            size: count + 4,
            first,
            recent: Model::new(count + 1, Some(15)),
            any: Model::new(colors, Some(50)),
            around: around.collect(),
        }
    }

    fn reset(&mut self) {
        match self.first {
            [] => (0..).zip(&mut self.last).for_each(|(n, last)| *last = n),
            first => self.last[..first.len()].copy_from_slice(first),
        }
        self.recent.reset();
        self.any.reset();
        self.around.iter_mut().flatten().for_each(Model::reset);
    }

    /// Reads a color that is not one of `others`.
    fn read(&mut self, coder: &mut impl Coder, others: &[u8]) -> Result<u8> {
        coder.check()?;
        let number = coder.symbol(&mut self.recent);
        let last = &mut self.last[..self.size];
        let (place, color) = if number < self.size - 4 {
            let mut places = (0..last.len()).filter(|&place| !others.contains(&last[place]));
            let place = places.nth(number).unwrap_or(last.len() - 1);
            (place, last[place])
        } else {
            let color = coder.symbol(&mut self.any) as u8;
            let place = last.iter().position(|&last| last == color);
            (place.unwrap_or(last.len() - 1), color)
        };
        last.copy_within(0..place, 1);
        last[0] = color;
        Ok(color)
    }

    /// Reads the color at `at`, which is at `x` and `y` in its rectangle. `left` is the number of
    /// pixels that come after it in the row.
    fn read_near(
        &mut self,
        coder: &mut impl Coder,
        (pixels, stride): (&[u8], usize),
        at: usize,
        (x, y): (usize, usize),
        left: usize,
    ) -> Result<u8> {
        if (x, y) == (0, 0) {
            return self.read(coder, &[]);
        }
        // The one above to the left, the one above, the one above to the right and the one before.
        let near = if y == 0 {
            [pixels[at - 1]; 4]
        } else {
            let above = pixels[at - stride];
            let (corner, before) = match x {
                0 => (above, above),
                _ => (pixels[at - stride - 1], pixels[at - 1]),
            };
            let right = match left {
                0 => above,
                _ => pixels[at - stride + 1],
            };
            [corner, above, right, before]
        };
        let [corner, above, right, before] = near;
        let is_row = x >= 2 && pixels[at - 2] == before;
        let is_column = y >= 2 && pixels[at - 2 * stride] == above;
        let mut different = [corner, 0, 0, 0];
        let mut count = 1;
        for color in [above, right, before] {
            if !different[..count].contains(&color) {
                different[count] = color;
                count += 1;
            }
        }
        let same = (above == corner, right == corner, before == corner);
        let kind = match (count, same) {
            (1, _) => 0,
            (2, (true, true, _)) => 1,
            (2, (true, _, true)) => 2,
            (2, (true, ..)) => 3,
            (2, (_, true, true)) => 4,
            (2, (_, true, _)) => 5,
            (2, (.., true)) => 6,
            (2, _) => 7,
            (3, (true, ..)) => 8,
            (3, (_, true, _)) => 9,
            (3, (.., true)) => 10,
            (3, _) if right == above => 11,
            (3, _) if above == before => 12,
            (3, _) => 13,
            _ => 14,
        };
        let model = &mut self.around[kind][usize::from(is_row) | usize::from(is_column) << 1];
        match coder.symbol(model) {
            number if number < count => Ok(different[number]),
            _ => self.read(coder, &different[..count]),
        }
    }
}

/// All models for a part of the picture.
#[derive(Clone)]
struct Models {
    /// Whether a rectangle has more than one color, and whether it has more than one way to be
    /// predicted.
    has_colors: Model,
    has_ways: Model,
    split: Model,
    /// Where a rectangle is split, and from which side that counts.
    place: Model,
    from_end: Model,
    colors: Colors,
    ways: Colors,
}

impl Models {
    fn new(colors: usize, is_second: bool) -> Models {
        let ways = match is_second {
            true => Colors::new(3, colors, &[1, 2, 4]),
            false => Colors::new(2, colors, &[]),
        };
        Models {
            has_colors: Model::new(2, None),
            has_ways: Model::new(2, None),
            split: Model::new(3, Some(50)),
            place: Model::new(3, Some(15)),
            from_end: Model::new(2, Some(50)),
            colors: Colors::new(8, colors, &[]),
            ways,
        }
    }

    fn reset(&mut self) {
        let models = [
            &mut self.has_colors,
            &mut self.has_ways,
            &mut self.split,
            &mut self.place,
            &mut self.from_end,
        ];
        models.into_iter().for_each(Model::reset);
        self.colors.reset();
        self.ways.reset();
    }

    /// Reads where something of this size is split.
    fn read_place(&mut self, coder: &mut impl Coder, size: usize) -> Result<usize> {
        let is_from_end = coder.symbol(&mut self.from_end) == 1;
        let wrong = Error::Invalid("where a rectangle is split");
        let place = match coder.symbol(&mut self.place) {
            2 => {
                let count = size.div_ceil(2).checked_sub(2).filter(|&count| count > 0);
                coder.number(count.ok_or(wrong)?) + 3
            }
            place => place + 1,
        };
        match (place < size, is_from_end) {
            (false, _) => Err(wrong),
            (_, true) => Ok(size - place),
            _ => Ok(place),
        }
    }
}

/// The pixels of a picture and what they can be predicted from. The first row is the lowest one.
#[derive(Clone)]
struct Screen {
    size: (usize, usize),
    palette: [u32; 256],
    /// The number of each color. In MSS2 these only help to predict others.
    numbers: Vec<u8>,
    /// MSS2 also has the colors, as the palette can change.
    colors: Option<Vec<u32>>,
    /// The picture before, if blocks are taken from there and not from this one.
    last: Option<(Vec<u8>, Vec<u32>)>,
    /// How far blocks move.
    vector: (i32, i32),
    /// How each pixel of a rectangle is predicted.
    ways: Vec<u8>,
}

/// Where a rectangle starts, and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rectangle {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// How pixels are predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// They are new.
    New,
    /// They stay the same.
    Same,
    /// They move.
    Moved,
}

impl Screen {
    fn new(size: (usize, usize), palette: [u32; 256], has_colors: bool) -> Screen {
        let count = size.0 * size.1;
        Screen {
            size,
            palette,
            numbers: vec![0; count],
            colors: has_colors.then(|| vec![0; count]),
            last: None,
            vector: (0, 0),
            ways: vec![0; count],
        }
    }

    fn way(&self, number: u8) -> Result<Way> {
        match (self.colors.is_some(), number) {
            (true, 1) | (false, 0xff) => Ok(Way::New),
            (true, 2) | (false, 0x80) => Ok(Way::Same),
            (true, 4) => Ok(Way::Moved),
            _ => Err(Error::Invalid("how pixels are predicted")),
        }
    }

    /// Makes some pixels of a row the same color.
    #[inline(always)]
    fn fill(&mut self, at: usize, count: usize, number: u8) {
        self.numbers[at..at + count].fill(number);
        if let Some(colors) = &mut self.colors {
            colors[at..at + count].fill(self.palette[usize::from(number)]);
        }
    }

    /// Copies a rectangle that stays the same or moves.
    fn copy(&mut self, part: Rectangle, (x, y): (i32, i32)) -> Result<()> {
        let inside = |start: usize, change: i32, size: usize, most: usize| {
            let start = start.checked_add_signed(change as isize)?;
            (start + size <= most).then_some(start)
        };
        let from_x = inside(part.x, x, part.width, self.size.0);
        let from_y = inside(part.y, y, part.height, self.size.1);
        let (Some(from_x), Some(from_y), Some(colors)) = (from_x, from_y, &mut self.colors) else {
            return Err(Error::Invalid("a vector goes outside"));
        };
        for row in 0..part.height {
            let to = (part.y + row) * self.size.0 + part.x;
            let from = (from_y + row) * self.size.0 + from_x;
            let from = from..from + part.width;
            match &self.last {
                Some((numbers, last)) => {
                    self.numbers[to..to + part.width].copy_from_slice(&numbers[from.clone()]);
                    colors[to..to + part.width].copy_from_slice(&last[from]);
                }
                None => {
                    self.numbers.copy_within(from.clone(), to);
                    colors.copy_within(from, to);
                }
            }
        }
        Ok(())
    }

    fn predict(&mut self, part: Rectangle, way: Way) -> Result<()> {
        match way {
            Way::Moved => self.copy(part, self.vector),
            Way::Same if self.last.is_some() => self.copy(part, (0, 0)),
            _ => Ok(()),
        }
    }

    /// Reads a rectangle with new pixels.
    fn read_new(
        &mut self,
        coder: &mut impl Coder,
        models: &mut Models,
        part: Rectangle,
    ) -> Result<()> {
        let colors = &mut models.colors;
        if coder.symbol(&mut models.has_colors) == 0 {
            let number = colors.read(coder, &[])?;
            for y in part.y..part.y + part.height {
                self.fill(y * self.size.0 + part.x, part.width, number);
            }
            return Ok(());
        }
        for y in 0..part.height {
            for x in 0..part.width {
                let at = self.place(part, x, y);
                let pixels = (&self.numbers[..], self.size.0);
                let left = part.width - x - 1;
                let number = colors.read_near(coder, pixels, at, (x, y), left)?;
                self.fill(at, 1, number);
            }
        }
        Ok(())
    }

    /// Reads a rectangle that can be predicted from the last picture.
    fn read_changed(
        &mut self,
        coder: &mut impl Coder,
        models: &mut Models,
        part: Rectangle,
    ) -> Result<()> {
        if coder.symbol(&mut models.has_ways) == 0 {
            let way = models.ways.read(coder, &[])?;
            return self.read_way(coder, models, part, way);
        }
        for y in 0..part.height {
            for x in 0..part.width {
                let at = self.place(part, x, y);
                let ways = (&self.ways[..], self.size.0);
                let left = part.width - x - 1;
                self.ways[at] = models.ways.read_near(coder, ways, at, (x, y), left)?;
            }
        }
        self.read_ways(coder, models, part)
    }

    /// Where a pixel of a rectangle is.
    fn place(&self, part: Rectangle, x: usize, y: usize) -> usize {
        (part.y + y) * self.size.0 + part.x + x
    }

    /// Reads what follows if a whole rectangle is predicted in this way.
    fn read_way(
        &mut self,
        coder: &mut impl Coder,
        models: &mut Models,
        part: Rectangle,
        way: u8,
    ) -> Result<()> {
        match self.way(way)? {
            Way::New => self.read_new(coder, models, part),
            way => self.predict(part, way),
        }
    }

    /// Reads what follows if each pixel has its own way.
    fn read_ways(
        &mut self,
        coder: &mut impl Coder,
        models: &mut Models,
        part: Rectangle,
    ) -> Result<()> {
        for y in 0..part.height {
            for x in 0..part.width {
                let at = self.place(part, x, y);
                let way = self.way(self.ways[at])?;
                if way != Way::New {
                    let pixel = Rectangle {
                        x: part.x + x,
                        y: part.y + y,
                        width: 1,
                        height: 1,
                    };
                    self.predict(pixel, way)?;
                    continue;
                }
                let pixels = (&self.numbers[..], self.size.0);
                let left = part.width - x - 1;
                let number = models.colors.read_near(coder, pixels, at, (x, y), left)?;
                self.fill(at, 1, number);
            }
        }
        Ok(())
    }

    /// Reads a rectangle with all those that it is divided into.
    fn read(
        &mut self,
        coder: &mut impl Coder,
        models: &mut Models,
        part: Rectangle,
        is_key: bool,
    ) -> Result<()> {
        let mut open = vec![part];
        while let Some(part) = open.pop() {
            coder.check()?;
            let (first, second) = match coder.symbol(&mut models.split) {
                0 => {
                    let height = models.read_place(coder, part.height)?;
                    let second = Rectangle {
                        y: part.y + height,
                        height: part.height - height,
                        ..part
                    };
                    (Rectangle { height, ..part }, second)
                }
                1 => {
                    let width = models.read_place(coder, part.width)?;
                    let second = Rectangle {
                        x: part.x + width,
                        width: part.width - width,
                        ..part
                    };
                    (Rectangle { width, ..part }, second)
                }
                _ => {
                    match is_key {
                        true => self.read_new(coder, models, part)?,
                        false => self.read_changed(coder, models, part)?,
                    }
                    continue;
                }
            };
            open.extend([second, first]);
        }
        Ok(())
    }
}
