//! What comes before the slices of a picture, and how its bands follow from that.

use super::Reader;
use super::sensor::{self, Prediction};
use crate::error::{Error, Result};
use crate::sensor::SensorPattern;

/// What the header says about a component.
#[derive(Debug, Clone, Copy)]
pub(super) struct Channel {
    pub bits: u32,
    /// How many columns and rows of the picture a sample stands for.
    pub scale: (usize, usize),
    /// How often it was split into bands, in each direction.
    pub levels: (u32, u32),
}

/// Where the details of a band are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Details {
    pub across: bool,
    pub down: bool,
}

/// What the splits make of a component.
#[derive(Debug, Clone)]
pub(super) struct Band {
    pub component: usize,
    /// Which split it comes from.
    pub level: u32,
    pub details: Details,
    pub width: usize,
    pub height: usize,
    /// How many rows are in a precinct.
    pub rows: usize,
    /// How much finer than others it is stored.
    gain: i32,
    /// Those with small numbers are the first to become finer.
    priority: u32,
}

impl Band {
    /// How many samples are stored for a row.
    pub fn stride(&self) -> usize {
        self.width.next_multiple_of(4)
    }

    /// How many bits are left out at the end of each value.
    pub fn cut(&self, quantization: u32, refined: u32) -> u32 {
        let refined = i32::from(self.priority < refined);
        (quantization as i32 - self.gain - refined).clamp(0, 15) as u32
    }
}

/// The curve that the samples go through at the end.
#[derive(Debug, Clone, Copy)]
pub(super) enum Curve {
    Line,
    /// A square, and a number that is added to it.
    Square(i64),
    /// Squares for dark and light samples with a line between them.
    Parts {
        ends: (i64, i64),
        power: u32,
    },
}

pub(super) struct Header {
    pub width: usize,
    pub height: usize,
    /// The width of a precinct, and its height in rows.
    pub precinct: (usize, usize),
    /// How many rows of precincts are in a slice.
    pub slice: usize,
    /// How many bits there are before the samples get their final size.
    pub bits: u32,
    /// How many of them are not stored.
    pub fraction: u32,
    /// How many bits the number of bits has when it is stored as it is.
    pub count_bits: u32,
    /// The first three components are differences.
    pub has_differences: bool,
    /// For the samples of a sensor.
    pub sensor: Option<SensorPattern>,
    pub prediction: Option<Prediction>,
    needs_prediction: bool,
    pub has_long_sizes: bool,
    /// Values are in the middle of what they can be in another way.
    pub is_uniform: bool,
    /// The signs come after the values.
    pub has_own_signs: bool,
    /// What a group without bits has: nothing, and not what is above.
    pub is_empty_zero: bool,
    pub curve: Curve,
    pub channels: Vec<Channel>,
    /// In the order of the stream.
    pub bands: Vec<Band>,
    /// The band and its row for everything in a packet. Precincts at the lower edge have less.
    pub packets: Vec<Vec<(usize, usize)>>,
}

impl Header {
    /// Reads everything up to the first slice.
    pub fn read(data: &mut Reader) -> Result<Header> {
        const EARLY: Error = Error::Invalid("the order of the header");
        let mut header: Option<Header> = None;
        let (mut levels, mut count) = ((0, 0), 0);
        let (mut weights, mut whole) = (None, 0);
        loop {
            if let [0xff, 0x20, ..] = data.0 {
                let mut header = header.ok_or(EARLY)?;
                header.check_sensor()?;
                header.add_bands(levels, whole, weights.ok_or(EARLY)?)?;
                return Ok(header);
            }
            let (marker, mut segment) = data.segment()?;
            match marker {
                // PIH
                0x12 => {
                    let (new, new_levels, new_count) = Header::read_picture(&mut segment)?;
                    (levels, count) = (new_levels, new_count);
                    header = Some(new);
                }
                // CDT
                0x13 => {
                    let header = header.as_mut().ok_or(EARLY)?;
                    header.read_channels(&mut segment, levels, count)?;
                }
                // WGT
                0x14 => weights = Some(segment.0),
                // NLT
                0x16 => header.as_mut().ok_or(EARLY)?.curve = read_curve(&mut segment)?,
                // CWD
                0x17 => whole = segment.number(1)? as usize,
                // CTS
                0x18 => {
                    let header = header.as_mut().ok_or(EARLY)?;
                    header.prediction = Some(Prediction::read(&mut segment)?);
                }
                // CRG
                0x19 if count == 4 => {
                    let header = header.as_mut().ok_or(EARLY)?;
                    header.sensor = sensor::read_pattern(&mut segment)?;
                }
                0x11 | 0x20 => return Err(Error::Invalid("there are no slices")),
                _ => {}
            }
        }
    }

    /// Reads the part that says the most.
    fn read_picture(data: &mut Reader) -> Result<(Header, (u32, u32), usize)> {
        // The size of all data, the profile and the level.
        data.take(8)?;
        let (width, height) = (data.number(2)? as usize, data.number(2)? as usize);
        let (column, slice) = (data.number(2)? as usize, data.number(2)? as usize);
        let count = data.number(1)? as usize;
        let groups = (data.number(1)?, data.number(1)?);
        let bits = data.number(1)?;
        let sizes = data.number(1)?;
        let order = data.number(1)?;
        let levels = data.number(1)?;
        let flags = data.number(1)?;
        let levels = (levels >> 4, levels & 15);
        let fraction = sizes >> 4;
        if width == 0 || height == 0 || slice == 0 {
            return Err(Error::Invalid("the size of the picture"));
        }
        if !(1..=8).contains(&levels.0) || levels.1 > levels.0.min(6) {
            return Err(Error::Unsupported("such a number of splits"));
        }
        let is_known = groups == (4, 8)
            && order >> 4 & 7 == 0
            && flags >> 4 & 3 < 2
            && flags >> 2 & 3 < 2
            && flags & 3 < 2;
        if !is_known || !(8..=20).contains(&bits) || fraction > 8 {
            return Err(Error::Unsupported("such a kind of JPEG XS"));
        }
        let has_differences = match order & 15 {
            0 => false,
            1 => true,
            3 => false,
            _ => return Err(Error::Invalid("the kind of the colors")),
        };
        if !(1..=4).contains(&count) {
            return Err(Error::Unsupported("JPEG XS with more than 4 components"));
        }
        let header = Header {
            width,
            height,
            precinct: ((column * 8) << levels.0, 1 << levels.1),
            slice,
            bits,
            fraction,
            count_bits: sizes & 15,
            has_differences,
            sensor: None,
            prediction: None,
            needs_prediction: order & 15 == 3,
            has_long_sizes: flags >> 7 != 0 || width * count >= 32752,
            is_uniform: flags >> 4 & 3 == 1,
            has_own_signs: flags >> 2 & 3 == 1,
            is_empty_zero: flags & 3 == 1,
            curve: Curve::Line,
            channels: Vec::new(),
            bands: Vec::new(),
            packets: Vec::new(),
        };
        Ok((header, levels, count))
    }

    fn read_channels(&mut self, data: &mut Reader, levels: (u32, u32), count: usize) -> Result<()> {
        if !self.channels.is_empty() {
            return Err(Error::Invalid("the order of the header"));
        }
        for _ in 0..count {
            let bits = data.number(1)?;
            let scale = data.number(1)?;
            let scale = (scale >> 4, scale & 15);
            if !(8..=16).contains(&bits) || bits > self.bits {
                return Err(Error::Invalid("the number of bits"));
            }
            if !matches!(scale.0, 1 | 2 | 4) || !matches!(scale.1, 1 | 2 | 4) {
                return Err(Error::Unsupported("such sizes of the components"));
            }
            // All have as many rows in a precinct as they have in the picture there.
            let down = levels.1.checked_sub(scale.1.ilog2());
            self.channels.push(Channel {
                bits,
                scale: (scale.0 as usize, scale.1 as usize),
                levels: (
                    levels.0,
                    down.ok_or(Error::Invalid("the number of splits"))?,
                ),
            });
        }
        let widest = self.channels.iter().map(|channel| channel.scale.0).max();
        self.precinct.0 *= widest.unwrap_or(1);
        if self.precinct.0 == 0 {
            self.precinct.0 = self.width;
        }
        Ok(())
    }

    /// Looks if the components are those of a sensor.
    fn check_sensor(&mut self) -> Result<()> {
        if self.has_differences || self.channels.iter().any(|channel| channel.scale != (1, 1)) {
            self.sensor = None;
        }
        if !self.needs_prediction {
            self.prediction = None;
        } else if self.prediction.is_none() {
            return Err(Error::Invalid("the order of the header"));
        } else if self.sensor.is_none() {
            return Err(Error::Invalid("the components of a sensor"));
        }
        Ok(())
    }

    /// Finds all bands and packets. The last `whole` components were not split.
    fn add_bands(&mut self, levels: (u32, u32), whole: usize, weights: &[u8]) -> Result<()> {
        let count = self.channels.len();
        if count == 0 || whole > 0 && (count < 4 || whole >= count) {
            return Err(Error::Invalid("the components"));
        }
        let split = count - whole;
        let mut weights = Reader(weights);
        let details = |across, down| Details { across, down };
        let mut packets = vec![Vec::new()];
        for level in (levels.1 + 1..=levels.0).rev() {
            if level == levels.0 {
                self.add_band(level, details(false, false), split, &mut weights)?;
            }
            self.add_band(level, details(true, false), split, &mut weights)?;
        }
        if levels.0 == levels.1 {
            self.add_band(levels.0, details(false, false), split, &mut weights)?;
        }
        packets[0].extend((0..self.bands.len()).map(|band| (band, 0)));
        for level in (1..=levels.1).rev() {
            let mut kinds = Vec::new();
            for (across, down) in [(true, false), (false, true), (true, true)] {
                let first = self.bands.len();
                self.add_band(level, details(across, down), split, &mut weights)?;
                kinds.push(first..self.bands.len());
            }
            for row in 0..1 << (levels.1 - level) {
                for bands in &kinds {
                    let rows = bands.clone().filter_map(|number| {
                        let band = &self.bands[number];
                        let scale = self.channels[band.component].scale.1;
                        let has_row = row % scale == 0 && row / scale < band.rows;
                        has_row.then_some((number, row / scale))
                    });
                    packets.push(rows.collect());
                }
            }
        }
        let first = self.bands.len();
        for component in split..count {
            if self.channels[component].scale != (1, 1) {
                return Err(Error::Invalid("the size of a component"));
            }
            self.channels[component].levels = (0, 0);
            self.bands.push(Band {
                component,
                level: 0,
                details: details(false, false),
                width: self.width,
                height: self.height,
                rows: self.precinct.1,
                gain: weights.number(1)? as i32,
                priority: weights.number(1)?,
            });
        }
        for row in 0..self.precinct.1 {
            packets.extend((first..self.bands.len()).map(|band| vec![(band, row)]));
        }
        self.packets = packets;
        Ok(())
    }

    /// Adds a band for each component that has it.
    fn add_band(
        &mut self,
        level: u32,
        details: Details,
        split: usize,
        weights: &mut Reader,
    ) -> Result<()> {
        for (component, channel) in self.channels[..split].iter().enumerate() {
            let most = channel.levels.1;
            if details.down && level > most {
                continue;
            }
            let down = match details.across || details.down {
                true => level.min(most),
                false => most,
            };
            let side = |size: usize, level: u32, has_details: bool| match has_details {
                true => size.div_ceil(1 << (level - 1)) / 2,
                false => size.div_ceil(1 << level),
            };
            let (width, height) = (
                self.width.div_ceil(channel.scale.0),
                self.height.div_ceil(channel.scale.1),
            );
            self.bands.push(Band {
                component,
                level,
                details,
                width: side(width, level, details.across),
                height: side(height, down, details.down),
                rows: 1 << (most - down),
                gain: weights.number(1)? as i32,
                priority: weights.number(1)?,
            });
        }
        Ok(())
    }

    /// The columns of a band that belong to a precinct.
    pub fn columns(&self, band: &Band, precinct: usize) -> std::ops::Range<usize> {
        let width = (self.precinct.0 / self.channels[band.component].scale.0) >> band.level;
        let start = (precinct * width).min(band.stride());
        // The last precinct has the rest.
        match (precinct + 1) * self.precinct.0 < self.width {
            true => start..start + width,
            false => start..band.stride(),
        }
    }
}

fn read_curve(data: &mut Reader) -> Result<Curve> {
    match data.number(1)? {
        1 => {
            let value = i64::from(data.number(2)?);
            Ok(Curve::Square((value & 0x7fff) - (value & 0x8000)))
        }
        2 => {
            let ends = (data.number(4)?.into(), data.number(4)?.into());
            let power = data.number(1)?;
            if ends.0 == 0 || ends.0 >= ends.1 || ends.1 >= 1 << 20 || !(1..=4).contains(&power) {
                return Err(Error::Invalid("the curve of the samples"));
            }
            Ok(Curve::Parts { ends, power })
        }
        _ => Err(Error::Unsupported("such a curve of the samples")),
    }
}
