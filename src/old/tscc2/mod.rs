//! TSCC2, a later format of Camtasia, which records the screen. Blocks of 16x8 pixels stay the
//! same or have one of two qualities.

#[cfg(test)]
mod random;
mod tables;

use std::sync::Arc;

use super::Bytes;
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::rv40::in_order;
use crate::svq3::ZIGZAG;
use crate::vlc::Vlc;

use tables::{COUNT_LENGTHS, COUNTS, FIRST, FIRST_LENGTHS, OTHER_LENGTHS, OTHERS, QUANTS};

/// The size of blocks that have a quality of their own.
const BLOCK: (usize, usize) = (16, 8);

/// The codes for each quality.
struct Codes {
    first: Vlc,
    counts: Vec<Vlc>,
    others: Vec<Vlc>,
}

/// The number that a letter stands for.
fn number(letter: u8) -> u8 {
    match letter {
        b'0'..=b'9' => letter - b'0',
        _ => letter - b'a' + 10,
    }
}

impl Codes {
    fn new() -> Codes {
        let codes = |lengths: &str, values: &[u16]| {
            in_order(lengths.bytes().map(number).zip(values.iter().copied()))
        };
        let counts = COUNTS.iter().zip(COUNT_LENGTHS).map(|(counts, lengths)| {
            let counts: Vec<u16> = counts.bytes().map(|count| number(count).into()).collect();
            codes(lengths, &counts)
        });
        Codes {
            first: codes(FIRST_LENGTHS, &FIRST),
            counts: counts.collect(),
            others: (OTHER_LENGTHS.iter().zip(OTHERS))
                .map(|(lengths, values)| codes(lengths, values))
                .collect(),
        }
    }
}

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    codes: Codes,
    picture: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder {
            size: None,
            codes: Codes::new(),
            picture: None,
            is_damaged: false,
        }
    }
}

/// Numbers have the least significant bit first, and codes do not. All bytes were turned around,
/// so here the numbers have to be.
fn take(bits: &mut BitReader, count: u32) -> u32 {
    bits.take(count).reverse_bits() >> (32 - count)
}

/// Each coefficient is a sum like this one, with 5 and 2 instead of cosines.
fn transform([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    [
        5 * (a + b + c) + 2 * d,
        5 * (a - c - d) + 2 * b,
        5 * (a - c + d) - 2 * b,
        5 * (a - b + c) - 2 * d,
    ]
}

/// Reads a block of 4x4 samples. Returns the first coefficient.
fn read_small(
    bits: &mut BitReader,
    codes: &Codes,
    quality: usize,
    expected: Option<u8>,
    store: impl FnMut((usize, [u8; 4])),
) -> Result<u8> {
    let first = match expected {
        None => take(bits, 8) as u8,
        Some(last) => {
            let change = match codes.first.read(bits)? {
                256 => take(bits, 8) as u8,
                change => change as u8,
            };
            last.wrapping_add(change)
        }
    };
    let mut block = [0; 16];
    let [even, odd, both] = QUANTS[quality];
    let mut set = |place: u8, value: i32| {
        let quant = match (place / 4 % 2, place % 2) {
            (0, 0) => even,
            (1, 1) => both,
            _ => odd,
        };
        block[usize::from(place)] = (quant * value + 0x80) >> 8;
    };
    set(0, first.into());
    let mut at = 1;
    for _ in 0..codes.counts[quality].read(bits)? {
        let code = match codes.others[quality].read(bits)? {
            0x1000 => take(bits, 12) as u16,
            code => code,
        };
        at += usize::from(code & 15);
        let &place = ZIGZAG
            .get(at)
            .ok_or(Error::Invalid("too many coefficients"))?;
        set(place, ((code >> 4) as u8 as i8).into());
        at += 1;
    }
    let mut columns = [[0; 4]; 4];
    for (x, column) in columns.iter_mut().enumerate() {
        *column = transform([0, 4, 8, 12].map(|y| block[x + y]));
    }
    let rows = [0, 1, 2, 3].map(|y| {
        transform(columns.map(|column| column[y])).map(|sum| ((sum + 32) >> 6).clamp(0, 255) as u8)
    });
    rows.into_iter().enumerate().for_each(store);
    Ok(first)
}

/// Reads one plane of a block.
fn read_block(
    bits: &mut BitReader,
    codes: &Codes,
    quality: usize,
    plane: &mut Plane<u8>,
    (x, y): (usize, usize),
) -> Result<()> {
    let width = plane.width;
    let row = |row: usize| (y + row) * width + x;
    if bits.flag() {
        let color = bits.flag().then(|| take(bits, 8) as u8);
        for y in 0..BLOCK.1 {
            let start = row(y);
            for sample in &mut plane.samples[start..start + BLOCK.0] {
                *sample = color.unwrap_or_else(|| take(bits, 8) as u8);
            }
        }
        return bits.check();
    }
    let mut first = None;
    for number in 0..8 {
        let (x, y) = (4 * (number % 4), 4 * (number / 4));
        let samples = &mut plane.samples;
        let store = |(line, values): (usize, [u8; 4])| {
            let start = row(y + line) + x;
            samples[start..start + 4].copy_from_slice(&values);
        };
        first = Some(read_small(bits, codes, quality, first, store)?);
    }
    bits.check()
}

impl Decoder {
    /// Changes the picture. Returns whether all of it is new.
    fn draw(codes: &Codes, data: &[u8], picture: &mut Picture<u8>) -> Result<bool> {
        let [across, down] = [
            picture.planes[0].width / BLOCK.0,
            picture.planes[0].height / BLOCK.1,
        ];
        let mut data = Bytes(data);
        let [first, second, _] = data.array()?;
        let qualities = [first, second].map(|quality| usize::from(quality).wrapping_sub(2));
        if qualities.iter().any(|&quality| quality >= QUANTS.len()) {
            return Err(Error::Invalid("the quality"));
        }
        // Which blocks have which quality.
        let length = u32::from_le_bytes(data.array()?) as usize;
        let mut kinds = Vec::with_capacity(across * down);
        for &run in data.take(length)? {
            kinds.resize(kinds.len() + usize::from(run & 63), run >> 6);
            if kinds.len() > across * down {
                break;
            }
        }
        if kinds.len() != across * down {
            return Err(Error::Invalid("the number of blocks"));
        }
        for (y, kinds) in kinds.chunks_exact(across).enumerate() {
            let size = match data.0.first() {
                Some(size) if size % 2 == 1 => usize::from(data.byte()? - 1),
                _ => u32::from_le_bytes(data.array()?) as usize / 2,
            };
            let row = data.take(size)?;
            let row: Vec<u8> = row.iter().map(|byte| byte.reverse_bits()).collect();
            let bits = &mut BitReader::new(&row);
            for (x, &kind) in kinds.iter().enumerate() {
                if let 1 | 2 = kind {
                    let quality = qualities[usize::from(kind - 1)];
                    for plane in &mut picture.planes {
                        read_block(bits, codes, quality, plane, (x * BLOCK.0, y * BLOCK.1))?;
                    }
                }
            }
        }
        Ok(kinds.iter().all(|kind| matches!(kind, 1 | 2)))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (width, height) = self.size.ok_or(Error::Missing("the size"))?;
        let data = match data {
            // Nothing changes.
            [] | [0, ..] => return Ok(()),
            [1, data @ ..] => data,
            _ => return Err(Error::Invalid("the kind of frame")),
        };
        check_size(width, height)?;
        let mut picture = match self.picture.take() {
            Some(picture) => picture,
            None => {
                self.is_damaged = true;
                let size = (
                    width.next_multiple_of(BLOCK.0),
                    height.next_multiple_of(BLOCK.1),
                );
                let chroma = ChromaFormat::Yuv444;
                Arc::new(Picture::new(size.0, size.1, chroma, 3, 0x80)?)
            }
        };
        let result = Decoder::draw(&self.codes, data, Arc::make_mut(&mut picture));
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        self.picture = Some(picture.clone());
        let mut info = FrameInfo::new(width, height, timestamp);
        info.is_key = is_key;
        info.is_damaged = self.is_damaged;
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.picture = None;
        self.is_damaged = false;
    }
}
