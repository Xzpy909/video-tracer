//! The headers of pictures, and of groups of blocks and slices.

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::reduce;

/// How the macroblocks of a picture are predicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    I,
    P,
    B,
}

/// Whether macroblocks also have a part for a B picture, which is not decoded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pair {
    #[default]
    None,
    /// As in Annex G.
    Simple,
    /// As in Annex M.
    Improved,
    /// The one of Intel, which can have blocks without vectors.
    Intel,
}

/// How differences between vectors are stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VectorCodes {
    #[default]
    Usual,
    /// The same codes for a larger range, which depends on the last vector (Annex D).
    Long,
    /// Codes without a limit.
    Reversible,
}

/// How coefficients without an own code are stored. They have 8 bits if they are small.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Levels {
    /// Large ones have 11 bits, and the lower 5 come first.
    #[default]
    Usual,
    /// A bit tells whether there are 7 or 11 bits (Sorenson Spark).
    Sized,
    /// Large ones have 12 bits (RealVideo 1).
    Plain,
}

/// The optional parts of the format. They stay until a header changes them.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub width: usize,
    pub height: usize,
    pub pixel_aspect: Option<(u32, u32)>,
    pub vector_codes: VectorCodes,
    /// Predicted samples also depend on the vectors of neighbors (Annex F).
    pub overlaps: bool,
    /// Blocks of intra macroblocks are predicted from their neighbors (Annex I).
    pub predicts_intra: bool,
    /// Edges of blocks are smoothed (Annex J).
    pub has_filter: bool,
    /// Slices can start with any macroblock (Annex K).
    pub has_slices: bool,
    /// The codes for intra blocks can also be used for others (Annex S).
    pub has_alternative_codes: bool,
    /// The quantiser changes in another way, and is smaller for chroma (Annex T).
    pub has_modified_quant: bool,
    /// How coefficients without an own code are stored.
    pub levels: Levels,
    /// Pictures have no parts where decoding could go on after an error (Sorenson Spark).
    pub is_undivided: bool,
    pub has_own_clock: bool,
}

impl Options {
    pub fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    pub fn macroblocks(&self) -> usize {
        self.columns() * self.height.div_ceil(16)
    }

    /// The number of rows of macroblocks in a group of blocks.
    fn group_rows(&self) -> usize {
        match self.height {
            0..=400 => 1,
            401..=800 => 2,
            _ => 4,
        }
    }

    /// The number of bits for the number of a macroblock.
    pub fn address_bits(&self) -> u32 {
        match self.macroblocks() - 1 {
            0..=47 => 6,
            48..=98 => 7,
            99..=395 => 9,
            396..=1583 => 11,
            1584..=6335 => 13,
            _ => 14,
        }
    }

    /// Sets one of the usual sizes.
    fn set_size(&mut self, format: u32) -> Result<()> {
        (self.width, self.height) = match format {
            1 => (128, 96),
            2 => (176, 144),
            3 => (352, 288),
            4 => (704, 576),
            5 => (1408, 1152),
            _ => return Err(Error::Invalid("the size of the picture")),
        };
        self.pixel_aspect = Some((12, 11));
        Ok(())
    }

    /// Reads what the header of version 2 can change.
    fn read(&mut self, bits: &mut BitReader) -> Result<u32> {
        let format = bits.take(3);
        *self = Options {
            has_own_clock: bits.flag(),
            vector_codes: match bits.flag() {
                true => VectorCodes::Reversible,
                false => VectorCodes::Usual,
            },
            ..Options::default()
        };
        refuse(bits.flag(), "arithmetic coding")?;
        self.overlaps = bits.flag();
        self.predicts_intra = bits.flag();
        self.has_filter = bits.flag();
        self.has_slices = bits.flag();
        refuse(bits.flag(), "the choice of other pictures to predict from")?;
        refuse(bits.flag(), "parts of a picture that are independent")?;
        self.has_alternative_codes = bits.flag();
        self.has_modified_quant = bits.flag();
        // A bit that is always 1, and three that are not used.
        bits.skip(4);
        Ok(format)
    }

    /// Reads a size that is none of the usual ones.
    fn read_size(&mut self, bits: &mut BitReader) -> Result<()> {
        let aspect = bits.take(4);
        self.width = 4 * (bits.take(9) as usize + 1);
        bits.marker()?;
        self.height = 4 * bits.take(9) as usize;
        if self.height == 0 {
            return Err(Error::Invalid("the picture has no size"));
        }
        self.pixel_aspect = match aspect {
            1 => Some((1, 1)),
            2 => Some((12, 11)),
            3 => Some((10, 11)),
            4 => Some((16, 11)),
            5 => Some((40, 33)),
            15 => {
                let (x, y) = (bits.take(8), bits.take(8));
                (x > 0 && y > 0).then(|| reduce(x, y))
            }
            _ => None,
        };
        Ok(())
    }
}

/// Fails if a stream uses something that is not supported.
fn refuse(is_used: bool, what: &'static str) -> Result<()> {
    match is_used {
        true => Err(Error::Unsupported(what)),
        false => Ok(()),
    }
}

/// When pictures are shown, to know how far B pictures are from others.
#[derive(Debug, Clone, Copy, Default)]
pub struct Clock {
    now: i32,
    /// The time of the last picture that is not a B picture, and how much later it is than
    /// the one before.
    last: i32,
    distance: i32,
}

impl Clock {
    /// Takes the last 8 bits of the time.
    fn set(&mut self, time: i32) {
        self.now += i32::from((time - self.now) as i8);
    }

    /// How far a B picture is from the picture before, and how far the one after is.
    fn distances(&self) -> (i32, i32) {
        let this = self.distance - (self.last - self.now);
        match 0 < this && this < self.distance {
            true => (this, self.distance),
            false => (1, 2),
        }
    }
}

/// The header of a picture.
#[derive(Debug, Clone)]
pub struct PictureHeader {
    pub kind: Kind,
    pub quant: u32,
    pub rounds_down: bool,
    pub pair: Pair,
    /// Whether no other picture is predicted from this one, although it is no B picture
    /// (Sorenson Spark).
    pub is_disposable: bool,
    /// For B pictures, see [`Clock::distances`].
    pub distances: (i32, i32),
    /// The number of the first macroblock.
    pub first: usize,
}

/// The code that pictures start with.
pub const START: (u32, u32) = (0x20, 22);

impl PictureHeader {
    /// Reads a header with its start code. `options` change even if there is an error.
    pub fn read(
        bits: &mut BitReader,
        options: &mut Option<Options>,
        clock: &mut Clock,
    ) -> Result<PictureHeader> {
        if bits.take(START.1) != START.0 {
            return Err(Error::Invalid("the picture does not start with its code"));
        }
        clock.set(bits.take(8) as i32);
        bits.marker()?;
        if bits.flag() {
            return Err(Error::Invalid("this is not H.263"));
        }
        // How the picture should be shown.
        bits.skip(3);
        let mut header = PictureHeader {
            kind: Kind::I,
            quant: 0,
            rounds_down: false,
            pair: Pair::None,
            is_disposable: false,
            distances: (1, 2),
            first: 0,
        };
        let format = bits.take(3);
        let own = match format {
            7 => header.read_extended(bits, options)?,
            _ => {
                let mut own = Options::default();
                own.set_size(format)?;
                header.read_simple(bits, &mut own)?;
                *options = Some(own);
                own
            }
        };
        if header.pair != Pair::None {
            // The time and the quantiser of the B picture.
            bits.skip(if own.has_own_clock { 7 } else { 5 });
        }
        while bits.flag() {
            // Something that need not be known.
            bits.skip(8);
            bits.check()?;
        }
        if own.has_slices {
            bits.marker()?;
            header.first = bits.take(own.address_bits()) as usize;
            bits.marker()?;
        }
        bits.check()?;
        if header.quant == 0 {
            return Err(Error::Invalid("the quantiser is 0"));
        }
        if header.kind == Kind::B {
            header.distances = clock.distances();
        } else {
            clock.distance = clock.now.wrapping_sub(clock.last);
            clock.last = clock.now;
        }
        Ok(header)
    }

    /// Reads the header of a picture of Intel H.263. Only the start is as usual. `size` is what
    /// the container has.
    pub fn read_intel(
        bits: &mut BitReader,
        options: &mut Option<Options>,
        size: Option<(usize, usize)>,
    ) -> Result<PictureHeader> {
        if bits.take(START.1) != START.0 {
            return Err(Error::Invalid("the picture does not start with its code"));
        }
        // The time, which the container knows better.
        bits.skip(8);
        bits.marker()?;
        if bits.flag() {
            return Err(Error::Invalid("this is not H.263"));
        }
        // How the picture should be shown.
        bits.skip(3);
        let mut own = Options::default();
        let mut format = bits.take(3);
        let kind = if bits.flag() { Kind::P } else { Kind::I };
        if bits.flag() {
            own.vector_codes = VectorCodes::Long;
        }
        refuse(bits.flag(), "arithmetic coding")?;
        own.overlaps = bits.flag();
        let mut pair = if bits.flag() {
            Pair::Simple
        } else {
            Pair::None
        };
        let is_extended = format == 7;
        if is_extended {
            format = bits.take(3);
            bits.skip(2);
            own.has_filter = bits.flag();
            bits.skip(1);
            if bits.flag() {
                pair = Pair::Intel;
            }
            bits.skip(10);
        } else if format == 6 {
            return Err(Error::Invalid("the size of the picture"));
        }
        match format {
            6 => own.read_size(bits)?,
            _ => own.set_size(format)?,
        }
        if let (true, Some((width, height))) = (is_extended, size) {
            // The header only has the size for showing the picture.
            (own.width, own.height) = (width, height);
            if own.macroblocks() == 0 {
                return Err(Error::Invalid("the picture has no size"));
            }
        }
        *options = Some(own);
        let quant = bits.take(5);
        bits.skip(1);
        if pair != Pair::None {
            // The time and the quantiser of the B picture.
            bits.skip(5);
        }
        while bits.flag() {
            // Something that need not be known.
            bits.skip(8);
            bits.check()?;
        }
        bits.check()?;
        if quant == 0 {
            return Err(Error::Invalid("the quantiser is 0"));
        }
        Ok(PictureHeader {
            kind,
            quant,
            rounds_down: false,
            pair,
            is_disposable: false,
            distances: (1, 2),
            first: 0,
        })
    }

    /// Reads the header of a picture of Sorenson Spark. `options` change even if there is an
    /// error.
    pub fn read_spark(
        bits: &mut BitReader,
        options: &mut Option<Options>,
    ) -> Result<PictureHeader> {
        if bits.take(17) != 1 {
            return Err(Error::Invalid("the picture does not start with its code"));
        }
        let version = bits.take(5);
        if version > 1 {
            return Err(Error::Invalid("the version of Sorenson Spark"));
        }
        // The time, which the container knows better.
        bits.skip(8);
        let (width, height) = match bits.take(3) {
            0 => (bits.take(8), bits.take(8)),
            1 => (bits.take(16), bits.take(16)),
            2 => (352, 288),
            3 => (176, 144),
            4 => (128, 96),
            5 => (320, 240),
            6 => (160, 120),
            _ => return Err(Error::Invalid("the size of the picture")),
        };
        if width == 0 || height == 0 {
            return Err(Error::Invalid("the picture has no size"));
        }
        *options = Some(Options {
            width: width as usize,
            height: height as usize,
            levels: match version {
                1 => Levels::Sized,
                _ => Levels::Usual,
            },
            is_undivided: true,
            ..Options::default()
        });
        let kind = bits.take(2);
        // Whether a player should smooth the edges of blocks before it shows the picture.
        // Other pictures are predicted from the one without that.
        bits.skip(1);
        let quant = bits.take(5);
        while bits.flag() {
            // Something that need not be known.
            bits.skip(8);
            bits.check()?;
        }
        bits.check()?;
        if quant == 0 {
            return Err(Error::Invalid("the quantiser is 0"));
        }
        Ok(PictureHeader {
            kind: if kind == 0 { Kind::I } else { Kind::P },
            quant,
            rounds_down: false,
            pair: Pair::None,
            // The last value has no meaning, and FFmpeg takes it for the same.
            is_disposable: kind > 1,
            distances: (1, 2),
            first: 0,
        })
    }

    /// Reads the rest of a header as in the first version.
    fn read_simple(&mut self, bits: &mut BitReader, options: &mut Options) -> Result<()> {
        if bits.flag() {
            self.kind = Kind::P;
        }
        if bits.flag() {
            options.vector_codes = VectorCodes::Long;
        }
        refuse(bits.flag(), "arithmetic coding")?;
        options.overlaps = bits.flag();
        if bits.flag() {
            self.pair = Pair::Simple;
        }
        self.quant = bits.take(5);
        refuse(bits.flag(), "several videos in one stream")
    }

    /// Reads the rest of a header as in the second version.
    fn read_extended(
        &mut self,
        bits: &mut BitReader,
        options: &mut Option<Options>,
    ) -> Result<Options> {
        let mut format = None;
        match bits.take(3) {
            0 => {}
            1 => format = Some(options.insert(Options::default()).read(bits)?),
            _ => return Err(Error::Invalid("the kind of header")),
        }
        let own = options.as_mut();
        let own = own.ok_or(Error::Missing("the first header"))?;
        self.kind = match bits.take(3) {
            0 | 7 => Kind::I,
            1 => Kind::P,
            2 => {
                self.pair = Pair::Improved;
                Kind::P
            }
            3 => Kind::B,
            4 | 5 => return Err(Error::Unsupported("layers with more detail")),
            _ => return Err(Error::Invalid("the kind of picture")),
        };
        refuse(bits.flag(), "a new size for older pictures")?;
        refuse(bits.flag(), "a reduced resolution")?;
        self.rounds_down = bits.flag();
        bits.skip(3);
        refuse(bits.flag(), "several videos in one stream")?;
        match format {
            None => {}
            Some(6) => own.read_size(bits)?,
            Some(format) => own.set_size(format)?,
        }
        if own.macroblocks() == 0 {
            // The header that should have had it was damaged.
            return Err(Error::Missing("the size of the picture"));
        }
        if own.has_own_clock {
            if format.is_some() {
                // The number of pictures per second.
                bits.skip(8);
            }
            // More bits of the time.
            bits.skip(2);
        }
        if format.is_some() {
            if own.vector_codes == VectorCodes::Reversible && !bits.flag() {
                // Vectors can be of any size.
                bits.skip(1);
            }
            if own.has_slices {
                refuse(bits.flag(), "rectangular slices")?;
                refuse(bits.flag(), "slices in any order")?;
            }
        }
        if self.kind == Kind::B {
            // The numbers of the layer and of the one below.
            bits.skip(if format.is_some() { 8 } else { 4 });
        }
        self.quant = bits.take(5);
        Ok(*own)
    }
}

/// The start of a group of blocks or of a slice.
#[derive(Debug, Clone, Copy)]
pub struct SliceHeader {
    pub first: usize,
    pub quant: u32,
}

impl SliceHeader {
    pub fn read(bits: &mut BitReader, options: &Options) -> Result<SliceHeader> {
        if bits.take(16) != 0 {
            return Err(Error::Invalid("the start of a slice"));
        }
        // Zeros can fill up a byte.
        let zeros = bits.peek(18).leading_zeros() - 14;
        bits.skip(zeros + 1);
        if bits.left() < 13 {
            return Err(Error::UnexpectedEnd);
        }
        let header = if options.has_slices {
            bits.marker()?;
            let first = bits.take(options.address_bits()) as usize;
            // FFmpeg has this for 4CIF too, against the standard.
            if options.address_bits() > 11 {
                bits.marker()?;
            }
            let quant = bits.take(5);
            bits.marker()?;
            bits.skip(2);
            SliceHeader { first, quant }
        } else {
            let group = bits.take(5) as usize;
            bits.skip(2);
            SliceHeader {
                first: group * options.group_rows() * options.columns(),
                quant: bits.take(5),
            }
        };
        if header.first >= options.macroblocks() || header.quant == 0 {
            return Err(Error::Invalid("the start of a slice"));
        }
        Ok(header)
    }
}
