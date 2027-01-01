//! The headers of pictures and bands.

use std::sync::Arc;

use super::tables::*;
use super::transform::{Steps, Transform};
use super::{Band, Bits, Codes, Kind, Layout, Order};
use crate::error::{Error, Result};
use crate::picture::check_size;
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// What a picture says about all of its bands.
pub(super) struct PictureHeader {
    /// The codes for macroblocks.
    pub macroblocks: Arc<Vlc>,
    /// The codes for blocks in Indeo 4, unless a band has its own.
    pub blocks: Option<Arc<Vlc>>,
    /// Empty macroblocks of the first band have a change of the steps too.
    pub changes_steps: bool,
    /// Bands in Indeo 5 tell how long they are.
    pub has_lengths: bool,
}

pub(super) struct BandHeader {
    pub blocks: Arc<Vlc>,
    /// Vectors and the kind of prediction are those of the first band.
    pub takes_vectors: bool,
    /// The same for how the steps change.
    pub takes_steps: bool,
    /// Macroblocks can change the steps.
    pub changes_steps: bool,
    pub quantizer: i32,
    pub runs: Runs,
}

/// What the codes for coefficients stand for.
#[derive(Clone)]
pub(super) struct Runs {
    pub end: u8,
    pub escape: u8,
    pub pairs: [(u8, i8); 256],
}

impl Runs {
    fn read(bits: &mut Bits, table: usize, has_changes: bool) -> Result<Runs> {
        let (end, escape) = SPECIAL[table];
        let mut runs = Runs {
            end,
            escape,
            pairs: std::array::from_fn(|code| (RUNS[table][code], VALUES[table][code])),
        };
        if !has_changes {
            return Ok(runs);
        }
        let count = bits.take(8);
        if count > 61 {
            return Err(Error::Invalid("too many changes of codes"));
        }
        for _ in 0..count {
            let (a, b) = (bits.take(8) as u8, bits.take(8) as u8);
            runs.pairs.swap(a.into(), b.into());
            for special in [&mut runs.end, &mut runs.escape] {
                if [a, b].contains(special) {
                    *special ^= a ^ b;
                }
            }
        }
        Ok(runs)
    }
}

pub(super) fn kind_4(bits: &mut Bits) -> Result<Kind> {
    if bits.take(18) != 0x3fff8 {
        return Err(Error::Invalid("the start of a picture"));
    }
    let kind = match bits.take(3) {
        0 => Kind::Intra,
        1 => Kind::IntraWithGaps,
        2 => Kind::Inter,
        3 => Kind::Both,
        4 => Kind::Droppable,
        5 => Kind::Empty,
        6 => Kind::Last,
        _ => return Err(Error::Invalid("the type of a picture")),
    };
    // Whether parts are transparent. These are shown like the others.
    bits.flag();
    if bits.flag() {
        return Err(Error::Invalid("a bit that is always 0"));
    }
    if bits.flag() {
        bits.take(24);
    }
    Ok(kind)
}

/// Each picture has its size in Indeo 4.
pub(super) fn layout_4(bits: &mut Bits) -> Result<Layout> {
    // A password, which decoders can ignore.
    if bits.flag() {
        bits.take(32);
    }
    let (width, height) = match SIZES_4.get(bits.take(3) as usize) {
        Some(&size) => size,
        None => {
            let height = bits.take(16) as usize;
            (bits.take(16) as usize, height)
        }
    };
    let mut tile = (width, height);
    if bits.flag() {
        let mut size = |all| match bits.take(4) as usize {
            15 => all,
            size => (size + 1) * 32,
        };
        tile.1 = size(height);
        tile.0 = size(width);
    }
    if bits.take(2) != 0 {
        return Err(Error::Unsupported("Indeo 4 without 4:1:0"));
    }
    let mut count = || match bits.take(2) {
        3 => Ok(1),
        2 if (0..4).all(|_| bits.take(2) == 3) => Ok(4),
        _ => Err(Error::Unsupported("such a split into bands")),
    };
    let (luma, chroma) = (count()?, count()?);
    layout(width, height, tile, luma, chroma)
}

fn layout(
    width: usize,
    height: usize,
    tile: (usize, usize),
    luma: usize,
    chroma: usize,
) -> Result<Layout> {
    check_size(width, height)?;
    if chroma != 1 {
        return Err(Error::Unsupported("bands for Cb and Cr"));
    }
    if luma == 4 && (tile.0 | tile.1) % 2 == 1 {
        return Err(Error::Unsupported("bands with tiles of an odd size"));
    }
    Ok(Layout {
        size: (width, height),
        tile,
        has_bands: luma == 4,
    })
}

pub(super) fn picture_4(bits: &mut Bits, codes: &mut Codes) -> Result<PictureHeader> {
    if bits.flag() {
        // The number of the picture.
        bits.take(20);
    }
    if bits.flag() {
        // How long decoding takes.
        bits.take(8);
    }
    let has_own = bits.flag();
    let macroblocks = codes.read(bits, has_own, false)?;
    let has_own = bits.flag();
    let blocks = codes.read(bits, has_own, true)?;
    if bits.flag() {
        bits.take(3);
    }
    bits.flag();
    let changes_steps = bits.flag();
    bits.take(5);
    if bits.flag() {
        bits.take(3);
    }
    if bits.flag() {
        // A checksum.
        bits.take(16);
    }
    while bits.flag() {
        bits.take(8);
        bits.check()?;
    }
    bits.flag();
    bits.align();
    Ok(PictureHeader {
        macroblocks,
        blocks: Some(blocks),
        changes_steps,
        has_lengths: false,
    })
}

/// The transforms of Indeo 4, and whether they have a mean that is predicted. The others are
/// not known.
fn transform_4(number: u32) -> Option<(Transform, bool, usize)> {
    use Steps::*;
    use Transform::*;
    Some(match number {
        0 => (Both(Haar), true, 8),
        1 => (Rows(Haar), false, 8),
        2 => (Columns(Haar), false, 8),
        3 => (None, true, 8),
        4 => (Both(Slant), true, 8),
        5 => (Rows(Slant), true, 8),
        6 => (Columns(Slant), true, 8),
        10 => (Both(Haar), true, 4),
        11 => (Both(Slant), true, 4),
        13 => (Rows(Haar), false, 4),
        14 => (Columns(Haar), false, 4),
        15 => (Rows(Slant), false, 4),
        16 => (Columns(Slant), false, 4),
        _ => return Option::None,
    })
}

pub(super) fn band_4(
    bits: &mut Bits,
    band: &mut Band,
    kind: Kind,
    picture: &PictureHeader,
    codes: &mut Codes,
) -> Result<BandHeader> {
    if (bits.take(2) as usize, bits.take(4) as usize) != (band.plane, band.number) {
        return Err(Error::Invalid("the order of bands"));
    }
    if bits.flag() {
        return Err(Error::Invalid("a band is empty"));
    }
    if bits.flag() {
        // The length of the header.
        bits.take(16);
    }
    band.has_halves = match bits.take(2) {
        0 => false,
        1 => true,
        _ => return Err(Error::Unsupported("such precise vectors")),
    };
    if bits.flag() {
        // A checksum.
        bits.take(16);
    }
    let (macroblock, block) = match bits.take(2) {
        0 => (16, 8),
        1 => (8, 8),
        2 => (4, 4),
        _ => return Err(Error::Invalid("the size of blocks")),
    };
    if macroblock != band.macroblock {
        return Err(Error::Unsupported("another size of macroblocks"));
    }
    let takes_vectors = bits.flag();
    let takes_steps = bits.flag();
    let quantizer = bits.take(5) as i32;
    if !bits.flag() || kind == Kind::Intra {
        let (transform, has_mean, size) =
            transform_4(bits.take(5)).ok_or(Error::Unsupported("such a transform"))?;
        let order = match bits.take(4) {
            0 | 4 => Order::Table(&ZIGZAG),
            1 => Order::Table(&ALTERNATE_8X8),
            2 | 10..=14 => Order::Rows(8),
            3 => Order::Columns(8),
            5 | 9 => Order::Table(&ZIGZAG_4X4),
            6 => Order::Table(&ALTERNATE_4X4),
            7 => Order::Columns(4),
            8 => Order::Rows(4),
            _ => return Err(Error::Unsupported("another order of coefficients")),
        };
        let scan = order.positions();
        let table = bits.take(5) as usize;
        let steps = match STEP_TABLES.get(table) {
            Some(&steps) => usize::from(steps),
            None => return Err(Error::Unsupported("other steps")),
        };
        if size != block || scan.len() != block * block {
            return Err(Error::Invalid("the size of a transform"));
        }
        if block == 4 && steps > 4 {
            return Err(Error::Invalid("the steps for small blocks"));
        }
        band.transform = transform;
        band.has_mean = has_mean;
        band.scan = scan;
        band.steps = match block {
            8 => [&INTRA_8X8_4[steps], &INTER_8X8_4[steps]],
            _ => [&INTRA_4X4_4[steps], &INTER_4X4_4[steps]],
        };
    }
    if band.scan.is_empty() {
        return Err(Error::Missing("the transform of a band"));
    }
    let blocks = match (bits.flag(), &picture.blocks) {
        (false, Some(blocks)) => blocks.clone(),
        _ => codes.read(bits, true, true)?,
    };
    let table = if bits.flag() { bits.take(3) } else { 8 };
    let has_changes = bits.flag();
    let runs = Runs::read(bits, table as usize, has_changes)?;
    bits.align();
    bits.check()?;
    Ok(BandHeader {
        blocks,
        takes_vectors,
        takes_steps,
        changes_steps: true,
        quantizer,
        runs,
    })
}

pub(super) fn kind_5(bits: &mut Bits) -> Result<Kind> {
    if bits.take(5) != 0x1f {
        return Err(Error::Invalid("the start of a picture"));
    }
    let kind = match bits.take(3) {
        0 => Kind::Intra,
        1 => Kind::Inter,
        2 => Kind::Scalable,
        3 => Kind::Droppable,
        4 => Kind::Empty,
        _ => return Err(Error::Invalid("the type of a picture")),
    };
    // The number of the picture.
    bits.take(8);
    Ok(kind)
}

/// What a band in Indeo 5 has until the next key frame.
pub(super) struct BandLayout {
    pub has_halves: bool,
    pub macroblock: usize,
    pub block: usize,
}

/// Key frames of Indeo 5 have the size, and how the picture is split.
pub(super) fn layout_5(bits: &mut Bits) -> Result<(Layout, Vec<BandLayout>)> {
    let flags = bits.take(8);
    if flags & 1 != 0 {
        bits.take(16);
    }
    if flags & 0x20 != 0 {
        return Err(Error::Unsupported("a video with a password"));
    }
    let tile = if flags & 0x40 != 0 {
        Some(64 << bits.take(2))
    } else {
        None
    };
    if tile > Some(256) {
        return Err(Error::Invalid("the size of tiles"));
    }
    let luma = bits.take(2) as usize * 3 + 1;
    let chroma = bits.take(1) as usize * 3 + 1;
    if luma > 4 {
        return Err(Error::Unsupported("more than four bands"));
    }
    let (width, height) = match bits.take(4) as usize {
        15 => {
            let height = bits.take(13) as usize;
            (bits.take(13) as usize, height)
        }
        number => *(SIZES_5.get(number)).ok_or(Error::Invalid("the size of the picture"))?,
    };
    if flags & 2 != 0 {
        return Err(Error::Unsupported("Indeo 5 without 4:1:0"));
    }
    let tile = tile.map_or((width, height), |size| (size, size));
    let layout = layout(width, height, tile, luma, chroma)?;
    let mut bands = Vec::new();
    for number in 0..luma + chroma {
        let has_halves = bits.flag();
        let is_split = !bits.flag();
        let block = 8 >> bits.take(1);
        if bits.flag() {
            return Err(Error::Unsupported("other transforms"));
        }
        if block != if number < luma { 8 } else { 4 } {
            return Err(Error::Unsupported("another size of blocks"));
        }
        if bits.take(2) != 0 {
            return Err(Error::Invalid("the end of what a band has"));
        }
        bands.push(BandLayout {
            has_halves,
            macroblock: block << u32::from(is_split),
            block,
        });
    }
    if flags & 8 != 0 {
        if bits.take(3) != 0 {
            return Err(Error::Invalid("bits that are always 0"));
        }
        if bits.flag() {
            // The color for what is transparent.
            bits.take(24);
        }
    }
    bits.align();
    bits.take(23);
    if bits.flag() {
        while bits.take(16) & 0x8000 != 0 {}
    }
    bits.align();
    bits.check()?;
    Ok((layout, bands))
}

/// The transform of a band in Indeo 5, its order of coefficients, and the number of its steps.
pub(super) fn transform_5(
    plane: usize,
    number: usize,
    has_bands: bool,
) -> (Transform, Order, usize) {
    let (transform, order) = match (plane, number) {
        (0, 0) => (Transform::Both(Steps::Slant), Order::Table(&ZIGZAG)),
        (0, 1) => (Transform::Rows(Steps::Slant), Order::Columns(8)),
        (0, 2) => (Transform::Columns(Steps::Slant), Order::Rows(8)),
        (0, _) => (Transform::None, Order::Rows(8)),
        _ => (Transform::Both(Steps::Slant), Order::Table(&ZIGZAG_4X4)),
    };
    let steps = match (plane, has_bands) {
        (0, false) => 0,
        (0, true) => number + 1,
        _ => 5,
    };
    (transform, order, steps)
}

pub(super) fn picture_5(bits: &mut Bits, codes: &mut Codes) -> Result<PictureHeader> {
    let flags = bits.take(8);
    if flags & 1 != 0 {
        bits.take(24);
    }
    if flags & 0x10 != 0 {
        // A checksum.
        bits.take(16);
    }
    if flags & 0x20 != 0 {
        skip_more(bits)?;
    }
    let macroblocks = codes.read(bits, flags & 0x40 != 0, false)?;
    bits.take(3);
    bits.align();
    Ok(PictureHeader {
        macroblocks,
        blocks: None,
        changes_steps: flags & 8 != 0,
        has_lengths: flags & 0x80 != 0,
    })
}

/// Goes past parts that start with their lengths.
fn skip_more(bits: &mut Bits) -> Result<()> {
    loop {
        let length = bits.take(8);
        bits.skip(8 * length);
        bits.check()?;
        if length == 0 {
            return Ok(());
        }
    }
}

pub(super) fn band_5(
    bits: &mut Bits,
    picture: &PictureHeader,
    codes: &mut Codes,
) -> Result<BandHeader> {
    let flags = bits.take(8);
    if flags & 1 != 0 {
        return Err(Error::Invalid("a band is empty"));
    }
    if picture.has_lengths {
        bits.take(24);
    }
    // The table comes after its changes.
    let changes = bits.clone();
    if flags & 0x10 != 0 {
        let count = bits.take(8);
        bits.skip(16 * count);
    }
    let table = if flags & 0x40 != 0 { bits.take(3) } else { 8 };
    let runs = Runs::read(&mut { changes }, table as usize, flags & 0x10 != 0)?;
    let blocks = codes.read(bits, flags & 0x80 != 0, true)?;
    if bits.flag() {
        // A checksum.
        bits.take(16);
    }
    let quantizer = bits.take(5) as i32;
    if flags & 0x20 != 0 {
        bits.align();
        skip_more(bits)?;
    }
    bits.align();
    bits.check()?;
    Ok(BandHeader {
        blocks,
        takes_vectors: flags & 2 != 0,
        takes_steps: flags & 8 != 0 || flags & 4 == 0,
        changes_steps: flags & 4 != 0,
        quantizer,
        runs,
    })
}
