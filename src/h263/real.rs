//! RealVideo 1 and 2, which are like H.263 with other headers.
//!
//! Packets start with a table of the slices in them. Version 1 has a few more differences, and
//! version 2 is like H.263 with Annexes I, J and T, and B pictures.

use super::headers::{Kind, Levels, Options, Pair, PictureHeader, VectorCodes};
use super::macroblocks::RealSlice;
use super::{Decoder, Variant};
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

#[derive(Debug, Default)]
pub struct State {
    /// The size in the container.
    pub size: Option<(usize, usize)>,
    config: Option<Config>,
    clock: Clock,
}

/// What the container has for the decoder.
#[derive(Debug, Clone, Default)]
pub(crate) struct Config {
    has_long_vectors: bool,
    /// The three parts of the version.
    major: u32,
    minor: u32,
    micro: u32,
    /// The bits for which of the sizes a picture has. Number 0 is the one in the container.
    pub size_bits: u32,
    sizes: Vec<(usize, usize)>,
}

/// When pictures are shown, in no known unit.
#[derive(Debug, Clone, Copy, Default)]
struct Clock {
    now: i32,
    /// The time of the last picture that is not a B picture, and how much later it is than the
    /// one before.
    last: i32,
    distance: i32,
    /// How much later the last B picture is than the picture before it.
    part: i32,
}

impl Clock {
    /// Takes the last 15 bits of the time.
    fn set(&mut self, time: i32, is_b: bool) {
        let mut time = time | self.now & !0x7fff;
        if time - self.now > 0x4000 {
            time -= 0x8000;
        } else if time - self.now < -0x4000 {
            time += 0x8000;
        }
        if time == self.now {
            return;
        }
        self.now = time;
        if is_b {
            self.part = self.distance - (self.last - time);
        } else {
            self.distance = time - self.last;
            self.last = time;
        }
    }
}

impl Config {
    /// Reads the headers in RealMedia files, with or without those that all videos there have.
    pub fn read(mut data: &[u8]) -> Result<(Option<(usize, usize)>, Config)> {
        let mut size = None;
        if data.get(4..8) == Some(b"VIDO") {
            let fields = data.get(..26).ok_or(Error::UnexpectedEnd)?;
            let [width, height] =
                [12, 14].map(|at| u16::from_be_bytes([fields[at], fields[at + 1]]));
            size = Some((width.into(), height.into()));
            data = &data[26..];
        }
        let (start, sizes) = data.split_at_checked(8).ok_or(Error::UnexpectedEnd)?;
        let version = u32::from_be_bytes(start[4..].try_into().unwrap());
        let most = u32::from(start[1] & 7);
        let config = Config {
            has_long_vectors: start[3] & 1 != 0,
            major: version >> 28,
            minor: version >> 20 & 0xff,
            micro: version >> 12 & 0xff,
            size_bits: u32::BITS - most.leading_zeros(),
            sizes: sizes
                .as_chunks()
                .0
                .iter()
                .map(|&[width, height]| (4 * usize::from(width), 4 * usize::from(height)))
                .collect(),
        };
        Ok((size, config))
    }

    /// One of the other sizes, whose numbers start at 1.
    pub fn size(&self, number: usize) -> Result<(usize, usize)> {
        let size = self.sizes.get(number - 1);
        size.copied()
            .ok_or(Error::Invalid("the size of the picture"))
    }
}

/// Cuts a packet into slices. Each part also has the data of the next one, which can belong
/// to the same slice.
pub(crate) fn slices(data: &[u8]) -> Result<Vec<(&[u8], usize)>> {
    let (&count, rest) = data.split_first().ok_or(Error::UnexpectedEnd)?;
    let count = usize::from(count) + 1;
    let (table, data) = rest
        .split_at_checked(8 * count)
        .ok_or(Error::UnexpectedEnd)?;
    let starts = table.as_chunks::<8>().0.iter();
    let starts = starts.map(|&[a, b, c, d, start @ ..]| match [a, b, c, d] {
        // The first number of each entry is always 1, which tells how it is stored.
        [1, 0, 0, 0] => u32::from_le_bytes(start) as usize,
        _ => u32::from_be_bytes(start) as usize,
    });
    let mut starts: Vec<_> = starts.collect();
    starts.extend([data.len(); 2]);
    let parts = starts.windows(3).map(|places| {
        let part = data
            .get(places[0]..places[2])
            .filter(|_| places[0] < places[1]);
        let part = part.filter(|part| places[1] - places[0] <= part.len());
        Ok((
            part.ok_or(Error::Invalid("the table of slices"))?,
            places[1] - places[0],
        ))
    });
    parts.collect()
}

/// Reads the headers of slices, which all have those of the picture too.
struct Headers {
    config: Config,
    size: (usize, usize),
    clock: Clock,
}

impl Headers {
    /// Reads the header of a slice. `place` is the macroblock after the last one.
    fn read<'a>(
        &mut self,
        variant: Variant,
        (data, end): (&'a [u8], usize),
        place: usize,
    ) -> Result<(Options, RealSlice<'a>)> {
        let mut bits = BitReader::new(data);
        let mut header = PictureHeader {
            kind: Kind::I,
            quant: 0,
            rounds_down: false,
            pair: Pair::None,
            is_disposable: false,
            distances: (1, 2),
            first: place,
        };
        let mut options = Options {
            width: self.size.0,
            height: self.size.1,
            vector_codes: match self.config.has_long_vectors {
                true => VectorCodes::Long,
                false => VectorCodes::Usual,
            },
            ..Options::default()
        };
        let (mut count, mut means) = (None, None);
        if variant == Variant::Real1 {
            options.levels = Levels::Plain;
            options.overlaps = self.config.micro == 2;
            // A bit that is always 1, but FFmpeg does not mind.
            bits.skip(1);
            if bits.flag() {
                header.kind = Kind::P;
            }
            if bits.flag() {
                return Err(Error::Unsupported("two pictures in one"));
            }
            header.quant = bits.take(5);
            if header.kind == Kind::I && self.config.micro > 0 {
                means = Some([0; 3].map(|_| bits.take(8) as u8));
            }
            if place > 0 || bits.peek(12) == 0 {
                let (x, y) = (bits.take(6) as usize, bits.take(6) as usize);
                if x >= options.columns() {
                    return Err(Error::Invalid("the place of a slice"));
                }
                header.first = y * options.columns() + x;
                count = Some(bits.take(12) as usize);
            }
            bits.skip(3);
        } else {
            options.has_modified_quant = true;
            options.has_filter = true;
            header.kind = match bits.take(2) {
                0 | 1 => Kind::I,
                2 => Kind::P,
                _ => Kind::B,
            };
            options.predicts_intra = header.kind == Kind::I;
            if bits.flag() {
                return Err(Error::Invalid("a bit that is always 0"));
            }
            header.quant = bits.take(5);
            let is_new = self.config.minor >= 2;
            if header.kind == Kind::B && !is_new {
                return Err(Error::Invalid("this version has no B pictures"));
            }
            let time = match is_new {
                true => {
                    // Whether edges are smoothed, but decoders always do it.
                    bits.skip(1);
                    bits.take(13) << 2
                }
                false => bits.take(8) << 7,
            };
            if self.config.size_bits > 0 {
                let number = bits.take(self.config.size_bits) as usize;
                if number > 0 {
                    (options.width, options.height) = self.config.size(number)?;
                }
            }
            check_size(options.width, options.height)?;
            header.first = bits.take(options.address_bits()) as usize;
            self.clock.set(time as i32, header.kind == Kind::B);
            if header.kind == Kind::B {
                let Clock { part, distance, .. } = self.clock;
                if part <= 0 || part >= distance {
                    return Err(Error::Invalid("the time of a B picture"));
                }
                header.distances = (part, distance);
            }
            header.rounds_down = bits.flag();
        }
        if header.quant == 0 {
            return Err(Error::Invalid("the quantiser is 0"));
        }
        bits.check()?;
        let most = options.macroblocks().checked_sub(header.first);
        let most = most.filter(|&most| most > 0);
        let most = most.ok_or(Error::Invalid("the place of a slice"))?;
        let count = count.unwrap_or(most);
        if count > most {
            return Err(Error::Invalid("the size of a slice"));
        }
        let slice = RealSlice {
            header,
            bits,
            end: 8 * end,
            count,
            is_apart: variant == Variant::Real2,
            means,
        };
        Ok((options, slice))
    }
}

impl Decoder {
    pub(super) fn configure_real(&mut self, config: &[u8]) -> Result<()> {
        let (size, config) = Config::read(config)?;
        if config.major != if self.variant == Variant::Real1 { 1 } else { 2 } {
            return Err(Error::Unsupported("this version of RealVideo"));
        }
        self.real.size = size.or(self.real.size);
        // Only later ones have B pictures.
        self.has_late_pictures = self.variant == Variant::Real2 && config.minor >= 2;
        self.real.config = Some(config);
        Ok(())
    }

    pub(super) fn decode_real(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let config = self.real.config.clone();
        let size = self.real.size;
        let mut headers = Headers {
            config: config.ok_or(Error::Missing("the headers in the container"))?,
            size: size.ok_or(Error::Missing("the size of the video"))?,
            clock: self.real.clock,
        };
        check_size(headers.size.0, headers.size.1)?;
        let parts = slices(data)?;
        let variant = self.variant;
        let first = headers.read(variant, parts[0], 0);
        self.real.clock = headers.clock;
        let (options, mut slice) = first?;
        if data.len() < options.macroblocks() / 8 {
            return Err(Error::UnexpectedEnd);
        }
        let header = slice.header.clone();
        let kind = header.kind;
        self.show_picture(&options, &header, timestamp, output, |macroblocks, next| {
            macroblocks.start(&options);
            let mut number = 0;
            loop {
                let (place, is_longer) = macroblocks.read_real(&slice, &options, next)?;
                number += if is_longer { 2 } else { 1 };
                if place == options.macroblocks() {
                    return Ok(());
                }
                let part = parts.get(number).ok_or(Error::UnexpectedEnd)?;
                let (other, read) = headers.read(variant, *part, place)?;
                if read.header.kind != kind || other.macroblocks() != options.macroblocks() {
                    return Err(Error::Invalid("slices do not belong together"));
                }
                slice = read;
            }
        })
    }
}
