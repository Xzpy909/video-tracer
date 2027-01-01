//! What is different between two pictures of an IFF animation. There are many ways to store it,
//! with numbers from 3 to 108. In most, every plane has commands of its own.

use super::*;

/// The planes of a picture. All planes of a row come before the next row.
#[derive(Clone, Default)]
pub(crate) struct Planes {
    pub data: Vec<u8>,
    /// The bytes of one plane of a row, always an even number.
    pub row_size: usize,
    pub height: usize,
    count: usize,
    /// The bytes of a row without the one at its end that only fills it up. Places in most
    /// differences count with it.
    short_row: usize,
}

const KIND: Error = Error::Unsupported("this kind of difference");

fn long(bytes: &mut Bytes) -> Result<usize> {
    Ok(u32::from_be_bytes(bytes.array()?) as usize)
}

fn from(data: &[u8], start: usize) -> Result<Bytes<'_>> {
    data.get(start..).map(Bytes).ok_or(Error::UnexpectedEnd)
}

impl Planes {
    pub fn new(width: usize, height: usize, count: usize) -> Planes {
        let row_size = width.div_ceil(16) * 2;
        Planes {
            data: vec![0; row_size * count * height],
            row_size,
            height,
            count,
            short_row: width.div_ceil(8),
        }
    }

    pub fn row(&self, y: usize, plane: usize) -> &[u8] {
        &self.data[(y * self.count + plane) * self.row_size..][..self.row_size]
    }

    pub fn row_mut(&mut self, y: usize, plane: usize) -> &mut [u8] {
        &mut self.data[(y * self.count + plane) * self.row_size..][..self.row_size]
    }

    pub fn rows_mut(&mut self) -> impl Iterator<Item = &mut [u8]> {
        self.data.chunks_exact_mut(self.row_size.max(1))
    }

    /// From a pixel to the one below.
    fn pitch(&self) -> usize {
        self.row_size * self.count
    }

    fn put(&mut self, at: usize, data: &[u8]) -> Result<()> {
        let place = at..at.saturating_add(data.len());
        self.data
            .get_mut(place)
            .ok_or(OUTSIDE)?
            .copy_from_slice(data);
        Ok(())
    }

    /// Where a byte is, if `place` counts the bytes of only one plane.
    fn place(&self, place: usize, row_size: usize, plane: usize) -> usize {
        place / row_size * self.pitch() + place % row_size + plane * self.row_size
    }

    /// Changes the picture.
    pub fn change(&mut self, kind: u8, flags: u32, data: &[u8]) -> Result<()> {
        let is_long = flags & 1 != 0;
        let is_interlaced = flags & 0x40 != 0;
        match kind {
            3 => self.change_row_words(data),
            5 => self.change_columns(data, 1, 1, false, flags == 2),
            7 => self.change_columns(data, if is_long { 4 } else { 2 }, 1, true, false),
            8 if is_long => self.change_columns(data, 4, 4, false, false),
            8 => self.change_columns(data, 2, 2, false, false),
            b'J' => self.change_groups(data),
            b'd' if !is_interlaced => self.change_lists::<4>(data),
            b'e' if !is_interlaced => self.change_lists::<2>(data),
            b'l' => self.change_word_lists(data, !is_long),
            _ => Err(KIND),
        }
    }

    /// Kind 3: skips and words, from left to right.
    fn change_row_words(&mut self, data: &[u8]) -> Result<()> {
        let mut starts = Bytes(data);
        for plane in 0..self.count {
            let start = long(&mut starts)?;
            if start == 0 {
                continue;
            }
            let mut bytes = from(data, start)?;
            let mut at = 0;
            loop {
                let skip = bytes.word()?;
                if skip == 0xffff {
                    break;
                }
                let skip = skip as i16;
                let mut count = 1;
                if skip < 0 {
                    at += 2 * usize::from((skip + 2).unsigned_abs());
                    count = bytes.word()?;
                } else {
                    at += 2 * skip as usize;
                }
                for _ in 0..count {
                    if skip < 0 {
                        at += 2;
                    }
                    let place = self.place(at, self.row_size, plane);
                    self.put(place, bytes.take(2)?)?;
                }
            }
        }
        Ok(())
    }

    /// Kinds 5, 7 and 8: each column has a number of commands, which are skips, runs and new data
    /// from top to bottom. `wide` is the width of a column, and `size` that of a command.
    fn change_columns(
        &mut self,
        data: &[u8],
        wide: usize,
        size: usize,
        has_other_data: bool,
        is_xor: bool,
    ) -> Result<()> {
        let mut starts = Bytes(data);
        let mut data_starts = from(data, if has_other_data { 32 } else { 0 })?;
        for plane in 0..self.count {
            let start = long(&mut starts)?;
            let data_start = long(&mut data_starts)?;
            if start == 0 {
                continue;
            }
            let mut commands = from(data, start)?;
            let mut other = match has_other_data {
                true => Some(from(data, data_start)?),
                false => None,
            };
            for left in (0..self.row_size).step_by(wide) {
                let mut at = plane * self.row_size + left;
                // With four bytes, the last column can be narrow.
                let narrow = wide.min(self.row_size - left);
                let is_narrow = narrow < wide;
                let top = match (size, is_narrow) {
                    (1, _) => 0x80,
                    (4, false) => 0x8000_0000,
                    _ => 0x8000,
                };
                let read = |bytes: &mut Bytes, size| -> Result<usize> {
                    Ok(match size {
                        1 => bytes.byte()?.into(),
                        2 => bytes.word()?.into(),
                        _ => long(bytes)?,
                    })
                };
                // New data, without what fills it up.
                let fill = if has_other_data { wide - narrow } else { 0 };
                for _ in 0..read(&mut commands, size)? {
                    let command = read(&mut commands, size)?;
                    if command > 0 && command < top {
                        at = at.saturating_add(command * self.pitch());
                        continue;
                    }
                    let mut run = None;
                    let count = match command {
                        0 => {
                            let count = read(&mut commands, size.min(narrow))?;
                            let bytes = other.as_mut().unwrap_or(&mut commands);
                            run = Some(bytes.take(narrow)?);
                            bytes.take(fill)?;
                            count
                        }
                        _ => command & (top - 1),
                    };
                    for _ in 0..count {
                        let new = match run {
                            Some(run) => run,
                            None => {
                                let bytes = other.as_mut().unwrap_or(&mut commands);
                                let new = bytes.take(narrow)?;
                                bytes.take(fill)?;
                                new
                            }
                        };
                        match is_xor {
                            true => *self.data.get_mut(at).ok_or(OUTSIDE)? ^= new[0],
                            false => self.put(at, new)?,
                        }
                        at += self.pitch();
                    }
                }
            }
        }
        Ok(())
    }

    /// Kind J, of the program Movie Setter: groups of bytes with all planes together.
    fn change_groups(&mut self, data: &[u8]) -> Result<()> {
        let mut bytes = Bytes(data);
        // Small pictures are in the middle of a screen with 320 pixels.
        let (row_size, left) = match 40usize.saturating_sub(self.short_row) / 2 {
            0 => (self.short_row, 0),
            left => (40, left),
        };
        loop {
            let kind = bytes.word()?;
            if kind == 0 {
                return Ok(());
            }
            let is_xor = bytes.word()? != 0;
            let (rows, wide) = match kind {
                1 => (bytes.word()?, 1),
                2 => (bytes.word()?, bytes.word()?.into()),
                _ => return Err(KIND),
            };
            for _ in 0..bytes.word()? {
                let place = self.place(bytes.word()?.into(), row_size, 0);
                let mut at = place.checked_sub(left).ok_or(OUTSIDE)?;
                let size = usize::from(rows) * self.count * wide;
                for new in bytes.take(size)?.chunks_exact(wide.max(1)) {
                    let old = self.data.get_mut(at..at + wide).ok_or(OUTSIDE)?;
                    for (old, new) in old.iter_mut().zip(new) {
                        *old = if is_xor { *old ^ new } else { *new };
                    }
                    at += self.row_size;
                }
                bytes.take(size % 2)?;
            }
        }
    }

    /// Kinds d and e: a list of places for each plane, and a run or new data from there down. `N`
    /// is the size of the numbers and of the data.
    fn change_lists<const N: usize>(&mut self, data: &[u8]) -> Result<()> {
        let mut starts = Bytes(data);
        let read = |bytes: &mut Bytes| -> Result<i32> {
            Ok(match N {
                2 => i32::from(bytes.word()? as i16),
                _ => i32::from_be_bytes(bytes.array()?),
            })
        };
        for plane in 0..self.count {
            let start = long(&mut starts)?;
            if start == 0 {
                continue;
            }
            let mut bytes = from(data, start)?;
            for _ in 0..read(&mut bytes)? {
                let count = read(&mut bytes)?;
                let mut at = self.place(long(&mut bytes)?, self.short_row, plane);
                let run = match count {
                    0.. => Some(bytes.array::<N>()?),
                    _ => None,
                };
                for _ in 0..count.unsigned_abs() {
                    let new = match run {
                        Some(run) => run,
                        None => bytes.array()?,
                    };
                    self.put(at, &new)?;
                    at += self.pitch();
                }
            }
        }
        Ok(())
    }

    /// Kind l: the same with words, and the data apart. They go down or to the right.
    fn change_word_lists(&mut self, data: &[u8], is_down: bool) -> Result<()> {
        let mut starts = Bytes(data);
        let mut place_starts = from(data, 32)?;
        let step = match is_down {
            true => self.short_row * self.count,
            false => 2,
        };
        for plane in 0..self.count {
            let start = 2 * long(&mut starts)?;
            let place_start = 2 * long(&mut place_starts)?;
            if start == 0 {
                continue;
            }
            let mut words = from(data, start)?;
            let mut places = from(data, place_start)?;
            loop {
                let place = places.word()?;
                if place == 0xffff {
                    break;
                }
                let mut at = self.place(2 * usize::from(place), self.short_row, plane);
                let count = places.word()? as i16;
                let run = match count {
                    0.. => None,
                    _ => Some(words.take(2)?),
                };
                for _ in 0..count.unsigned_abs() {
                    let new = match run {
                        Some(run) => run,
                        None => words.take(2)?,
                    };
                    self.put(at, new)?;
                    at += step;
                }
            }
        }
        Ok(())
    }
}
