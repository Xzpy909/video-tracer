//! The formats of Canopus for editing: HQ, HQA and HQX. Each picture is stored on its own, in
//! slices whose macroblocks are spread over the whole picture.

pub(crate) mod hq;
pub(crate) mod hqx;
#[cfg(test)]
mod random;
mod tables;

use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::parallel;
use crate::picture::{ChromaFormat, Picture};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;
use tables::{CODED, Codes, INVALID};

type Block = [i16; 64];

/// How many bits of a [value](coefficient_codes) tell the number of zeros.
const RUN_BITS: u32 = 7;

/// The codes for a number of zeros and the coefficient after them.
fn coefficient_codes(codes: &[(u8, Codes)]) -> Vlc {
    Vlc::new(list_codes(codes))
}

fn list_codes(codes: &[(u8, Codes)]) -> Vec<(u32, u8, u16)> {
    const LONGEST: u8 = 17;
    let mut all = Vec::new();
    let mut next = 0;
    for (length, codes) in codes {
        let codes = match codes {
            Codes::Some(codes) => codes.to_vec(),
            Codes::Values(most) => (1..=*most).collect(),
            Codes::Zeros => (0..64).map(|run| run << 8).collect(),
        };
        for code in codes {
            let [run, value] = code.to_be_bytes();
            let value = i16::from(value);
            let signs = if value == 0 { &[1][..] } else { &[1, -1] };
            for sign in signs {
                let meaning = (sign * value) << RUN_BITS | i16::from(run & 0x7f);
                all.push((next >> (LONGEST - length), *length, meaning as u16));
                next += 1 << (LONGEST - length);
            }
        }
    }
    all
}

/// Reads the coefficients after the first one. `scale` gets where each of them is in the order of
/// the stream.
#[inline(always)]
fn read_coefficients(
    bits: &mut BitReader,
    codes: &Vlc,
    block: &mut Block,
    last: usize,
    scale: impl Fn(usize, i32) -> i32,
) -> Result<()> {
    let mut at = 0;
    while at < last {
        let code = codes.read(bits)? as i16;
        let run = (code & ((1 << RUN_BITS) - 1)) as usize;
        if run == usize::from(INVALID >> 8 & 0x7f) {
            return Err(Error::Invalid("there is no such coefficient"));
        }
        at += run + 1;
        if at > 63 {
            break;
        }
        block[usize::from(ZIGZAG[at])] = scale(at, (code >> RUN_BITS).into()) as i16;
    }
    Ok(())
}

/// The planes of a macroblock in the order of the stream, and how many blocks each has next to
/// each other. There are always two below each other.
fn planes(chroma: ChromaFormat, has_alpha: bool) -> &'static [(usize, usize)] {
    let all: &[_] = match chroma {
        ChromaFormat::Yuv444 => &[(3, 2), (0, 2), (2, 2), (1, 2)],
        _ => &[(3, 2), (0, 2), (2, 1), (1, 1)],
    };
    if has_alpha { all } else { &all[1..] }
}

/// The codes that tell which blocks have something in them. Only video with transparency has them.
fn coded_codes() -> Vlc {
    Vlc::new(CODED)
}

/// Goes through the blocks of a macroblock. `coded` has a bit for each block of luma, and the
/// other planes follow these. `work` gets the plane, whether this is its first block, and whether
/// there is something in it.
fn for_each_block(
    planes: &[(usize, usize)],
    coded: u16,
    mut work: impl FnMut(usize, bool, bool) -> Result<()>,
) -> Result<()> {
    for &(plane, across) in planes {
        for index in 0..2 * across {
            let mask = if across == 2 { 1 } else { 3 } << (2 / across * index);
            work(plane, index == 0, coded & mask != 0)?;
        }
    }
    Ok(())
}

/// A part of the data, and the macroblocks in it. Their samples are put into the picture later,
/// because the slices are decoded at the same time.
struct Slice<'a, S> {
    data: &'a [u8],
    places: Vec<(usize, usize)>,
    /// For each macroblock whether its rows take turns between two fields.
    are_fields: Vec<bool>,
    blocks: Vec<[S; 64]>,
    error: Option<Error>,
}

impl<'a, S> Slice<'a, S> {
    /// `places` are counted in macroblocks.
    fn new(data: &'a [u8], places: Vec<(usize, usize)>) -> Slice<'a, S> {
        Slice {
            data,
            places,
            are_fields: Vec::new(),
            blocks: Vec::new(),
            error: None,
        }
    }
}

/// Cuts out the slices. Each one goes from a place to the next one.
fn split<'a>(data: &'a [u8], places: &[usize]) -> Vec<&'a [u8]> {
    let slice = |pair: &[usize]| data.get(pair[0]..pair[1]).unwrap_or_default();
    places.windows(2).map(slice).collect()
}

/// Decodes all slices into the picture. `read` adds the blocks of one macroblock, and tells whether
/// it consists of fields. This returns how many macroblocks are missing, and why.
fn decode<S: Copy + Send>(
    threads: usize,
    picture: &mut Picture<S>,
    planes: &[(usize, usize)],
    mut slices: Vec<Slice<S>>,
    read: impl Fn(&mut BitReader, &mut Vec<[S; 64]>) -> Result<bool> + Sync,
) -> (usize, Option<Error>) {
    let count = planes.iter().map(|(_, across)| 2 * across).sum();
    parallel::for_each(threads, slices.iter_mut().collect(), |slice| {
        let bits = &mut BitReader::new(slice.data);
        slice.blocks.reserve(count * slice.places.len());
        for _ in &slice.places {
            let result = read(bits, &mut slice.blocks);
            match result.and_then(|is_field| bits.check().map(|()| is_field)) {
                Ok(is_field) => slice.are_fields.push(is_field),
                Err(error) => {
                    slice.error = Some(error);
                    break;
                }
            }
        }
    });
    for slice in &slices {
        let macroblocks = slice.blocks.chunks_exact(count).zip(&slice.are_fields);
        for ((blocks, is_field), (x, y)) in macroblocks.zip(&slice.places) {
            let mut blocks = blocks.iter();
            for &(plane, across) in planes {
                let plane = &mut picture.planes[plane];
                let (step, down) = if *is_field { (2, 1) } else { (1, 8) };
                for index in 0..2 * across {
                    let (right, below) = (index % across, index / across);
                    let at = (16 * y + down * below) * plane.width + 8 * (across * x + right);
                    let rows = plane.samples[at..].chunks_mut(step * plane.width);
                    for (row, samples) in rows.zip(blocks.next().unwrap().as_chunks::<8>().0) {
                        row[..8].copy_from_slice(samples);
                    }
                }
            }
        }
    }
    let missing = slices.iter().map(|s| s.places.len() - s.are_fields.len());
    (missing.sum(), slices.iter().find_map(|slice| slice.error))
}
