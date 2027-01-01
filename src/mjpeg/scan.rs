//! The coefficients of an image. They come in one or more scans, and each scan can
//! have parts that are independent of each other.

use std::sync::LazyLock;

use super::arithmetic::{self, Conditions};
use super::huffman::take_number;
use super::{Image, Kind, Pixel, tables};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::idct;
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// What the header of a scan says.
#[derive(Debug)]
pub(super) struct Scan {
    pub components: Vec<ScanComponent>,
    /// The first and the last coefficient, in the order in which they are stored.
    pub first: usize,
    pub last: usize,
    /// How many of the lowest bits are left to later scans.
    pub shift: u32,
    /// Whether there are several scans for a block.
    pub is_progressive: bool,
    /// Whether an earlier scan had the bits above.
    pub is_refinement: bool,
    /// A bit for each unit, where 0 is for one that stays as it is in the last picture. Without
    /// any bits, the scan has all units.
    pub changed: Vec<u8>,
}

impl Scan {
    fn has_unit(&self, unit: usize) -> bool {
        let bits = self.changed.get(unit / 8);
        bits.is_none_or(|bits| bits << (unit % 8) & 0x80 != 0)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ScanComponent {
    /// Which one of the image.
    pub index: usize,
    pub dc_table: usize,
    pub ac_table: usize,
}

/// The codes of the current image, or those before it.
pub(super) struct Tables {
    pub dc: [Option<Vlc>; 4],
    pub ac: [Option<Vlc>; 4],
    /// For images without such codes.
    pub conditions: Conditions,
}

/// Data between two markers, with nothing in it but codes.
struct Part {
    /// How many others there should be before this one.
    number: usize,
    bytes: Vec<u8>,
}

/// Splits the data of a scan at the markers for a restart. Gives the number of bytes
/// up to the next other marker too.
fn split(data: &[u8]) -> (Vec<Part>, usize) {
    let part = |number| Part {
        number,
        bytes: Vec::new(),
    };
    let mut parts = vec![part(0)];
    let mut at = 0;
    while at < data.len() {
        let size = data[at..].iter().position(|&byte| byte == 0xff);
        let end = size.map_or(data.len(), |size| at + size);
        let last = parts.last_mut().unwrap();
        last.bytes.extend(&data[at..end]);
        at = end;
        let after = data[at..].iter().position(|&byte| byte != 0xff);
        let Some(after) = after else {
            return (parts, data.len());
        };
        match data[at + after] {
            0 => last.bytes.push(0xff),
            marker @ 0xd0..=0xd7 => {
                // They count from 0 to 7 again and again, so it shows if a few
                // are lost.
                let next = last.number + 1;
                let lost = usize::from(marker - 0xd0).wrapping_sub(next - 1) % 8;
                parts.push(part(if lost < 4 { next + lost } else { next }));
            }
            _ => return (parts, at),
        }
        at += after + 1;
    }
    (parts, at)
}

/// Where the blocks of a scan are.
#[derive(Clone, Copy)]
pub(super) struct Grid {
    pub columns: usize,
    pub rows: usize,
}

/// What is known while reading a part.
#[derive(Default)]
struct State {
    /// The first coefficient of the last block of each component in the scan.
    dc: [i32; 4],
    /// How many of the next blocks have no more coefficients.
    empty_blocks: u32,
}

impl<S: Pixel> Image<S> {
    fn grid(&self, scan: &Scan) -> Grid {
        match scan.components[..] {
            _ if self.process.kind == Kind::Lossless => self.lossless_grid(scan),
            // Only those blocks that are in the picture.
            [ScanComponent { index, .. }] => Grid {
                columns: self.components[index].visible_columns,
                rows: self.components[index].visible_rows,
            },
            _ => Grid {
                columns: self.columns,
                rows: self.rows,
            },
        }
    }

    /// Decodes a scan, and returns the size of its data.
    pub(super) fn read_scan(
        &mut self,
        scan: &Scan,
        tables: &Tables,
        restart_interval: usize,
        data: &[u8],
    ) -> (usize, Result<()>) {
        let (mut parts, size) = split(data);
        let grid = self.grid(scan);
        let count = grid.columns * grid.rows;
        let interval = match restart_interval {
            0 => {
                // The markers have no meaning then.
                let rest = parts.split_off(1);
                parts[0]
                    .bytes
                    .extend(rest.into_iter().flat_map(|part| part.bytes));
                count
            }
            interval => interval,
        };
        let mut result = Ok(());
        let mut end = 0;
        for part in &parts {
            let start = part.number.saturating_mul(interval);
            if start >= count {
                break;
            }
            end = count.min(start + interval);
            let read = self.read_part(scan, tables, &part.bytes, start..end, grid);
            result = result.and(read);
        }
        if end < count {
            result = result.and(Err(Error::UnexpectedEnd));
        }
        (size, result)
    }

    /// Decodes a scan whose data has no markers.
    pub(super) fn read_plain_scan(
        &mut self,
        scan: &Scan,
        tables: &Tables,
        data: &[u8],
    ) -> Result<()> {
        let grid = Grid {
            columns: self.columns,
            rows: self.rows,
        };
        self.read_part(scan, tables, data, 0..grid.columns * grid.rows, grid)
    }

    fn read_part(
        &mut self,
        scan: &Scan,
        tables: &Tables,
        data: &[u8],
        units: std::ops::Range<usize>,
        grid: Grid,
    ) -> Result<()> {
        if self.process.kind == Kind::Lossless {
            return self.read_differences(scan, tables, data, units, grid);
        }
        let mut source = match self.process.is_arithmetic {
            true => Source::Arithmetic(Box::new(arithmetic::Reader::new(data))),
            false => Source::Codes(BitReader::new(data), State::default()),
        };
        for unit in units {
            let (column, row) = (unit % grid.columns, unit / grid.columns);
            let has_unit = scan.has_unit(unit);
            for (place, component) in scan.components.iter().enumerate() {
                let (across, down) = match scan.components.len() {
                    1 => (1, 1),
                    _ => {
                        let component = &self.components[component.index];
                        (component.across, component.down)
                    }
                };
                for number in 0..across * down {
                    let x = across * column + number % across;
                    let y = down * row + number / across;
                    if has_unit {
                        self.read_block(scan, tables, place, (x, y), &mut source)?;
                    } else {
                        let component = &mut self.components[component.index];
                        component.lost[y * component.columns + x] = false;
                    }
                }
            }
        }
        Ok(())
    }

    fn read_block(
        &mut self,
        scan: &Scan,
        tables: &Tables,
        place: usize,
        (x, y): (usize, usize),
        source: &mut Source,
    ) -> Result<()> {
        let chosen = scan.components[place];
        let component = &mut self.components[chosen.index];
        let number = y * component.columns + x;
        let (bits, state) = match source {
            Source::Codes(bits, state) => (bits, state),
            Source::Arithmetic(reader) => {
                let conditions = &tables.conditions;
                if self.process.kind == Kind::Progressive {
                    let block = &mut component.blocks[number];
                    reader.read(scan, place, conditions, block)?;
                    if scan.first == 0 {
                        component.lost[number] = false;
                    }
                    return Ok(());
                }
                let mut block = [0; 64];
                reader.read(scan, place, conditions, &mut block)?;
                let first = i32::from(block[0]) * i32::from(component.weights[0]);
                for (&place, &weight) in ZIGZAG.iter().zip(&component.weights).skip(1) {
                    let value = &mut block[usize::from(place)];
                    *value = value.wrapping_mul(weight as i16);
                }
                self.show_block(chosen.index, (x, y), first, block);
                return Ok(());
            }
        };
        let missing = Error::Invalid("there are no codes for a scan");
        let dc_table = || tables.dc[chosen.dc_table].as_ref().ok_or(missing);
        let ac_table = || tables.ac[chosen.ac_table].as_ref().ok_or(missing);
        let dc = &mut state.dc[place];
        if self.process.kind != Kind::Progressive {
            let mut block = [0; 64];
            read_dc(dc_table()?, bits, dc)?;
            let first = dc.wrapping_mul(component.weights[0].into());
            read_all_ac(ac_table()?, bits, &component.weights, &mut block)?;
            bits.check()?;
            self.show_block(chosen.index, (x, y), first, block);
            return Ok(());
        }
        let block = &mut component.blocks[number];
        match (scan.first, scan.is_refinement) {
            (0, false) => {
                read_dc(dc_table()?, bits, dc)?;
                block[0] = dc.wrapping_shl(scan.shift) as i16;
            }
            (0, true) => block[0] |= (bits.take(1) << scan.shift) as i16,
            (_, false) => read_ac(ac_table()?, bits, scan, block, &mut state.empty_blocks)?,
            (_, true) => refine_ac(ac_table()?, bits, scan, block, &mut state.empty_blocks)?,
        }
        bits.check()?;
        if scan.first == 0 {
            component.lost[number] = false;
        }
        Ok(())
    }

    /// Puts a block into the picture. `first` is its first coefficient.
    #[inline(always)]
    fn show_block(
        &mut self,
        index: usize,
        (x, y): (usize, usize),
        first: i32,
        mut block: idct::Block,
    ) {
        let component = &mut self.components[index];
        component.lost[y * component.columns + x] = false;
        // Gray is 0 in the stream, but 128 in a picture with 8 bits.
        let first = first.saturating_add(4 << self.depth);
        block[0] = first.clamp(-32768, 32767) as i16;
        let plane = &mut self.picture.planes[component.plane];
        let stride = plane.width * self.step;
        let start = self.first_line * plane.width + 8 * (y * stride + x);
        S::put(&mut block, &mut plane.samples[start..], stride);
    }
}

/// Where coefficients come from.
enum Source<'a> {
    Codes(BitReader<'a>, State),
    Arithmetic(Box<arithmetic::Reader<'a>>),
}

/// The codes that images have without their own, for luma, and for Cb and Cr: those of the first
/// coefficient, and the others.
type UsualTables = [(Vlc, Vlc); 2];

static USUAL_TABLES: LazyLock<Result<UsualTables>> = LazyLock::new(|| {
    Ok([
        (tables::DC_LUMA.table()?, tables::AC_LUMA.table()?),
        (tables::DC_CHROMA.table()?, tables::AC_CHROMA.table()?),
    ])
});

/// Reads the blocks of an image without headers, for formats that have them in an order of their
/// own.
pub(crate) struct BlockReader<'a> {
    bits: BitReader<'a>,
    tables: &'static UsualTables,
    dc: [i32; 3],
}

impl<'a> BlockReader<'a> {
    pub fn new(data: &'a [u8]) -> Result<BlockReader<'a>> {
        Ok(BlockReader {
            bits: BitReader::new(data),
            tables: USUAL_TABLES.as_ref().map_err(|&error| error)?,
            dc: [0; 3],
        })
    }

    pub fn read(
        &mut self,
        plane: usize,
        weights: &[u16; 64],
        block: &mut idct::Block,
    ) -> Result<()> {
        let (dc, ac) = &self.tables[plane.min(1)];
        read_dc(dc, &mut self.bits, &mut self.dc[plane])?;
        let first = self.dc[plane].wrapping_mul(weights[0].into());
        block[0] = first.wrapping_add(1024) as i16;
        read_all_ac(ac, &mut self.bits, weights, block)?;
        self.bits.check()
    }
}

/// Reads the difference to the first coefficient of the block before.
#[inline(always)]
fn read_dc(table: &Vlc, bits: &mut BitReader, dc: &mut i32) -> Result<()> {
    let size = table.read(bits)?;
    if size > 15 {
        return Err(Error::Invalid("a coefficient is too large"));
    }
    *dc = dc.wrapping_add(take_number(bits, size.into()));
    Ok(())
}

/// Reads all other coefficients of a block, and multiplies them with their weights.
#[inline(always)]
fn read_all_ac(
    table: &Vlc,
    bits: &mut BitReader,
    weights: &[u16; 64],
    block: &mut idct::Block,
) -> Result<()> {
    let mut at = 1;
    while at < 64 {
        let code = table.read(bits)?;
        let (zeros, size) = (usize::from(code >> 4), u32::from(code & 15));
        if size == 0 {
            if zeros < 15 {
                break;
            }
            at += 16;
            continue;
        }
        at += zeros;
        let value = take_number(bits, size);
        let place = ZIGZAG.get(at).ok_or(TOO_MANY)?;
        block[usize::from(*place)] = value.wrapping_mul(weights[at].into()) as i16;
        at += 1;
    }
    Ok(())
}

const TOO_MANY: Error = Error::Invalid("too many coefficients");

/// Reads how many blocks have no more coefficients, including this one.
fn read_empty_blocks(bits: &mut BitReader, size: usize) -> u32 {
    (1 << size) + bits.take(size as u32)
}

/// Reads some of the coefficients of a block for the first time.
fn read_ac(
    table: &Vlc,
    bits: &mut BitReader,
    scan: &Scan,
    block: &mut idct::Block,
    empty_blocks: &mut u32,
) -> Result<()> {
    if *empty_blocks > 0 {
        *empty_blocks -= 1;
        return Ok(());
    }
    let mut at = scan.first;
    while at <= scan.last {
        let code = table.read(bits)?;
        let (zeros, size) = (usize::from(code >> 4), u32::from(code & 15));
        if size == 0 {
            if zeros < 15 {
                *empty_blocks = read_empty_blocks(bits, zeros) - 1;
                break;
            }
            at += 16;
            continue;
        }
        at += zeros;
        if at > scan.last {
            return Err(TOO_MANY);
        }
        block[usize::from(ZIGZAG[at])] = (take_number(bits, size) << scan.shift) as i16;
        at += 1;
    }
    Ok(())
}

/// Reads one more bit of coefficients that are not 0, and new ones that have only
/// this bit.
fn refine_ac(
    table: &Vlc,
    bits: &mut BitReader,
    scan: &Scan,
    block: &mut idct::Block,
    empty_blocks: &mut u32,
) -> Result<()> {
    let bit = 1i16 << scan.shift;
    let refine = |value: &mut i16, bits: &mut BitReader| {
        if bits.flag() {
            let change = if *value < 0 { -bit } else { bit };
            *value = value.wrapping_add(change);
        }
    };
    let mut at = scan.first;
    while *empty_blocks == 0 && at <= scan.last {
        let code = table.read(bits)?;
        let (mut zeros, size) = (usize::from(code >> 4), code & 15);
        let new = match (size, zeros) {
            (0, 0..15) => {
                *empty_blocks = read_empty_blocks(bits, zeros);
                break;
            }
            (0, _) => 0,
            _ if bits.flag() => bit,
            _ => -bit,
        };
        // Coefficients that are known already do not count as zeros.
        loop {
            if at > scan.last {
                return Err(TOO_MANY);
            }
            let value = &mut block[usize::from(ZIGZAG[at])];
            at += 1;
            if *value != 0 {
                refine(value, bits);
            } else if zeros > 0 {
                zeros -= 1;
            } else {
                *value = new;
                break;
            }
        }
    }
    if *empty_blocks > 0 {
        *empty_blocks -= 1;
        for &place in ZIGZAG.get(at..=scan.last).unwrap_or(&[]) {
            let value = &mut block[usize::from(place)];
            if *value != 0 {
                refine(value, bits);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_split_at_markers() {
        let data = [
            1, 0xff, 0, 2, 0xff, 0xd0, 3, 0xff, 0xff, 0xd3, 0xff, 0, 0xff, 0xd9, 4,
        ];
        let (parts, size) = split(&data);
        let parts: Vec<_> = parts
            .into_iter()
            .map(|part| (part.number, part.bytes))
            .collect();
        // Two parts are lost before the last one.
        assert_eq!(
            parts,
            [(0, vec![1, 0xff, 2]), (1, vec![3]), (4, vec![0xff])]
        );
        assert_eq!(size, 12);
    }
}
