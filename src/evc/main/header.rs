//! What the headers of the Main profile have in addition.

use std::ops::RangeInclusive;

use crate::avs::residue::{read_number, read_signed};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::evc::{PictureKind, PictureSettings};

/// A part of a picture that is decoded on its own, in luma samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Tile {
    /// The same in a plane that is smaller by a power of two.
    pub fn shrink(self, shift: usize) -> Tile {
        Tile {
            x: self.x >> shift,
            y: self.y >> shift,
            width: self.width >> shift,
            height: self.height >> shift,
        }
    }
}

/// How blocks can be split into two or three parts. All sizes are powers of two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splits {
    pub least: u32,
    /// The longest block that is four times as long as wide.
    pub most_quarters: u32,
    /// The blocks that can have three parts.
    pub thirds: RangeInclusive<u32>,
}

/// The pictures of a list, as distances in time.
pub type List = Vec<i32>;

/// The tools that a video can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    /// The largest block as a power of two.
    pub tree_log: u32,
    pub splits: Option<Splits>,
    /// The sizes of blocks whose parts can go from right to left.
    pub reversed: Option<RangeInclusive<u32>>,
    /// Whether blocks can take the whole motion of others.
    pub has_merges: bool,
    /// Whether blocks can turn and zoom.
    pub has_turns: bool,
    /// Whether vectors can be less exact.
    pub has_precisions: bool,
    /// Whether the decoder searches for better vectors.
    pub has_search: bool,
    /// Whether the motion of others can be changed by a step.
    pub has_steps: bool,
    /// Whether the motion of earlier blocks can be used.
    pub has_recent: bool,
    /// Whether there are more directions for intra blocks.
    pub has_directions: bool,
    /// The largest block that can be copied from the same picture.
    pub copies: Option<u32>,
    /// Whether the models for bits have a good start, and depend on more.
    pub has_start: bool,
    /// Whether coefficients are coded from the last to the first.
    pub has_levels: bool,
    /// Whether the transform rounds after its first direction.
    pub has_rounding: bool,
    /// Whether there are transforms for blocks that differ more on one side.
    pub has_sides: bool,
    /// Whether the filter at edges looks at more samples.
    pub has_wide_edges: bool,
    pub has_adaptive_filter: bool,
    pub has_noise_filter: bool,
    /// Whether the stream says which pictures are used.
    pub has_lists: bool,
    /// How many bits of the time pictures have.
    pub time_bits: Option<u32>,
    /// Whether the quantizer changes for whole areas.
    pub has_areas: bool,
    pub has_range: bool,
    /// Lists that pictures can choose from.
    pub lists: [Vec<List>; 2],
}

const LIST_ERROR: Error = Error::Invalid("a list of pictures");

impl Tools {
    pub fn parse(bits: &mut BitReader) -> Result<Tools> {
        let (mut tree_log, mut splits) = (6, None);
        if bits.flag() {
            let [tree, least, quarters, thirds, least_third] =
                read_numbers(bits)?.map(|number| number.min(64));
            tree_log = 5 + tree;
            let least = 2 + least;
            if tree_log > 7 || least > tree_log || quarters > tree_log || thirds > tree_log {
                return Err(Error::Invalid("the size of the blocks"));
            }
            splits = Some(Splits {
                least,
                most_quarters: (tree_log - quarters).min(6),
                thirds: least + least_third + 2..=(tree_log - thirds).min(6),
            });
        }
        let least = splits.as_ref().map_or(2, |splits| splits.least);
        let reversed = match bits.flag() {
            true => {
                let [first, second] = read_numbers(bits)?;
                let most = tree_log.saturating_sub(first).min(6);
                Some(most.saturating_sub(second).max(least.max(4))..=most)
            }
            false => None,
        };
        let has_merges = bits.flag();
        let [has_turns, has_precisions, has_search, has_steps, has_recent] =
            [0; 5].map(|_| has_merges && bits.flag());
        let has_directions = bits.flag();
        let copies = match has_directions && bits.flag() {
            true => Some(read_number(bits)? + 2),
            false => None,
        };
        let has_start = bits.flag();
        let has_levels = has_start && bits.flag();
        let has_rounding = bits.flag();
        let has_sides = has_rounding && bits.flag();
        let [has_wide_edges, has_adaptive_filter, has_noise_filter] = [0; 3].map(|_| bits.flag());
        let [has_lists, has_times, has_areas, has_range] = [0; 4].map(|_| bits.flag());
        let time_bits = match has_times {
            true => Some(read_number(bits)? + 4),
            false => None,
        };
        if time_bits.is_some_and(|bits| bits > 16) {
            return Err(Error::Invalid("the time of pictures"));
        }
        Ok(Tools {
            tree_log,
            splits,
            reversed,
            has_merges,
            has_turns,
            has_precisions,
            has_search,
            has_steps,
            has_recent,
            has_directions,
            copies,
            has_start,
            has_levels,
            has_rounding,
            has_sides,
            has_wide_edges,
            has_adaptive_filter,
            has_noise_filter,
            has_lists,
            time_bits,
            has_areas,
            has_range,
            lists: Default::default(),
        })
    }

    /// Reads the lists, and returns how many pictures are kept.
    pub fn parse_lists(&mut self, bits: &mut BitReader) -> Result<usize> {
        let most = read_number(bits)? as usize + 1;
        if bits.flag() {
            return Err(Error::Unsupported("EVC with long-term references"));
        }
        if bits.flag() {
            return Err(Error::Unsupported(
                "EVC with the same lists for both directions",
            ));
        }
        for lists in &mut self.lists {
            let count = read_number(bits)?;
            if count > 64 {
                return Err(LIST_ERROR);
            }
            *lists = (0..count).map(|_| read_list(bits)).collect::<Result<_>>()?;
        }
        Ok(most)
    }

    /// Whether the order of the pictures depends on groups.
    pub fn needs_groups(&self) -> bool {
        !self.has_lists || self.time_bits.is_none()
    }

    /// The smallest block.
    pub fn least_size(&self) -> usize {
        self.splits.as_ref().map_or(4, |splits| 1 << splits.least)
    }
}

fn read_numbers<const COUNT: usize>(bits: &mut BitReader) -> Result<[u32; COUNT]> {
    let mut numbers = [0; COUNT];
    for number in &mut numbers {
        *number = read_number(bits)?;
    }
    Ok(numbers)
}

fn read_list(bits: &mut BitReader) -> Result<List> {
    let count = read_number(bits)?;
    if count > 32 {
        return Err(LIST_ERROR);
    }
    let mut list = List::new();
    let mut distance = 0;
    for _ in 0..count {
        let step = read_number(bits)?.min(1 << 20) as i32;
        distance += if step != 0 && bits.flag() {
            -step
        } else {
            step
        };
        // Times are never this far apart.
        if distance.abs() > 1 << 16 {
            return Err(LIST_ERROR);
        }
        list.push(distance);
    }
    Ok(list)
}

/// How a picture is divided into tiles.
#[derive(Debug, Clone)]
pub struct Grid {
    counts: [usize; 2],
    /// The widths and the heights without the last ones, if they are not equal.
    sizes: Option<[Vec<usize>; 2]>,
    /// Whether the filters go over the edges between tiles.
    pub is_open: bool,
    /// How many bits the sizes of the tiles in bytes have.
    length: u32,
}

impl Grid {
    pub fn parse(bits: &mut BitReader) -> Result<Grid> {
        let counts = read_numbers(bits)?.map(|number: u32| number as usize + 1);
        // No level allows more.
        if counts[0] > 20 || counts[1] > 22 {
            return Err(Error::Invalid("the number of tiles"));
        }
        let sizes = match bits.flag() {
            true => None,
            false => {
                let mut sizes = [Vec::new(), Vec::new()];
                for (sizes, count) in sizes.iter_mut().zip(counts) {
                    for _ in 1..count {
                        sizes.push(read_number(bits)? as usize + 1);
                    }
                }
                Some(sizes)
            }
        };
        let (is_open, length) = (bits.flag(), read_number(bits)? + 1);
        if length > 32 {
            return Err(Error::Invalid("the size of the tiles"));
        }
        Ok(Grid {
            counts,
            sizes,
            is_open,
            length,
        })
    }

    pub fn count(&self) -> usize {
        self.counts[0] * self.counts[1]
    }

    /// The tiles of a picture, row by row.
    pub fn tiles(&self, picture: (usize, usize), tree_log: u32) -> Result<Vec<Tile>> {
        let size = 1 << tree_log;
        let limits = |i: usize, whole: usize| {
            let (count, blocks) = (self.counts[i], whole.div_ceil(size));
            let mut limits = vec![0];
            match &self.sizes {
                None => limits.extend((1..=count).map(|number| number * blocks / count)),
                Some(sizes) => {
                    let mut end = 0;
                    limits.extend(sizes[i].iter().map(|size| {
                        end += size;
                        end
                    }));
                    limits.push(blocks);
                }
            }
            if limits.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(Error::Invalid("the size of the tiles"));
            }
            let limits = limits.iter().map(|limit| (limit * size).min(whole));
            Ok(limits.collect::<Vec<_>>())
        };
        let (columns, rows) = (limits(0, picture.0)?, limits(1, picture.1)?);
        let rows = rows.windows(2).flat_map(|row| {
            columns.windows(2).map(|column| Tile {
                x: column[0],
                y: row[0],
                width: column[1] - column[0],
                height: row[1] - row[0],
            })
        });
        Ok(rows.collect())
    }
}

/// The filters that a picture uses.
#[derive(Debug, Clone)]
pub struct Adaptive {
    pub luma: u32,
    /// Whether the largest blocks say if they use it.
    pub has_flags: bool,
    pub chroma: [Option<u32>; 2],
}

/// Which picture helps to find vectors, and which of its lists is used.
#[derive(Debug, Clone, Copy)]
pub struct Helper {
    pub list: usize,
    pub number: usize,
    pub source: usize,
}

/// What the header of a picture has in addition.
#[derive(Debug, Clone, Default)]
pub struct Details {
    /// The tiles in the order of the stream.
    pub tiles: Vec<usize>,
    /// The sizes of all but the last one in bytes.
    pub sizes: Vec<usize>,
    /// Whether steps can change which lists are used.
    pub has_groups: bool,
    pub adaptive: Option<Adaptive>,
    /// The last bits of the time.
    pub time: u32,
    pub lists: Option<[List; 2]>,
    /// How many pictures of each list are used.
    pub counts: [usize; 2],
    pub helper: Option<Helper>,
    /// What changes the limits of the filter at edges.
    pub edges: [i32; 2],
}

impl Details {
    /// Reads which tiles come.
    pub fn parse_tiles(&mut self, bits: &mut BitReader, settings: &PictureSettings) -> Result<()> {
        let Some(grid) = &settings.grid else {
            self.tiles = vec![0];
            return Ok(());
        };
        let error = Error::Invalid("the numbers of tiles");
        let count = grid.count();
        let find = |number: u32| {
            let place = match &settings.numbers {
                None => Some(number as usize).filter(|number| *number < count),
                Some(numbers) => numbers.iter().position(|other| *other == number),
            };
            place.ok_or(error)
        };
        let is_single = bits.flag();
        let first = bits.take(settings.number_length);
        if is_single {
            self.tiles = vec![find(first)?];
        } else if settings.has_any_order && bits.flag() {
            self.tiles = vec![find(first)?];
            let mut number = first;
            for _ in 0..read_number(bits)? + 1 {
                number += read_number(bits)? + 1;
                self.tiles.push(find(number)?);
            }
        } else {
            let (first, last) = (find(first)?, find(bits.take(settings.number_length))?);
            let [columns, rows] = grid.counts;
            let split = |tile: usize| (tile % columns, tile / columns);
            let (first, last) = (split(first), split(last));
            let width = (last.0 + columns - first.0) % columns + 1;
            let height = (last.1 + rows - first.1) % rows + 1;
            self.tiles = (0..width * height)
                .map(|number| {
                    let column = (first.0 + number % width) % columns;
                    (first.1 + number / width) % rows * columns + column
                })
                .collect();
        }
        let mut is_found = vec![false; count];
        self.tiles.iter().for_each(|tile| is_found[*tile] = true);
        match self.tiles.len() == count && !is_found.contains(&false) {
            true => Ok(()),
            false => Err(Error::Unsupported("EVC with several slices in a picture")),
        }
    }

    /// Reads what comes before the filter at edges.
    pub fn parse(
        &mut self,
        bits: &mut BitReader,
        tools: &Tools,
        settings: &PictureSettings,
        kind: PictureKind,
        is_key: bool,
        is_gray: bool,
    ) -> Result<()> {
        let is_intra = kind == PictureKind::Intra;
        self.has_groups = tools.has_steps && !is_intra && bits.flag();
        if tools.has_adaptive_filter && bits.flag() {
            let (luma, has_flags) = (bits.take(5), bits.flag());
            let planes = bits.take(2);
            let chroma = (planes != 0 && !is_gray).then(|| bits.take(5));
            self.adaptive = Some(Adaptive {
                luma,
                has_flags,
                chroma: [1, 2].map(|plane| chroma.filter(|_| planes & plane != 0)),
            });
        }
        if !is_key {
            self.time = bits.take(tools.time_bits.unwrap_or(0));
            if tools.has_lists {
                self.lists = Some(parse_lists(bits, tools, settings)?);
            }
        }
        if is_intra {
            return Ok(());
        }
        let is_both = kind == PictureKind::B;
        self.counts = settings.counts;
        if bits.flag() {
            for count in &mut self.counts[..1 + usize::from(is_both)] {
                *count = read_number(bits)? as usize + 1;
            }
        }
        if tools.has_merges && bits.flag() {
            let [list, source] = [0; 2].map(|_| usize::from(is_both && bits.flag()));
            self.helper = Some(Helper {
                list,
                number: usize::from(bits.flag()),
                source,
            });
        }
        Ok(())
    }

    /// Reads what comes after the filter at edges is switched on.
    pub fn parse_edges(&mut self, bits: &mut BitReader) -> Result<()> {
        self.edges = [read_signed(bits)?, read_signed(bits)?];
        Ok(())
    }

    /// Reads how large the tiles are, which comes at the end.
    pub fn parse_sizes(&mut self, bits: &mut BitReader, settings: &PictureSettings) {
        if let Some(grid) = &settings.grid {
            let sizes = (1..self.tiles.len()).map(|_| bits.take(grid.length) as usize + 1);
            self.sizes = sizes.collect();
        }
    }
}

/// Reads or chooses the lists of a picture.
fn parse_lists(
    bits: &mut BitReader,
    tools: &Tools,
    settings: &PictureSettings,
) -> Result<[List; 2]> {
    let mut choices = [None; 2];
    let mut lists = [List::new(), List::new()];
    for (i, list) in lists.iter_mut().enumerate() {
        let known = &tools.lists[i];
        if i == 0 || settings.has_second_choice {
            if !known.is_empty() && bits.flag() {
                let has_number = known.len() > 1;
                choices[i] = Some(if has_number {
                    read_number(bits)? as usize
                } else {
                    0
                });
            }
        } else {
            choices[i] = choices[0];
        }
        *list = match choices[i] {
            Some(number) => known.get(number).ok_or(LIST_ERROR)?.clone(),
            None => read_list(bits)?,
        };
    }
    Ok(lists)
}
