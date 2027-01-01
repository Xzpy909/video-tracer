//! ScreenPressor. Pixels are stored as runs of colors, or of what is beside or above them or was
//! there in the last picture, and blocks can move. Versions 1 to 3 differ in how numbers are
//! packed, and in what is known about how likely each one is.

mod models;
#[cfg(test)]
mod random;

use super::*;
use models::{Color, Counts, Found, Part, Shares};

/// The versions that packets can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    One,
    Two,
    Three,
}

/// Where numbers come from. Tests have another source, which makes them up.
trait Source {
    /// Where the next number is in the sum of all counts.
    fn place(&mut self, total: u32) -> Result<u32>;

    /// Goes on after a number.
    fn skip(&mut self, start: u32, size: u32, total: u32);

    /// A byte that is not packed.
    fn byte(&mut self) -> u8;

    /// A part of a color in version 3.
    fn part(&mut self, model: &mut Color) -> Result<u8> {
        let (value, start, size) = model.take(self.place(models::ALL)?)?;
        self.skip(start, size, models::ALL);
        Ok(value as u8)
    }

    fn number(&mut self, _: Kind, table: &mut Table) -> Result<usize> {
        let total = table.total();
        let (value, start, size) = table.take(self.place(total)?)?;
        self.skip(start, size, total);
        Ok(value)
    }
}

/// Takes numbers from the data. What is known about them decides how many bits each one has.
struct Reader<'a> {
    version: Version,
    data: Bytes<'a>,
    code: u32,
    range: u32,
    low: u32,
    count: u32,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], version: Version) -> Result<Reader<'a>> {
        let mut data = Bytes(data);
        let code = data.array()?;
        Ok(Reader {
            version,
            data,
            code: match version {
                Version::Three => u32::from_le_bytes(code),
                _ => u32::from_be_bytes(code),
            },
            range: u32::MAX,
            low: 0,
            count: 0,
        })
    }

    /// Takes the next byte, if there is one.
    fn fill(&mut self) -> bool {
        let Ok(byte) = self.data.byte() else {
            return false;
        };
        self.code = self.code << 8 | u32::from(byte);
        true
    }

    /// Version 3 starts again after many numbers.
    fn check(&mut self) {
        self.count += 1;
        if self.count == 0x20000 {
            self.code = u32::from_le_bytes(self.data.array().unwrap_or_default());
            self.count = 0;
        }
    }
}

impl Source for Reader<'_> {
    fn place(&mut self, total: u32) -> Result<u32> {
        let damaged = Error::Invalid("the packed numbers");
        match self.version {
            Version::One if self.range > 0 => {
                let place = u64::from(total) * u64::from(self.code.wrapping_sub(self.low));
                Ok((place / u64::from(self.range)).min(u32::MAX.into()) as u32)
            }
            Version::Two if self.range >= total => {
                self.range /= total;
                Ok(self.code / self.range)
            }
            Version::Three => Ok(self.code % models::ALL),
            _ => Err(damaged),
        }
    }

    fn skip(&mut self, start: u32, size: u32, total: u32) {
        match self.version {
            Version::One => {
                let part = |place: u32| {
                    (u64::from(self.range) * u64::from(place) / u64::from(total)) as u32
                };
                let (first, last) = (part(start) + 1, part(start + size));
                self.low = self.low.wrapping_add(first);
                self.range = last.saturating_sub(first);
            }
            Version::Two => {
                self.code = self.code.wrapping_sub(start.wrapping_mul(self.range));
                self.range = self.range.wrapping_mul(size);
            }
            Version::Three => {
                let place = self.code % models::ALL;
                let code = size.wrapping_mul(self.code / models::ALL);
                self.code = code.wrapping_add(place).wrapping_sub(start);
                while self.code < 1 << 23 && self.fill() {}
                self.check();
                return;
            }
        }
        while self.range < 1 << 24 && self.fill() {
            self.range <<= 8;
            self.low <<= 8;
        }
    }

    fn byte(&mut self) -> u8 {
        let byte = self.data.byte().unwrap_or(0);
        self.check();
        byte
    }
}

/// What the numbers are that are not a part of a color.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// The length of a run of this kind.
    Length(usize),
    /// The kind of the run after one of this kind.
    Run(usize),
    /// Half of the number of a block.
    Block,
    /// A number of blocks.
    Blocks,
    /// What blocks have.
    Change,
    /// A side of the part of a block that changes.
    Side(usize),
    /// How far a block moves in this direction.
    Motion(usize),
}

impl Kind {
    /// The number of its table.
    fn index(self) -> usize {
        match self {
            Kind::Length(run) => run,
            Kind::Run(last) => 6 + last,
            Kind::Block => 12,
            Kind::Blocks => 13,
            Kind::Change => 14,
            Kind::Side(side) => 15 + side,
            Kind::Motion(direction) => 19 + direction,
        }
    }

    /// How many values there are, and what each one counts before version 3.
    const TABLES: [(usize, u32); 21] = {
        let mut tables = [(256, 400); 21];
        let mut index = 6;
        while index < 21 {
            tables[index] = match index {
                6..=11 => (6, 1000),
                12 => (256, 1),
                13 => (256, 20),
                14 => (5, 10),
                15..=18 => (16, 100),
                _ => (512, 100),
            };
            index += 1;
        }
        tables
    };
}

/// What is known about numbers.
#[derive(Clone)]
enum Table {
    Old(Counts),
    New(Shares),
}

impl Table {
    fn total(&self) -> u32 {
        match self {
            Table::Old(counts) => counts.total,
            Table::New(_) => models::ALL,
        }
    }

    fn take(&mut self, place: u32) -> Result<Found> {
        match self {
            Table::Old(counts) => counts.take(place),
            Table::New(shares) => shares.take(place),
        }
    }
}

/// What is known about parts of colors. It depends on the two parts before, of which six bits
/// matter.
#[derive(Clone)]
enum Colors {
    /// `None` if there was no value yet.
    Old(Vec<Option<Box<Part>>>),
    New(Vec<Color>),
}

/// Six bits of each of the last two parts.
type Context = [usize; 2];

/// What is known, which stays until the next key frame.
#[derive(Clone)]
struct Known {
    version: Version,
    has_5_bits: bool,
    tables: Vec<Table>,
    colors: Colors,
}

impl Known {
    fn new(version: Version, has_5_bits: bool) -> Known {
        let table = |(values, step)| match version {
            Version::Three => Table::New(Shares::new(values)),
            _ => Table::Old(Counts::new(values, step)),
        };
        Known {
            version,
            has_5_bits,
            tables: Kind::TABLES.map(table).into(),
            colors: match version {
                Version::Three => Colors::New(vec![Color::Once(Vec::new()); 3 << 12]),
                _ => Colors::Old(vec![None; 3 << 12]),
            },
        }
    }

    fn number(&mut self, reader: &mut impl Source, kind: Kind) -> Result<usize> {
        reader.number(kind, &mut self.tables[kind.index()])
    }

    /// The bits of a part that matter for the next ones.
    fn context(&self, part: u8) -> usize {
        usize::from(part >> if self.has_5_bits { 0 } else { 2 } & 63)
    }

    fn color(&mut self, reader: &mut impl Source, context: &mut Context) -> Result<u32> {
        let mut color = [0; 4];
        for (index, part) in color[..3].iter_mut().enumerate() {
            let place = index << 12 | context[0] << 6 | context[1];
            *part = match &mut self.colors {
                Colors::Old(parts) => {
                    let model = parts[place].get_or_insert_with(|| Box::new(Part::new()));
                    let total = model.total;
                    let (value, start, size) = model.take(reader.place(total)?)?;
                    reader.skip(start, size, total);
                    value as u8 & if self.has_5_bits { 31 } else { 255 }
                }
                Colors::New(parts) => match &mut parts[place] {
                    model @ Color::Once(_) => {
                        let value = reader.byte();
                        model.learn(value)?;
                        value
                    }
                    model => reader.part(model)?,
                },
            };
            let next = match self.version {
                Version::Three => usize::from(*part >> 2),
                _ => self.context(*part),
            };
            *context = [context[1], next];
        }
        Ok(u32::from_le_bytes(color))
    }

    /// The length of a run, which has a pixel at least.
    fn length(&mut self, reader: &mut impl Source, run: usize) -> Result<usize> {
        match self.number(reader, Kind::Length(run))? {
            0 => Err(Error::Invalid("the length of a run")),
            length => Ok(length),
        }
    }
}

/// A color that is as different from one as two others are.
fn slope(color: u32, [to, from]: [u32; 2]) -> u32 {
    let [color, to, from] = [color, to, from].map(u32::to_le_bytes);
    let part = |index: usize| {
        color[index]
            .wrapping_add(to[index])
            .wrapping_sub(from[index])
    };
    u32::from_le_bytes([part(0), part(1), part(2), 0])
}

#[derive(Default)]
pub(crate) struct Pressor {
    known: Option<Known>,
    /// The pixels from the bottom left to the top right.
    pixels: Vec<u32>,
    width: usize,
    height: usize,
}

const OUTSIDE: Error = Error::Invalid("a run leaves the picture");

impl Pressor {
    /// The color of a pixel in a run. The one before it is always on the left, or the last one
    /// of the row before.
    #[inline(always)]
    fn color(&self, run: usize, color: u32, place: usize) -> Result<u32> {
        let before = |distance: usize| {
            let place = place.checked_sub(distance).ok_or(OUTSIDE)?;
            self.pixels.get(place).copied().ok_or(OUTSIDE)
        };
        match run {
            0 => Ok(color),
            1 => before(1),
            2 => before(self.width),
            4 => Ok(slope(
                before(1)?,
                [before(self.width)?, before(self.width + 1)?],
            )),
            _ => before(self.width + 1),
        }
    }

    fn read_key(&mut self, known: &mut Known, reader: &mut impl Source) -> Result<()> {
        let (mut run, mut at) = (0, 0);
        let mut context = [0; 2];
        // The first row and a pixel of the second one only have colors.
        while at < self.width + 1 {
            let color = known.color(reader, &mut context)?;
            let length = known.length(reader, 0)?;
            let pixels = self.pixels.get_mut(at..at + length).ok_or(OUTSIDE)?;
            pixels.fill(color);
            at += length;
        }
        while at < self.pixels.len() {
            run = known.number(reader, Kind::Run(run))?;
            let mut color = match run {
                0 => known.color(reader, &mut context)?,
                3 => return Err(Error::Invalid("the kind of a run")),
                _ => 0,
            };
            for _ in 0..known.length(reader, run)? {
                color = self.color(run, color, at)?;
                *self.pixels.get_mut(at).ok_or(OUTSIDE)? = color;
                at += 1;
            }
            let [_, green, blue, _] = color.to_le_bytes();
            context = [green, blue].map(|part| known.context(part));
        }
        Ok(())
    }

    /// Reads which blocks change, and how.
    fn read_blocks(&self, known: &mut Known, reader: &mut impl Source) -> Result<Vec<u8>> {
        let count = self.width.div_ceil(16) * self.height.div_ceil(16);
        let mut number = || {
            let low = known.number(reader, Kind::Block)?;
            Ok(low | known.number(reader, Kind::Block)? << 8)
        };
        let (mut at, last) = (number()?, number()?);
        if at > last || last >= count {
            return Err(Error::Invalid("the number of a block"));
        }
        let mut blocks = vec![0; count];
        while at <= last {
            let change = known.number(reader, Kind::Change)? as u8;
            let count = known.number(reader, Kind::Blocks)?;
            if count == 0 {
                return Err(Error::Invalid("a number of blocks"));
            }
            blocks[at..]
                .iter_mut()
                .take(count)
                .for_each(|block| *block = change);
            at += count;
        }
        Ok(blocks)
    }

    fn read_changes(&mut self, known: &mut Known, reader: &mut impl Source) -> Result<()> {
        let blocks = self.read_blocks(known, reader)?;
        let (mut context, mut motion) = ([0; 2], [0; 2]);
        let columns = self.width.div_ceil(16);
        // Blocks come from the last picture, and not from what has changed in this one.
        let last = self.pixels.clone();
        for (number, change) in blocks.into_iter().enumerate().filter(|block| block.1 > 0) {
            let (x, y) = (16 * (number % columns), 16 * (number / columns));
            let mut sides = [0, 0, 15, 15];
            if change % 2 == 0 {
                for (index, side) in sides.iter_mut().enumerate() {
                    *side = known.number(reader, Kind::Side(index))?;
                }
            }
            let (left, right) = (x + sides[0], (x + sides[2] + 1).min(self.width));
            let (top, bottom) = (y + sides[1], (y + sides[3] + 1).min(self.height));
            if change <= 2 {
                if left >= self.width {
                    return Err(Error::Invalid("the place of a block"));
                }
                self.read_runs(
                    known,
                    reader,
                    &mut context,
                    [left, right, top, bottom],
                    &last,
                )?;
                continue;
            }
            let is_same = known.version == Version::Three && {
                let half = models::ALL / 2;
                let is_same = reader.place(models::ALL)? >= half;
                reader.skip(if is_same { half } else { 0 }, half, models::ALL);
                is_same
            };
            if !is_same {
                for (index, part) in motion.iter_mut().enumerate() {
                    *part = known.number(reader, Kind::Motion(index))? as isize - 256;
                }
            }
            let place = (
                left.checked_add_signed(motion[0]),
                top.checked_add_signed(motion[1]),
            );
            let (Some(from_x), Some(from_y)) = place else {
                return Err(Error::Invalid("a block moves too far"));
            };
            if from_x >= self.width || from_y >= self.height {
                return Err(Error::Invalid("a block moves too far"));
            }
            let count = right.saturating_sub(left).min(self.width - from_x);
            if count == 0 {
                continue;
            }
            for (to, from) in (top..bottom).zip(from_y..self.height) {
                let (to, from) = (to * self.width + left, from * self.width + from_x);
                self.pixels[to..to + count].copy_from_slice(&last[from..from + count]);
            }
        }
        Ok(())
    }

    /// Reads the runs of a rectangle.
    fn read_runs(
        &mut self,
        known: &mut Known,
        reader: &mut impl Source,
        context: &mut Context,
        [left, right, top, bottom]: [usize; 4],
        last: &[u32],
    ) -> Result<()> {
        let (mut x, mut y, mut run) = (left, top, 0);
        while y < bottom {
            run = known.number(reader, Kind::Run(run))?;
            let mut color = match run {
                0 => known.color(reader, context)?,
                _ => 0,
            };
            for _ in 0..known.length(reader, run)? {
                if y >= self.height {
                    return Err(OUTSIDE);
                }
                let place = y * self.width + x;
                color = match run {
                    3 => last[place],
                    _ => self.color(run, color, place)?,
                };
                self.pixels[place] = color;
                x += 1;
                if x >= right {
                    (x, y) = (left, y + 1);
                }
            }
            let [_, green, blue, _] = color.to_le_bytes();
            *context = [green, blue].map(|part| known.context(part));
        }
        Ok(())
    }

    /// Reads a packet. Returns whether nothing of the last picture is left.
    fn read(&mut self, data: &[u8], has_5_bits: bool) -> Result<IsWhole> {
        let key = match data[0] {
            2 => Some(Version::One),
            18 => Some(Version::Two),
            34 => Some(Version::Three),
            // All pixels have the same color.
            17 | 33 => {
                let mut data = Bytes(&data[1..]);
                let color = match has_5_bits {
                    true => {
                        let color = u32::from(data.small_word()?);
                        color >> 10 & 31 | (color >> 5 & 31) << 8 | (color & 31) << 16
                    }
                    false => {
                        let [a, b, c] = data.array()?;
                        u32::from_le_bytes([a, b, c, 0])
                    }
                };
                self.pixels.fill(color);
                return Ok(true);
            }
            1 => None,
            _ => return Err(Error::Unsupported("this version of ScreenPressor")),
        };
        if let Some(version) = key {
            self.known = Some(Known::new(version, has_5_bits));
        }
        let mut known = self.known.take().ok_or(Error::Missing("a key frame"))?;
        let skip = if known.version == Version::Three {
            1
        } else {
            2
        };
        let data = data.get(skip..).ok_or(Error::UnexpectedEnd)?;
        let reader = &mut Reader::new(data, known.version)?;
        match key {
            Some(_) => self.read_key(&mut known, reader)?,
            None => self.read_changes(&mut known, reader)?,
        }
        // After an error, nothing is known until the next key frame.
        self.known = Some(known);
        Ok(key.is_some())
    }
}

impl Record for Pressor {
    fn has_picture(&self, data: &[u8]) -> bool {
        // Nothing has changed.
        data[0] != 0
    }

    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        match bits {
            16 => Ok((Pixels::Bits15, 2)),
            _ => Ok((Pixels::Rgb, 3)),
        }
    }

    fn reset(&mut self) {
        *self = Pressor::default();
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        (self.width, self.height) = (screen.width, screen.height);
        self.pixels.resize(self.width * self.height, 0);
        let has_5_bits = screen.layout.1 == 2;
        let result = self.read(data, has_5_bits);
        let rows = screen.bytes.chunks_exact_mut(self.width * screen.layout.1);
        for (row, pixels) in rows.zip(self.pixels.chunks_exact(self.width).rev()) {
            for (bytes, color) in row.chunks_exact_mut(screen.layout.1).zip(pixels) {
                let [first, green, last, _] = color.to_le_bytes();
                if has_5_bits {
                    // Red comes first here.
                    let [red, green, blue] = [first, green, last].map(|part| u16::from(part & 31));
                    let color = red << 10 | green << 5 | blue;
                    bytes.copy_from_slice(&color.to_le_bytes());
                } else {
                    bytes.copy_from_slice(&[first, green, last]);
                }
            }
        }
        result
    }
}
