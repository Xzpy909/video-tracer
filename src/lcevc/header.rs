//! The blocks that the data of a frame consists of.

use super::entropy::{self, Chunk};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::Color;
use crate::picture::{ChromaFormat, check_size};

/// Sizes that a number stands for.
const SIZES: [(usize, usize); 50] = [
    (360, 200),
    (400, 240),
    (480, 320),
    (640, 360),
    (640, 480),
    (768, 480),
    (800, 600),
    (852, 480),
    (854, 480),
    (856, 480),
    (960, 540),
    (960, 640),
    (1024, 576),
    (1024, 600),
    (1024, 768),
    (1152, 864),
    (1280, 720),
    (1280, 800),
    (1280, 1024),
    (1360, 768),
    (1366, 768),
    (1400, 1050),
    (1440, 900),
    (1600, 1200),
    (1680, 1050),
    (1920, 1080),
    (1920, 1200),
    (2048, 1080),
    (2048, 1152),
    (2048, 1536),
    (2160, 1440),
    (2560, 1440),
    (2560, 1600),
    (2560, 2048),
    (3200, 1800),
    (3200, 2048),
    (3200, 2400),
    (3440, 1440),
    (3840, 1600),
    (3840, 2160),
    (3840, 2400),
    (4096, 2160),
    (4096, 3072),
    (5120, 2880),
    (5120, 3200),
    (5120, 4096),
    (6400, 4096),
    (6400, 4800),
    (7680, 4320),
    (7680, 4800),
];
/// What the filters for larger pictures multiply by: the sample itself, and its neighbors.
const FILTERS: [[u16; 4]; 4] = [
    [0, 16384, 0, 0],
    [0, 12288, 4096, 0],
    [1382, 14285, 3942, 461],
    [2360, 15855, 4165, 1276],
];
/// The shapes of pixels, as in H.264.
const ASPECTS: [(u32, u32); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];
/// The matrices for the finer and the coarser layer: 1D and 2D scaling, 4 and 16 coefficients.
const MATRICES: [[[u8; 16]; 2]; 4] = [
    [
        [0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 3, 0, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ],
    [
        [32, 3, 0, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 3, 0, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ],
    [
        [
            13, 26, 19, 32, 52, 1, 78, 9, 13, 26, 19, 32, 150, 91, 91, 19,
        ],
        [0, 0, 0, 2, 52, 1, 78, 9, 26, 72, 0, 3, 150, 91, 91, 19],
    ],
    [
        [13, 26, 19, 32, 52, 1, 78, 9, 26, 72, 0, 3, 150, 91, 91, 19],
        [0, 0, 0, 2, 52, 1, 78, 9, 26, 72, 0, 3, 150, 91, 91, 19],
    ],
];
/// More chunks than this are in no real video.
const MOST_CHUNKS: usize = 104_448;
/// How this format is named in the user data of other formats.
pub const NAME: [u8; 4] = [0xb4, 0x00, 0x50, 0x00];
/// The current version of the format.
const VERSION: u8 = 2;

const TILE_ERROR: Error = Error::Invalid("the size of tiles");

/// How much larger a picture gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Not,
    /// Only the width is doubled.
    Width,
    Both,
}

impl Scale {
    fn parse(bits: &mut BitReader) -> Result<Scale> {
        match bits.take(2) {
            0 => Ok(Scale::Not),
            1 => Ok(Scale::Width),
            2 => Ok(Scale::Both),
            _ => Err(Error::Invalid("how much larger the picture gets")),
        }
    }

    /// The size before.
    fn before(self, (width, height): (usize, usize)) -> (usize, usize) {
        match self {
            Scale::Not => (width, height),
            Scale::Width => (width.div_ceil(2), height),
            Scale::Both => (width.div_ceil(2), height.div_ceil(2)),
        }
    }
}

/// How the sizes of the chunks of tiles are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileSizes {
    Plain,
    Coded,
    /// Each one is the difference to the one before.
    Differences,
}

/// What stays the same for many frames.
#[derive(Debug, Clone)]
pub struct Settings {
    pub size: (usize, usize),
    pub chroma: ChromaFormat,
    /// How many planes get more than larger sizes.
    pub planes: usize,
    pub depth: u32,
    /// Whether blocks have 4x4 samples, not 2x2.
    pub is_large: bool,
    pub has_memory: bool,
    /// Whether one signal can stand for all of a 32x32 block.
    pub has_block_signals: bool,
    /// For how many 256ths the quantizer gets smaller where the memory is used.
    pub memory_factor: u32,
    pub chroma_factor: i32,
    pub filter: [u16; 4],
    /// Whether the larger picture keeps the mean of each sample.
    pub keeps_mean: bool,
    /// The scales to the finest picture, and to the one before it.
    pub scales: [Scale; 2],
    /// How much is left of the details at corners and at other edges of blocks.
    pub edges: [i32; 2],
    /// How many bits of a coefficient belong to somebody else.
    pub user_bits: u32,
    tile: Option<(usize, usize)>,
    pub has_runs: bool,
    pub tile_sizes: TileSizes,
}

impl Settings {
    fn parse(bits: &mut BitReader) -> Result<Settings> {
        let has_planes = bits.flag();
        let number = bits.take(6) as usize;
        let is_large = bits.flag();
        let chroma = match bits.take(2) {
            0 => ChromaFormat::Gray,
            1 => ChromaFormat::Yuv420,
            2 => ChromaFormat::Yuv422,
            _ => ChromaFormat::Yuv444,
        };
        let (base_depth, depth) = (8 + 2 * bits.take(2), 8 + 2 * bits.take(2));
        if depth < base_depth {
            return Err(Error::Invalid("fewer bits than before"));
        }
        let has_factor = bits.flag();
        let keeps_mean = bits.flag();
        let has_block_signals = bits.flag();
        let has_memory = bits.flag();
        let filter = bits.take(3) as usize;
        let has_edges = bits.flag();
        let coarse = Scale::parse(bits)?;
        let scales = [Scale::parse(bits)?, coarse];
        let tile = bits.take(2);
        let user_bits = match bits.take(2) {
            0 => 0,
            1 => 2,
            2 => 6,
            _ => return Err(Error::Invalid("the bits for users")),
        };
        bits.skip(1);
        let has_chroma_factor = bits.flag();
        let mut planes = 1;
        if has_planes {
            planes = match bits.take(4) {
                0 => 1,
                1 if chroma != ChromaFormat::Gray => 3,
                _ => return Err(Error::Invalid("the number of planes")),
            };
            bits.skip(4);
        }
        let memory_factor = if has_factor { bits.take(8) } else { 48 };
        let filter = match filter {
            4 => [0; 4].map(|_| bits.take(16) as u16),
            _ => *FILTERS
                .get(filter)
                .ok_or(Error::Invalid("the filter for larger pictures"))?,
        };
        let edges = match has_edges {
            true => [0; 2].map(|_| 16 - bits.take(4) as i32),
            false => [16; 2],
        };
        let tile = match tile {
            0 => None,
            1 => Some((512, 256)),
            2 => Some((1024, 512)),
            _ => Some((bits.take(16) as usize, bits.take(16) as usize)),
        };
        let (mut has_runs, mut tile_sizes) = (false, TileSizes::Plain);
        if tile.is_some() {
            bits.skip(5);
            has_runs = bits.flag();
            tile_sizes = match bits.take(2) {
                0 => TileSizes::Plain,
                1 => TileSizes::Coded,
                2 => TileSizes::Differences,
                _ => return Err(TILE_ERROR),
            };
        }
        let size = match number {
            1..=50 => SIZES[number - 1],
            63 => (bits.take(16) as usize, bits.take(16) as usize),
            _ => return Err(Error::Invalid("the size of the picture")),
        };
        let chroma_factor = if has_chroma_factor { bits.take(8) } else { 64 };
        bits.check()?;
        check_size(size.0, size.1)?;
        let settings = Settings {
            size,
            chroma,
            planes,
            depth,
            is_large,
            has_memory,
            has_block_signals,
            memory_factor,
            chroma_factor: chroma_factor as i32,
            filter,
            keeps_mean,
            scales,
            edges,
            user_bits,
            tile,
            has_runs,
            tile_sizes,
        };
        settings.check()?;
        Ok(settings)
    }

    fn check(&self) -> Result<()> {
        let block = self.block();
        let (x, y) = match self.planes {
            1 => (0, 0),
            _ => self.chroma.shifts(1),
        };
        let width = block << (x + usize::from(self.scales[0] != Scale::Not));
        let height = block << (y + usize::from(self.scales[0] == Scale::Both));
        if !self.size.0.is_multiple_of(width) || !self.size.1.is_multiple_of(height) {
            return Err(Error::Invalid("the size of the picture"));
        }
        let mut count = 0;
        for plane in 0..self.planes {
            if self.tile.is_some() {
                let (width, height) = self.tile_size(0, plane);
                if width == 0 || height == 0 || width % block != 0 || height % block != 0 {
                    return Err(TILE_ERROR);
                }
            }
            let tiles = [0, 1].map(|layer| self.tiles(layer, plane));
            count += (tiles[0] + tiles[1]) * self.coefficients() + tiles[0];
        }
        match count <= MOST_CHUNKS {
            true => Ok(()),
            false => Err(TILE_ERROR),
        }
    }

    /// The width and height of a block.
    pub fn block(&self) -> usize {
        if self.is_large { 4 } else { 2 }
    }

    pub fn coefficients(&self) -> usize {
        self.block() * self.block()
    }

    /// The size of a picture: the finest one is 0, and the one of the other format is 2.
    pub fn layer_size(&self, layer: usize) -> (usize, usize) {
        let scales = self.scales.iter().take(layer);
        scales.fold(self.size, |size, scale| scale.before(size))
    }

    pub fn plane_size(&self, layer: usize, plane: usize) -> (usize, usize) {
        let (width, height) = self.layer_size(layer);
        let (x, y) = self.chroma.shifts(plane);
        (width.div_ceil(1 << x), height.div_ceil(1 << y))
    }

    /// The size of all tiles but the last ones.
    fn tile_size(&self, layer: usize, plane: usize) -> (usize, usize) {
        match self.tile {
            Some((width, height)) => {
                let (x, y) = self.chroma.shifts(plane);
                (width.div_ceil(1 << x), height.div_ceil(1 << y))
            }
            None => self.plane_size(layer, plane),
        }
    }

    pub fn tiles(&self, layer: usize, plane: usize) -> usize {
        let (width, height) = self.plane_size(layer, plane);
        let tile = self.tile_size(layer, plane);
        width.div_ceil(tile.0) * height.div_ceil(tile.1)
    }

    /// Where a tile starts, and its size.
    pub fn tile(
        &self,
        layer: usize,
        plane: usize,
        number: usize,
    ) -> ((usize, usize), (usize, usize)) {
        let (width, height) = self.plane_size(layer, plane);
        let tile = self.tile_size(layer, plane);
        let columns = width.div_ceil(tile.0);
        let start = (number % columns * tile.0, number / columns * tile.1);
        let size = (tile.0.min(width - start.0), tile.1.min(height - start.1));
        (start, size)
    }

    #[cfg(test)]
    pub fn has_tiles(&self) -> bool {
        self.tile.is_some()
    }

    /// Whether blocks are in groups of 32x32 samples.
    pub fn has_groups(&self) -> bool {
        self.has_memory || self.tile.is_some()
    }
}

/// How a frame is decoded.
#[derive(Debug, Clone, Default)]
pub struct Details {
    pub has_coefficients: bool,
    /// Whether the memory starts again.
    pub is_fresh: bool,
    has_signals: bool,
    /// The step sizes of the finest picture, and of the one before it.
    pub steps: [i32; 2],
    /// Whether the edges of blocks in the coarser picture lose some details.
    pub has_edges: bool,
    /// Moves what coefficients stand for, and whether this is the same for all of them.
    pub offset: Option<(i32, bool)>,
    pub matrices: [[u8; 16]; 2],
}

/// The coded data of a plane, in order of the tiles.
#[derive(Debug, Clone, Default)]
pub struct Chunks<'a> {
    /// For each tile one for each coefficient: of the finest picture, and of the one before.
    pub coefficients: [Vec<Chunk<'a>>; 2],
    /// One for each tile, if there are any.
    pub signals: Vec<Chunk<'a>>,
}

/// What the format remembers from frame to frame.
#[derive(Debug, Clone, Default)]
pub struct State {
    version: Option<u8>,
    pub settings: Option<Settings>,
    /// How many samples are not shown: on the left, on the right, at the top and below.
    /// It is in samples of chroma.
    pub crop: [usize; 4],
    matrices: Option<[[u8; 16]; 2]>,
    has_noise: bool,
    /// How much sharper the picture gets, in hundredths.
    pub sharpness: u32,
    pub aspect: Option<(u32, u32)>,
    pub color: Option<Color>,
}

/// The data of a frame.
#[derive(Debug, Clone)]
pub struct Parts<'a> {
    pub details: Details,
    /// For each plane, if there are any.
    pub chunks: Vec<Chunks<'a>>,
}

impl State {
    pub fn with_version(version: u8) -> State {
        State {
            version: Some(version.min(VERSION)),
            ..State::default()
        }
    }

    /// Reads all blocks. `is_key` tells whether nothing before is needed.
    pub fn parse<'a>(&mut self, mut data: &'a [u8], is_key: bool) -> Result<Parts<'a>> {
        let mut details = None;
        let mut chunks = Vec::new();
        while let Some((&first, rest)) = data.split_first() {
            data = rest;
            let size = match first >> 5 {
                size @ 0..=5 => usize::from(size),
                7 => take_number(&mut data)?,
                _ => return Err(Error::Invalid("the size of a part")),
            };
            let (part, rest) = data.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
            data = rest;
            let mut bits = BitReader::new(part);
            match first & 0x1f {
                0 => self.parse_sequence(&mut bits)?,
                1 => {
                    self.version.get_or_insert(VERSION);
                    self.settings = None;
                    self.settings = Some(Settings::parse(&mut bits)?);
                }
                2 => details = Some(self.parse_details(&mut bits, is_key)?),
                kind @ (3 | 4) => {
                    let settings = self.settings()?;
                    let details = details.as_ref().ok_or(Error::Missing("a picture header"))?;
                    if settings.tile.is_some() != (kind == 4) {
                        return Err(TILE_ERROR);
                    }
                    let layout = Layout { settings, details };
                    chunks = match kind {
                        3 => layout.parse(part)?,
                        _ => layout.parse_tiles(part, self.version())?,
                    };
                }
                5 => self.parse_more(part)?,
                _ => {}
            }
        }
        let mut details = details.unwrap_or_default();
        details.is_fresh |= is_key;
        Ok(Parts { details, chunks })
    }

    pub fn settings(&self) -> Result<&Settings> {
        let missing = Error::Missing("the header of the enhancement");
        self.settings.as_ref().ok_or(missing)
    }

    /// The version of the format, which early streams tell.
    pub fn version(&self) -> u8 {
        self.version.unwrap_or(VERSION)
    }

    fn parse_sequence(&mut self, bits: &mut BitReader) -> Result<()> {
        let (profile, level) = (bits.take(4), bits.take(4));
        bits.skip(2);
        let has_crop = bits.flag();
        bits.skip(5);
        if profile == 15 || level == 15 {
            bits.skip(8);
        }
        self.crop = [0; 4];
        if has_crop {
            for crop in &mut self.crop {
                *crop = read_number(bits)?;
            }
        }
        bits.check()
    }

    fn parse_details(&mut self, bits: &mut BitReader, is_key: bool) -> Result<Details> {
        let version = self.version();
        let settings = self.settings()?;
        let (is_large, has_memory) = (settings.is_large, settings.has_memory);
        let kind = usize::from(settings.scales[0] != Scale::Width) + 2 * usize::from(is_large);
        let coefficients = settings.coefficients();
        let mut details = Details {
            has_coefficients: !bits.flag(),
            steps: [1, 32767],
            ..Details::default()
        };
        let (mut matrix, mut has_offset, mut has_step) = (0, false, false);
        let is_field;
        if details.has_coefficients {
            matrix = bits.take(3);
            has_offset = bits.flag();
            is_field = bits.flag();
            details.is_fresh = bits.flag();
            details.has_signals = has_memory && !details.is_fresh;
            has_step = bits.flag();
            details.steps[0] = (bits.take(15) as i32).max(1);
            self.has_noise = bits.flag();
        } else {
            bits.skip(4);
            is_field = bits.flag();
            details.is_fresh = bits.flag();
            details.has_signals = bits.flag();
            if is_key {
                self.has_noise = false;
            }
            if version < 2 {
                bits.check()?;
                return Ok(details);
            }
        }
        if is_field {
            bits.skip(8);
        }
        if has_step {
            details.steps[1] = (bits.take(15) as i32).max(1);
            details.has_edges = bits.flag();
        }
        let usual = MATRICES[kind];
        let last = self.matrices.filter(|_| !is_key).unwrap_or(usual);
        let mut read = || {
            let mut matrix = [0; 16];
            let values = matrix.iter_mut().take(coefficients);
            values.for_each(|value| *value = bits.take(8) as u8);
            matrix
        };
        details.matrices = match matrix {
            0 => last,
            1 => usual,
            2 => [read(); 2],
            3 => [read(), last[1]],
            4 => [last[0], read()],
            5 => [read(), read()],
            _ => return Err(Error::Invalid("the kind of the matrices")),
        };
        self.matrices = Some(details.matrices);
        if has_offset {
            let is_same = bits.flag();
            details.offset = Some((bits.take(7) as i32, is_same));
        }
        // What kind of noise to add, and how much. It is left to decoders how they do it.
        if self.has_noise {
            bits.skip(8);
        }
        bits.check()?;
        Ok(details)
    }

    /// Reads what is not needed for decoding.
    fn parse_more(&mut self, part: &[u8]) -> Result<()> {
        let Some((&kind, rest)) = part.split_first() else {
            return Err(Error::UnexpectedEnd);
        };
        let mut bits = BitReader::new(rest);
        match kind {
            0 if rest.len() > 5 && rest[0] == 4 && rest[1..5] == NAME => {
                if self.version.is_none() {
                    if rest[5] > VERSION {
                        return Err(Error::Unsupported("a newer version of LCEVC"));
                    }
                    self.version = Some(rest[5]);
                }
            }
            1 => self.parse_colors(&mut bits),
            23 => {
                let is_used = bits.take(3) != 0;
                let sharpness = bits.take(5) + 1;
                self.sharpness = if is_used { sharpness } else { 0 };
            }
            _ => {}
        }
        Ok(())
    }

    fn parse_colors(&mut self, bits: &mut BitReader) {
        if bits.flag() {
            self.aspect = match bits.take(8) {
                number @ 1..=16 => Some(ASPECTS[number as usize - 1]),
                255 => Some((bits.take(16), bits.take(16))).filter(|(x, y)| *x > 0 && *y > 0),
                _ => None,
            };
        }
        if bits.flag() {
            bits.skip(1);
        }
        if bits.flag() {
            bits.skip(3);
            let mut color = Color {
                full_range: Some(bits.flag()),
                ..Color::default()
            };
            if bits.flag() {
                color.primaries = bits.take(8) as u8;
                color.transfer = bits.take(8) as u8;
                color.matrix = bits.take(8) as u8;
            }
            self.color = Some(color);
        }
    }
}

struct Layout<'b> {
    settings: &'b Settings,
    details: &'b Details,
}

impl Layout<'_> {
    /// All chunks in the order in which they are stored. Each group has the same coefficient,
    /// of all tiles. `read` gets how many there are.
    fn collect<'a>(
        &self,
        mut read: impl FnMut(usize) -> Result<Vec<Chunk<'a>>>,
    ) -> Result<Vec<Chunks<'a>>> {
        let mut planes = Vec::new();
        for plane in 0..self.settings.planes {
            let mut chunks = Chunks::default();
            if self.details.has_coefficients {
                for layer in [1, 0] {
                    let tiles = self.settings.tiles(layer, plane);
                    let count = self.settings.coefficients();
                    let mut groups = Vec::new();
                    for _ in 0..count {
                        groups.push(read(tiles)?);
                    }
                    let all = &mut chunks.coefficients[layer];
                    for tile in 0..tiles {
                        all.extend(groups.iter().map(|group| group[tile]));
                    }
                }
            }
            if self.details.has_signals {
                chunks.signals = read(self.settings.tiles(0, plane))?;
            }
            planes.push(chunks);
        }
        Ok(planes)
    }

    /// How many groups of chunks there are, and how many tiles each one has.
    fn groups(&self) -> Result<Vec<usize>> {
        let mut groups = Vec::new();
        self.collect(|count| {
            groups.push(count);
            Ok(vec![Chunk::default(); count])
        })?;
        Ok(groups)
    }

    fn parse<'a>(&self, part: &'a [u8]) -> Result<Vec<Chunks<'a>>> {
        let count = self.groups()?.len();
        let mut bits = BitReader::new(part);
        let mut data = part
            .get((2 * count).div_ceil(8)..)
            .ok_or(Error::UnexpectedEnd)?;
        self.collect(|_| {
            let (is_used, is_plain) = (bits.flag(), bits.flag());
            if !is_used {
                return Ok(vec![Chunk::default()]);
            }
            let size = take_number(&mut data)?;
            Ok(vec![take_chunk(&mut data, size, is_plain)?])
        })
    }

    fn parse_tiles<'a>(&self, part: &'a [u8], version: u8) -> Result<Vec<Chunks<'a>>> {
        let groups = self.groups()?;
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let mut plain = BitReader::new(part);
        let start = groups.len().div_ceil(8);
        let mut data = part.get(start..).ok_or(Error::UnexpectedEnd)?;
        let count: usize = groups.iter().sum();
        let mut uses = Vec::with_capacity(count);
        if self.settings.has_runs {
            let (&first, rest) = data.split_first().ok_or(Error::UnexpectedEnd)?;
            data = rest;
            let mut is_used = match first {
                0 => false,
                1 => true,
                _ => return Err(Error::Invalid("which tiles are used")),
            };
            while uses.len() < count {
                let run = take_number(&mut data)?;
                uses.resize(run.saturating_add(uses.len()).min(count), is_used);
                is_used = !is_used;
            }
        } else {
            let mut bits = BitReader::new(data);
            uses.extend((0..count).map(|_| bits.flag()));
            data = data.get(count.div_ceil(8)..).ok_or(Error::UnexpectedEnd)?;
        }
        let mut uses = uses.into_iter();
        self.collect(|count| {
            let is_plain = plain.flag();
            let uses: Vec<bool> = uses.by_ref().take(count).collect();
            let used = uses.iter().filter(|is_used| **is_used).count();
            let sizes = match self.settings.tile_sizes {
                TileSizes::Plain => None,
                _ if used == 0 => None,
                kind => {
                    let is_signed = kind == TileSizes::Differences;
                    let (sizes, length) = entropy::sizes(data, used, is_signed, version)?;
                    data = data.get(length..).ok_or(Error::UnexpectedEnd)?;
                    Some(sizes)
                }
            };
            let mut sizes = sizes.map(Vec::into_iter);
            let chunk = |is_used: bool| {
                if !is_used {
                    return Ok(Chunk::default());
                }
                let size = match &mut sizes {
                    Some(sizes) => sizes.next().unwrap_or(0),
                    None => take_number(&mut data)?,
                };
                take_chunk(&mut data, size, is_plain)
            };
            uses.into_iter().map(chunk).collect()
        })
    }
}

fn take_chunk<'a>(data: &mut &'a [u8], size: usize, is_plain: bool) -> Result<Chunk<'a>> {
    let (chunk, rest) = data.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
    if chunk.is_empty() {
        return Err(Error::Invalid("a part without data"));
    }
    *data = rest;
    Ok(Chunk {
        data: chunk,
        is_plain,
    })
}

/// Takes a number whose bytes have 7 bits each.
fn take_number(data: &mut &[u8]) -> Result<usize> {
    let mut number = 0_usize;
    while let Some((&byte, rest)) = data.split_first() {
        *data = rest;
        number = number << 7 | usize::from(byte & 0x7f);
        if number > 1 << 30 {
            break;
        }
        if byte < 0x80 {
            return Ok(number);
        }
    }
    Err(Error::Invalid("a size"))
}

fn read_number(bits: &mut BitReader) -> Result<usize> {
    let mut number = 0;
    for _ in 0..3 {
        let has_more = bits.flag();
        number = number << 7 | bits.take(7) as usize;
        if !has_more {
            return Ok(number);
        }
    }
    Err(Error::Invalid("how much is not shown"))
}
