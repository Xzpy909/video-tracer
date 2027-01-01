//! Infinity IMM4, from cards for video surveillance. The codes are those of MPEG-4, but there are
//! no vectors, and pictures only depend on the last key frame.

use std::sync::{Arc, LazyLock};

use super::{put, show_full_range, swap};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::idct::{self, Block};
use crate::mpeg4::macroblocks::split;
use crate::mpeg4::tables::{
    COEFFICIENTS_INTER, ESCAPE, INTRA, PATTERNS_I, PATTERNS_LUMA, PATTERNS_P, STUFFING,
};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Plane, check_size};
use crate::vlc::Vlc;

/// What the packets of key frames and of others have.
pub(super) const KEY: u32 = 0x1978_1977;
pub(super) const INTER: u32 = 0x1225_0926;

struct Codes {
    /// For key frames and for others.
    patterns: [Vlc; 2],
    patterns_luma: Vlc,
    coefficients: Vlc,
}

static CODES: LazyLock<Codes> = LazyLock::new(|| Codes {
    patterns: [&PATTERNS_I[..], &PATTERNS_P].map(|codes| Vlc::new(codes.iter().copied())),
    patterns_luma: Vlc::new(PATTERNS_LUMA),
    coefficients: Vlc::new(COEFFICIENTS_INTER),
});

/// How coefficients get their size back.
struct Scale {
    factor: i32,
    offset: i32,
    /// Some coefficients can be twice as large as others.
    has_doubles: bool,
}

impl Scale {
    fn new(version: u32, quality: u32, is_key: bool) -> Result<Scale> {
        if version == 0 {
            let factors = if is_key { [24, 18, 12] } else { [30, 20, 15] };
            let factor = factors.get(quality as usize);
            return Ok(Scale {
                factor: *factor.ok_or(Error::Invalid("the quality"))?,
                offset: 0,
                has_doubles: false,
            });
        }
        let half = quality as i32;
        Ok(Scale {
            factor: 2 * half,
            offset: if half % 2 == 0 { half - 1 } else { half },
            has_doubles: version == 2,
        })
    }
}

fn read_coefficients(
    bits: &mut BitReader,
    block: &mut Block,
    first: usize,
    scale: &Scale,
) -> Result<()> {
    let mut at = first;
    while at < 64 {
        let event = CODES.coefficients.read(bits)?;
        let (is_last, run, level) = if event == ESCAPE {
            (bits.flag(), bits.take(6) as usize, bits.take_signed(8))
        } else {
            let (is_last, run, level) = split(event);
            let level = i32::from(level);
            (is_last, run, if bits.flag() { -level } else { level })
        };
        at += run;
        if at >= 64 {
            break;
        }
        let offset = if level < 0 {
            -scale.offset
        } else {
            scale.offset
        };
        // They come row by row, not along diagonals.
        block[at] = (offset + scale.factor * level) as i16;
        if is_last {
            break;
        }
        at += 1;
    }
    Ok(())
}

/// A picture that is being decoded.
struct Reader<'a> {
    bits: BitReader<'a>,
    scale: Scale,
    picture: Picture<u8>,
}

impl Reader<'_> {
    fn read_blocks(
        &mut self,
        (x, y): (usize, usize),
        coded: u16,
        is_intra: bool,
        has_doubles: bool,
    ) -> Result<()> {
        let mut blocks = [[0; 64]; 6];
        for (index, block) in blocks.iter_mut().enumerate() {
            if is_intra {
                block[0] = match self.bits.take(8) as i16 {
                    255 => 1024,
                    value => 8 * value,
                };
            }
            if coded >> (5 - index) & 1 == 0 {
                continue;
            }
            read_coefficients(&mut self.bits, block, is_intra.into(), &self.scale)?;
            if has_doubles && self.scale.has_doubles && index < 4 {
                let places = [0, 1, 8, 16];
                for place in &places[is_intra.into()..] {
                    block[*place] = block[*place].wrapping_mul(2);
                }
            }
        }
        for (index, block) in blocks.into_iter().enumerate() {
            let (plane, (x, y)) = match index {
                0..4 => (0, (16 * x + index % 2 * 8, 16 * y + index / 2 * 8)),
                _ => (index - 3, (8 * x, 8 * y)),
            };
            let plane = &mut self.picture.planes[plane];
            match is_intra {
                true => put(plane, (x, y), block),
                false => add(plane, (x, y), block),
            }
        }
        Ok(())
    }

    fn read_macroblock(&mut self, place: (usize, usize), is_key: bool) -> Result<()> {
        if !is_key && self.bits.flag() {
            return Ok(());
        }
        let pattern = CODES.patterns[usize::from(!is_key)].read(&mut self.bits)?;
        let (chroma, kind) = (pattern & 3, pattern & !3);
        let is_intra = kind == INTRA;
        if !is_key && !is_intra && kind != 0 || pattern >= STUFFING {
            return Err(Error::Unsupported("this kind of macroblock"));
        }
        let mut has_doubles = (is_key || is_intra) && self.bits.flag();
        let mut luma = CODES.patterns_luma.read(&mut self.bits)?;
        if !is_key && !is_intra {
            luma ^= 15;
            has_doubles = self.bits.flag();
            self.bits.skip(1);
        }
        let coded = luma << 2 | chroma;
        self.read_blocks(place, coded, is_key || is_intra, has_doubles)?;
        self.bits.check()
    }
}

/// Transforms a block and adds it to what is there.
fn add(plane: &mut Plane<u8>, (x, y): (usize, usize), mut block: Block) {
    idct::simple(&mut block);
    let samples = &mut plane.samples[y * plane.width + x..];
    idct::add(&block, samples, plane.width);
}

/// The last key frame.
struct Key {
    picture: Arc<Picture<u8>>,
    size: (usize, usize),
    is_damaged: bool,
}

#[derive(Default)]
pub(crate) struct Imm4 {
    /// The size in the container.
    size: Option<(usize, usize)>,
    key: Option<Key>,
}

impl Format for Imm4 {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() <= 32 {
            return Err(Error::UnexpectedEnd);
        }
        let size = match (data[8], data[10]) {
            (2.., _) => self.size.ok_or(Error::Missing("the size of the video"))?,
            (_, 1) => (352, 240),
            (_, 2) => (704, 240),
            (_, 4) => (480, 704),
            (_, 17) => (352, 288),
            (_, 18) => (704, 288),
            _ => (704, 576),
        };
        check_size(size.0, size.1)?;
        let mut words = data.to_vec();
        words.resize(data.len().next_multiple_of(4), 0);
        let words = swap(&words);
        let mut bits = BitReader::new(&words[24..]);
        let is_key = match bits.take(32) {
            KEY => true,
            INTER => false,
            _ => return Err(Error::Invalid("the kind of picture")),
        };
        let (version, quality) = (bits.take(16), bits.take(16));
        let scale = Scale::new(version, quality, is_key)?;
        let (columns, rows) = (size.0.div_ceil(16), size.1.div_ceil(16));
        if bits.left() < columns * rows {
            return Err(Error::UnexpectedEnd);
        }
        let (picture, was_damaged) = match &self.key {
            _ if is_key => {
                let chroma = ChromaFormat::Yuv420;
                let picture = Picture::new(16 * columns, 16 * rows, chroma, 3, 128)?;
                (picture, false)
            }
            Some((picture, last, is_damaged)) if *last == size => {
                ((**picture).clone(), *is_damaged)
            }
            _ => return Err(Error::Missing("the last key frame")),
        };
        let mut reader = Reader {
            bits,
            scale,
            picture,
        };
        let mut places = (0..rows).flat_map(|y| (0..columns).map(move |x| (x, y)));
        let result = places.try_for_each(|place| reader.read_macroblock(place, is_key));
        let picture = Arc::new(reader.picture);
        let is_damaged = was_damaged || result.is_err();
        if is_key {
            self.key = Some(Key {
                picture: picture.clone(),
                size,
                is_damaged,
            });
        }
        show_full_range(picture, size, timestamp, (is_key, is_damaged), output);
        result
    }

    fn reset(&mut self) {
        self.key = None;
    }
}
