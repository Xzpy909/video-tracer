//! TrueMotion, which came before VP3 and is in the videos of many games. The three formats with
//! this name have little in common.

pub(crate) mod one;
#[cfg(test)]
mod random;
pub(crate) mod real_time;
mod tables;
pub(crate) mod two;

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// Reads the header of a frame, where each byte is changed by the one after it. Returns what
/// comes after it too.
fn read_header(data: &[u8]) -> Result<([u8; 128], &[u8])> {
    let first = data.first().ok_or(Error::UnexpectedEnd)?;
    let size = usize::from(first.rotate_left(3) & 0x7f);
    if size < 10 {
        return Err(Error::Invalid("the size of the header"));
    }
    let scrambled = data.get(1..=size).ok_or(Error::UnexpectedEnd)?;
    let mut header = [0; 128];
    for (byte, pair) in header.iter_mut().zip(scrambled.windows(2)) {
        *byte = pair[0] ^ pair[1];
    }
    Ok((header, &data[size..]))
}

/// Gives out a picture with green, blue and red.
fn show(
    picture: Picture<u8>,
    pixel_aspect: Option<(u32, u32)>,
    timestamp: Option<i64>,
    (is_key, is_damaged): (bool, bool),
    output: &mut Output,
) {
    let (width, height) = (picture.planes[0].width, picture.planes[0].height);
    let mut info = FrameInfo::new(width, height, timestamp);
    if picture.chroma == ChromaFormat::Yuv444 {
        info.color = Color {
            matrix: 0,
            full_range: Some(true),
            ..Color::default()
        };
    }
    info.pixel_aspect = pixel_aspect;
    info.is_key = is_key;
    info.is_damaged = is_damaged;
    let samples = Samples::Bytes(Arc::new(picture));
    output.show(Frame { samples, info });
}
