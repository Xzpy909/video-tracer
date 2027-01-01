//! NuppelVideo, which programs that record television on Linux used. Most pictures are RTJPEG: like
//! JPEG, but with numbers of 2, 4 and 8 bits in place of codes.

use std::sync::Arc;

use super::{put, show};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::idct::Block;
use crate::mjpeg::WEIGHTS;
use crate::old::unpack_lzo;
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, check_size};
use crate::scan::ZIGZAG;

/// The size of the header of a packet, and of the one that other programs put behind it.
const HEADER: usize = 12;

#[derive(Default)]
pub(crate) struct NuppelVideo {
    size: Option<(usize, usize)>,
    /// Whether each picture has a second header, with its size and its quality.
    has_headers: bool,
    weights: Option<[[i32; 64]; 2]>,
    last: Option<Arc<Picture<u8>>>,
    is_damaged: bool,
}

/// Reads a block. There is none if it is still the same.
fn read_block(bits: &mut BitReader, weights: &[i32; 64]) -> Result<Option<Block>> {
    let first = bits.take(8);
    if first == 255 {
        bits.check()?;
        return Ok(None);
    }
    let mut block = [0; 64];
    let mut set = |at: usize, value: i32| {
        // Columns are stored as rows.
        let place = ZIGZAG[at];
        let place = usize::from(place >> 3 | (place & 7) << 3);
        block[place] = value.wrapping_mul(weights[place]) as i16;
    };
    set(0, first as i32);
    // The last coefficient comes first. The smallest number says that the others have more bits.
    let mut at = bits.take(6) as usize;
    for size in [2, 4, 8] {
        bits.back_to(bits.position().next_multiple_of(size as usize));
        while at > 0 {
            let value = bits.take_signed(size);
            if size < 8 && value == -1 << (size - 1) {
                break;
            }
            set(at, value);
            at -= 1;
        }
    }
    bits.check()?;
    Ok(Some(block))
}

fn read_weights(data: &[u8]) -> Result<[[i32; 64]; 2]> {
    let data = data.get(..512).ok_or(Error::UnexpectedEnd)?;
    let mut numbers = data
        .as_chunks()
        .0
        .iter()
        .map(|&bytes| i32::from_le_bytes(bytes));
    Ok([(); 2].map(|()| [(); 64].map(|()| numbers.next().unwrap_or(0))))
}

impl NuppelVideo {
    /// Changes the picture.
    fn read(&self, data: &[u8], picture: &mut Picture<u8>, size: (usize, usize)) -> Result<()> {
        let weights = self.weights.as_ref();
        let weights = weights.ok_or(Error::Missing("the weights of the coefficients"))?;
        let bits = &mut BitReader::new(data);
        for y in 0..size.1 / 16 {
            for x in 0..size.0 / 16 {
                for index in 0..6 {
                    let (plane, place) = match index {
                        0..4 => (0, (16 * x + index % 2 * 8, 16 * y + index / 2 * 8)),
                        _ => (index - 3, (8 * x, 8 * y)),
                    };
                    if let Some(block) = read_block(bits, &weights[plane.min(1)])? {
                        put(&mut picture.planes[plane], place, block);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Format for NuppelVideo {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width.next_multiple_of(2), height.next_multiple_of(2)));
        self.reset();
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.has_headers = fourcc == *b"RJPG";
    }

    /// Takes the weights of the coefficients.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if !config.is_empty() {
            self.weights = Some(read_weights(config)?);
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let (header, data) = data.split_at_checked(HEADER).ok_or(Error::UnexpectedEnd)?;
        if header.starts_with(b"DR") {
            self.weights = Some(read_weights(data)?);
            return Ok(());
        }
        if header[0] != b'V' {
            return Err(Error::Invalid("the header of a packet"));
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let kind = header[1];
        let unpacked;
        let mut data = data;
        if matches!(kind, b'2' | b'3') {
            unpacked = unpack_lzo(data, size.0 * size.1 * 3 / 2 + HEADER)?;
            data = &unpacked;
        }
        let mut size = size;
        if self.has_headers && !matches!(kind, b'N' | b'L') {
            let (header, rest) = data.split_at_checked(HEADER).ok_or(Error::UnexpectedEnd)?;
            if header[0] != b'V' && header[4..6] != [12, 0] {
                return Err(Error::Invalid("the second header"));
            }
            let side = |at: usize| {
                let side = u16::from_le_bytes([header[at], header[at + 1]]);
                usize::from(side).next_multiple_of(2)
            };
            size = (side(6), side(8));
            check_size(size.0, size.1)?;
            let quality = i32::from(header[10]).max(1);
            self.weights = Some(WEIGHTS.map(|plane| plane.map(|weight| (weight << 7) / quality)));
            data = rest;
            if self.size != Some(size) {
                self.size = Some(size);
                self.last = None;
            }
        }
        // Key frames start with a black picture.
        let is_key = match kind {
            b'1' | b'2' => header[2] == 0,
            _ => kind != b'L',
        };
        let mut picture = match self.last.take().filter(|_| !is_key) {
            Some(last) => last,
            None => {
                let chroma = ChromaFormat::Yuv420;
                let mut picture = Picture::tight(size.0, size.1, chroma, 3, 128)?;
                picture.planes[0].samples.fill(0);
                Arc::new(picture)
            }
        };
        let result = match kind {
            b'0' | b'3' => {
                let mut data = data;
                let planes = &mut Arc::make_mut(&mut picture).planes;
                planes.iter_mut().try_for_each(|plane| {
                    let (samples, rest) =
                        (data.split_at_checked(plane.samples.len())).ok_or(Error::UnexpectedEnd)?;
                    plane.samples.copy_from_slice(samples);
                    data = rest;
                    Ok(())
                })
            }
            b'1' | b'2' => self.read(data, Arc::make_mut(&mut picture), size),
            b'N' | b'L' => Ok(()),
            _ => Err(Error::Unsupported("this kind of picture")),
        };
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        self.last = Some(picture.clone());
        show(picture, size, timestamp, (is_key, self.is_damaged), output);
        result
    }

    fn reset(&mut self) {
        self.last = None;
        self.is_damaged = false;
    }
}
