//! The values of the bands, which are stored in groups of four with the same number of bits.

use super::Reader;
use super::header::Header;
use crate::bits::BitReader;
use crate::error::{Error, Result};

/// How many samples have the same number of bits.
const GROUP: usize = 4;
/// How many groups share a flag that says whether they are empty.
const FLAGGED: usize = 8;

/// Four bits, each at the start of a word of its own.
const SPREAD: [u128; 16] = {
    let mut spread = [0; 16];
    let mut bits = 0;
    while bits < 16 {
        let mut place = 0;
        while place < 4 {
            spread[bits] |= ((bits >> (3 - place) & 1) as u128) << (32 * place);
            place += 1;
        }
        bits += 1;
    }
    spread
};

/// The header of a precinct, and the data behind it.
pub(super) struct Precinct<'a> {
    quantization: u32,
    refined: u32,
    /// For each band: whether empty groups have flags, and whether the numbers of bits are
    /// differences from the row above.
    kinds: Vec<(bool, bool)>,
    data: &'a [u8],
}

impl<'a> Precinct<'a> {
    pub fn read(data: &mut Reader<'a>, header: &Header) -> Result<Precinct<'a>> {
        let size = data.number(3)? as usize;
        let (quantization, refined) = (data.number(1)?, data.number(1)?);
        let mut bits = BitReader::new(data.take(header.bands.len().div_ceil(4))?);
        let kinds = header.bands.iter().map(|_| (bits.flag(), bits.flag()));
        Ok(Precinct {
            quantization,
            refined,
            kinds: kinds.collect(),
            data: data.take(size)?,
        })
    }
}

/// Takes the number of bits of a group, which is stored as the difference from another number.
#[inline(always)]
fn read_count(bits: &mut BitReader, near: i32, cut: i32) -> Result<i32> {
    let ones = bits.peek(32).leading_ones() as i32;
    if ones == 32 {
        return Err(Error::Invalid("the number of bits"));
    }
    bits.skip(ones as u32 + 1);
    // So many numbers are left below, and both directions take turns until then.
    let below = near - cut;
    Ok(near
        + match ones {
            _ if ones > 2 * below => ones - below,
            _ if ones & 1 != 0 => -((ones + 1) >> 1),
            _ => ones >> 1,
        })
}

/// Takes a row of bits for each of the four samples, the most important ones first.
#[inline(always)]
fn read_values(bits: &mut BitReader, mut count: u32) -> [u32; GROUP] {
    let mut values = 0;
    while count > 0 {
        let rows = count.min(8);
        let word = bits.take(4 * rows);
        for row in (0..rows).rev() {
            values = values << 1 | SPREAD[(word >> (4 * row) & 15) as usize];
        }
        count -= rows;
    }
    [0, 32, 64, 96].map(|place| (values >> place) as u32)
}

/// What is known about the slice while its precincts are read.
pub(super) struct Slice<'a> {
    header: &'a Header,
    /// The rows of each band that belong to the slice.
    bands: Vec<&'a mut [i32]>,
    /// The numbers of bits of the last row, for each band.
    counts: Vec<Vec<u8>>,
    /// How many bits were left out in the last precinct of each column, for each band.
    cuts: Vec<Vec<u32>>,
    /// Whether the groups of a packet are empty.
    flags: Vec<bool>,
}

impl<'a> Slice<'a> {
    pub fn new(header: &'a Header, bands: Vec<&'a mut [i32]>) -> Slice<'a> {
        let counts = header
            .bands
            .iter()
            .map(|band| vec![0; band.width.div_ceil(GROUP)]);
        Slice {
            header,
            bands,
            counts: counts.collect(),
            cuts: Vec::new(),
            flags: Vec::new(),
        }
    }

    /// Reads the values of a precinct. `place` is its column and its row in the slice, and `row`
    /// that in the picture.
    pub fn read(&mut self, precinct: &Precinct, place: (usize, usize), row: usize) -> Result<()> {
        let header = self.header;
        let cut = |band: &super::header::Band| band.cut(precinct.quantization, precinct.refined);
        let cuts: Vec<u32> = header.bands.iter().map(cut).collect();
        let old = match self.cuts.get(place.0) {
            Some(_) => Some(std::mem::replace(&mut self.cuts[place.0], cuts.clone())),
            None => {
                self.cuts.push(cuts.clone());
                None
            }
        };
        let mut data = Reader(precinct.data);
        for packet in &header.packets {
            let rows = packet.iter().filter(|(band, line)| {
                let band = &header.bands[*band];
                row * band.rows + line < band.height
            });
            let rows: Vec<(usize, usize)> = rows.copied().collect();
            if !rows.is_empty() {
                self.read_packet(precinct, &mut data, &rows, place, &cuts, old.as_deref())?;
            }
        }
        Ok(())
    }

    /// Reads some rows of several bands.
    fn read_packet(
        &mut self,
        precinct: &Precinct,
        data: &mut Reader,
        rows: &[(usize, usize)],
        place: (usize, usize),
        cuts: &[u32],
        old: Option<&[u32]>,
    ) -> Result<()> {
        let header = self.header;
        let mut bits = BitReader::new(data.0);
        let is_raw = bits.flag();
        let [size, counts_size, signs_size] = match header.has_long_sizes {
            true => [20, 20, 15],
            false => [15, 13, 11],
        }
        .map(|count| bits.take(count) as usize);
        data.take(bits.position() / 8)?;
        let columns = |band: usize| header.columns(&header.bands[band], place.0);

        self.flags.clear();
        if !is_raw {
            let mut bits = BitReader::new(data.0);
            for &(band, _) in rows {
                if precinct.kinds[band].0 {
                    let count = columns(band).len().div_ceil(GROUP * FLAGGED);
                    self.flags.extend((0..count).map(|_| bits.flag()));
                }
            }
            bits.align();
            data.take(bits.position() / 8)?;
        }

        let mut bits = BitReader::new(data.take(counts_size)?);
        let most = ((1 << header.count_bits) - 1).min(31);
        let mut flags = &self.flags[..];
        for &(band, line) in rows {
            let columns = columns(band);
            let counts = &mut self.counts[band][columns.start / GROUP..columns.end / GROUP];
            let (has_flags, has_above) = precinct.kinds[band];
            if is_raw {
                (counts.iter_mut()).for_each(|count| *count = bits.take(header.count_bits) as u8);
                if counts.iter().any(|&count| i32::from(count) > most) {
                    return Err(Error::Invalid("the number of bits"));
                }
                bits.check()?;
                continue;
            }
            let own;
            (own, flags) = match has_flags {
                true => flags.split_at(counts.len().div_ceil(FLAGGED)),
                false => (&[][..], flags),
            };
            let cut = cuts[band] as i32;
            let mut least = cut;
            if has_above && line == 0 {
                let old = old.ok_or(Error::Invalid("there is no row above"))?;
                least = least.max(old[band] as i32);
            }
            for (number, counts) in counts.chunks_mut(FLAGGED).enumerate() {
                let is_empty = own.get(number).is_some_and(|flag| *flag);
                for count in counts {
                    let near = match has_above {
                        true => i32::from(*count).max(least),
                        false => cut,
                    };
                    let value = match (is_empty, header.is_empty_zero) {
                        (true, true) => cut,
                        (true, false) => near,
                        _ => read_count(&mut bits, near, cut)?,
                    };
                    if !(0..=most).contains(&value) {
                        return Err(Error::Invalid("the number of bits"));
                    }
                    *count = value as u8;
                }
            }
            bits.check()?;
        }

        // A value must not become 0 before its sign is read.
        let fraction = if header.has_own_signs {
            0
        } else {
            header.fraction
        };
        let mut bits = BitReader::new(data.take(size)?);
        for &(band, line) in rows {
            let (cut, columns) = (cuts[band], columns(band));
            let counts = &self.counts[band][columns.start / GROUP..];
            let line = line + place.1 * header.bands[band].rows;
            let values = &mut self.bands[band][line * header.bands[band].stride()..][columns];
            for (values, &count) in values.as_chunks_mut::<GROUP>().0.iter_mut().zip(counts) {
                let count = u32::from(count).saturating_sub(cut);
                if count == 0 {
                    *values = [0; GROUP];
                    continue;
                }
                let signs = match header.has_own_signs {
                    true => 0,
                    false => bits.take(4),
                };
                let found = read_values(&mut bits, count);
                for (place, (to, value)) in values.iter_mut().zip(found).enumerate() {
                    let value = match header.is_uniform {
                        true => spread(value << cut, count + 1),
                        false if value == 0 => 0,
                        false => value << cut | 1 << cut >> 1,
                    };
                    let value = (value << fraction) as i32;
                    *to = if signs >> (3 - place) & 1 != 0 {
                        value.wrapping_neg()
                    } else {
                        value
                    };
                }
            }
            bits.check()?;
        }

        if header.has_own_signs {
            let mut bits = BitReader::new(data.take(signs_size)?);
            for &(band, line) in rows {
                let line = line + place.1 * header.bands[band].rows;
                let columns = columns(band);
                let values = &mut self.bands[band][line * header.bands[band].stride()..][columns];
                for value in values.iter_mut().filter(|value| **value != 0) {
                    *value <<= header.fraction;
                    if bits.flag() {
                        *value = value.wrapping_neg();
                    }
                }
                bits.check()?;
            }
        }
        Ok(())
    }
}

/// Repeats the bits of a value behind it, which has the effect of a division.
fn spread(mut value: u32, distance: u32) -> u32 {
    let mut sum: u32 = 0;
    while value > 0 {
        sum = sum.wrapping_add(value);
        value = value.checked_shr(distance).unwrap_or(0);
    }
    sum
}
