//! Images without losses. Each sample is predicted from those to the left and above, and only the
//! difference is stored.

use std::ops::Range;
use std::sync::Arc;

use super::huffman::take_number;
use super::scan::{Grid, Scan, Tables};
use super::{Facts, Image, Pixel};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::{FrameInfo, Samples};
use crate::picture::{Picture, Plane};
use crate::vlc::Vlc;

/// Guesses a sample from those around it.
#[inline(always)]
fn predict(how: usize, left: i32, above: i32, corner: i32) -> i32 {
    match how {
        1 => left,
        2 => above,
        3 => corner,
        4 => left + above - corner,
        5 => left + ((above - corner) >> 1),
        6 => above + ((left - corner) >> 1),
        _ => (left + above) >> 1,
    }
}

/// Reads the difference to a guess.
#[inline(always)]
fn read_difference(table: &Vlc, bits: &mut BitReader) -> Result<i32> {
    match table.read(bits)? {
        size @ 0..=15 => Ok(take_number(bits, size.into())),
        // There is only one of this size.
        16 => Ok(1 << 15),
        _ => Err(Error::Invalid("a difference is too large")),
    }
}

/// How many bits are looked up at once for a code and its difference together.
const SHORT_BITS: u32 = 12;

/// Finds all differences that are short, and how many bits they have with their codes. For the
/// others that is 0.
fn short_differences(table: &Vlc) -> Vec<(i16, u8)> {
    let read = |start: u16| {
        let data = (start << (16 - SHORT_BITS)).to_be_bytes();
        let mut bits = BitReader::new(&data);
        let difference = read_difference(table, &mut bits);
        match (difference.map(i16::try_from), bits.position()) {
            (Ok(Ok(difference)), size) if size <= SHORT_BITS as usize => (difference, size as u8),
            _ => (0, 0),
        }
    };
    (0..1 << SHORT_BITS).map(read).collect()
}

/// A component of a scan.
struct Part<'a> {
    table: &'a Vlc,
    /// Only if there are enough samples to make this worth it.
    short: Vec<(i16, u8)>,
    index: usize,
    plane: usize,
    /// The number of samples in each unit.
    across: usize,
    down: usize,
    /// The rows of differences for one row of units.
    differences: Vec<i32>,
}

impl<S: Pixel> Image<S> {
    /// The units of a scan. They have as many samples as they have blocks in other images.
    pub(super) fn lossless_grid(&self, scan: &Scan) -> Grid {
        match scan.components[..] {
            [chosen] => Grid {
                columns: self.components[chosen.index].visible_columns,
                rows: self.components[chosen.index].visible_rows,
            },
            _ => Grid {
                columns: self.width.div_ceil(self.components[0].across),
                rows: self.height.div_ceil(self.components[0].down),
            },
        }
    }

    /// Reads some of the units.
    pub(super) fn read_differences(
        &mut self,
        scan: &Scan,
        tables: &Tables,
        data: &[u8],
        units: Range<usize>,
        grid: Grid,
    ) -> Result<()> {
        let mut parts = Vec::new();
        for chosen in &scan.components {
            let component = &self.components[chosen.index];
            let table = tables.dc[chosen.dc_table].as_ref();
            let table = table.ok_or(Error::Invalid("there are no codes for a scan"))?;
            let (across, down) = match scan.components.len() {
                1 => (1, 1),
                _ => (component.across, component.down),
            };
            parts.push(Part {
                table,
                short: match units.len() >> (SHORT_BITS + 2) {
                    0 => Vec::new(),
                    _ => short_differences(table),
                },
                index: chosen.index,
                plane: component.plane,
                across,
                down,
                differences: vec![0; grid.columns * across * down],
            });
        }
        let mut bits = BitReader::new(data);
        let first_row = units.start / grid.columns;
        let first_column = units.start % grid.columns;
        for row in first_row..units.end.div_ceil(grid.columns) {
            let start = if row == first_row { first_column } else { 0 };
            let end = grid.columns.min(units.end - row * grid.columns);
            for column in start..end {
                for part in &mut parts {
                    for y in 0..part.down {
                        let first = part.across * (y * grid.columns + column);
                        for difference in &mut part.differences[first..][..part.across] {
                            let next = bits.peek(SHORT_BITS) as usize;
                            *difference = match part.short.get(next) {
                                Some(&(short, size @ 1..)) => {
                                    bits.skip(size.into());
                                    short.into()
                                }
                                _ => read_difference(part.table, &mut bits)?,
                            };
                        }
                    }
                }
            }
            bits.check()?;
            for part in &parts {
                let columns = part.across * start..part.across * end;
                let rows = part.differences.chunks_exact(part.across * grid.columns);
                for (row_in_unit, differences) in rows.enumerate() {
                    let y = part.down * row + row_in_unit;
                    // What was before the start of these units does not count. The first row can
                    // start in the middle, and then the next one has nothing above at first.
                    let lonely = match (row_in_unit, row - first_row) {
                        (0, 0) => columns.end,
                        (0, 1) => part.across * first_column,
                        _ => 0,
                    };
                    self.add_row(scan, part.plane, y, columns.clone(), lonely, differences);
                }
                let rows = part.down * row..part.down * (row + 1);
                self.components[part.index].lost[rows].fill(false);
            }
        }
        Ok(())
    }

    /// Adds differences to what they are for. The samples before `lonely` have nothing above.
    fn add_row(
        &mut self,
        scan: &Scan,
        plane: usize,
        y: usize,
        columns: Range<usize>,
        lonely: usize,
        differences: &[i32],
    ) {
        let (how, shift) = (scan.first, scan.shift);
        let mask = (1 << self.depth) - 1;
        let add = |guess: i32, difference: i32| (((guess >> shift) + difference) << shift) & mask;
        let plane = &mut self.picture.planes[plane];
        let width = plane.width;
        let start = (self.first_line + y * self.step) * width;
        let (before, row) = plane.samples.split_at_mut(start);
        let row = &mut row[..width];
        let above = match y {
            0 => &[][..],
            _ => &before[start - self.step * width..][..width],
        };
        let mut left = match columns.start < lonely {
            true => 1 << (self.depth - 1),
            false => i32::from(above[columns.start].to_word()),
        };
        let middle = lonely.clamp(columns.start, columns.end);
        for x in columns.start..middle {
            left = add(left, differences[x]);
            row[x] = S::from_word(left as u16);
        }
        if middle == columns.end {
            return;
        }
        let mut corner = 0;
        for (index, x) in (middle..columns.end).enumerate() {
            let up = i32::from(above[x].to_word());
            // The first sample of a row has nothing to the left.
            let guess = match index == 0 && middle == columns.start {
                true => up,
                false => {
                    if index == 0 {
                        corner = i32::from(above[x - 1].to_word());
                    }
                    predict(how, left, up, corner)
                }
            };
            left = add(guess, differences[x]);
            row[x] = S::from_word(left as u16);
            corner = up;
        }
    }
}

/// Turns differences between colors back, and makes samples as small as they can be.
pub(super) fn finish(picture: &Arc<Picture<u16>>, facts: &Facts, info: &mut FrameInfo) -> Samples {
    let depth = info.bit_depth;
    let is_rgb = facts.color.matrix == 0 && picture.planes.len() >= 3;
    if is_rgb && depth == 9 {
        info.bit_depth = 8;
        return Samples::Bytes(Arc::new(add_green(picture, facts.has_differences)));
    }
    if depth > 8 {
        return Samples::Words(picture.clone());
    }
    info.bit_depth = 8;
    let most = (1 << depth) - 1;
    let is_even = picture.planes.len() == 1 || is_rgb;
    let byte = |&value: &u16| match is_even {
        true => ((u32::from(value) * 255 + most / 2) / most) as u8,
        // Gray has to stay in the middle.
        false => (value << (8 - depth)) as u8,
    };
    let planes = picture.planes.iter().map(|plane| Plane {
        samples: match depth {
            8 => plane.samples.iter().map(|&value| value as u8).collect(),
            _ => plane.samples.iter().map(byte).collect(),
        },
        width: plane.width,
        height: plane.height,
    });
    Samples::Bytes(Arc::new(Picture {
        chroma: picture.chroma,
        planes: planes.collect(),
    }))
}

/// Here there is something like the brightness in place of red, and the differences of blue and
/// red to green in place of green and blue. The differences by Pegasus can be negative, and the
/// others have 256 added.
fn add_green(picture: &Picture<u16>, is_pegasus: bool) -> Picture<u8> {
    let mut colors = Picture {
        chroma: picture.chroma,
        planes: Vec::new(),
    };
    let bytes = |index: usize| {
        let plane: &Plane<u16> = &picture.planes[index];
        Plane {
            samples: plane.samples.iter().map(|&value| value as u8).collect(),
            width: plane.width,
            height: plane.height,
        }
    };
    colors.planes.extend((0..picture.planes.len()).map(bytes));
    let [green, blue, red, ..] = &mut colors.planes[..] else {
        return colors;
    };
    let [first, second, third] = [2, 0, 1].map(|index| &picture.planes[index].samples);
    let samples = green.samples.iter_mut();
    let samples = samples.zip(&mut blue.samples).zip(&mut red.samples);
    let values = first.iter().zip(second).zip(third);
    let added = if is_pegasus { 0 } else { 512 };
    for (((green, blue), red), ((&first, &second), &third)) in samples.zip(values) {
        let [first, second, third] = [first, second, third].map(i32::from);
        let value = first - ((second + third - added) >> 2);
        *green = value as u8;
        *blue = (second + value) as u8;
        *red = (third + value) as u8;
    }
    colors
}
