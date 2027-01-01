//! LEAD Screen Capture, which has rectangles that are packed as in PNG files.

use super::*;
use crate::inflate::{skip_header, unpack};

#[derive(Default)]
pub(crate) struct Lead;

const PIXEL: usize = 3;

/// Takes back what PNG does to a row before it packs it. `above` is the row above, or nothing.
fn undo(kind: u8, row: &mut [u8], above: &[u8]) -> Result<()> {
    for at in 0..row.len() {
        let before = |row: &[u8]| at.checked_sub(PIXEL).map_or(0, |at| row[at]);
        let up = above.get(at).copied().unwrap_or(0);
        let corner = if above.is_empty() { 0 } else { before(above) };
        let (left, up, corner) = (i32::from(before(row)), i32::from(up), i32::from(corner));
        let guess = match kind {
            0 => return Ok(()),
            1 => left,
            2 => up,
            3 => (left + up) / 2,
            4 => {
                let distance = |other: i32| (left + up - corner - other).abs();
                let [a, b, c] = [left, up, corner].map(distance);
                match (a <= b && a <= c, b <= c) {
                    (true, _) => left,
                    (_, true) => up,
                    _ => corner,
                }
            }
            _ => return Err(Error::Invalid("the kind of a row")),
        };
        row[at] = row[at].wrapping_add(guess as u8);
    }
    Ok(())
}

/// Joins the chunks with the packed data, which have a size, a name and a checksum.
fn join(data: &[u8]) -> Result<Vec<u8>> {
    let (mut data, mut packed) = (Bytes(data), Vec::new());
    while data.0.len() >= 12 {
        let size = u32::from_be_bytes(data.array()?) as usize;
        // A chunk without data says that this is the end.
        if &data.array()? != b"IDAT" {
            break;
        }
        packed.extend(data.take(size.min(data.0.len()))?);
        let _ = data.take(4);
    }
    Ok(packed)
}

impl Record for Lead {
    fn has_picture(&self, data: &[u8]) -> bool {
        data.len() != 2
    }

    fn layout(&self, _: u16, _: &[u8]) -> Result<Layout> {
        Ok((Pixels::Rgb, PIXEL))
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let mut data = Bytes(data);
        let count = usize::from(data.small_word()?);
        let mut places = Bytes(data.take(12 * count)?);
        let mut is_whole = false;
        for _ in 0..count {
            let [x, y, right, bottom]: [Result<usize>; 4] =
                std::array::from_fn(|_| places.small_word().map(usize::from));
            let (x, y, right, bottom) = (x?, y?, right?, bottom?);
            let size = u32::from_le_bytes(places.array()?) as usize;
            if x >= right || y >= bottom || bottom > screen.height {
                return Err(Error::Invalid("the place of a rectangle"));
            }
            let (width, height) = (right - x, bottom - y);
            let rows = screen.rows((x, screen.height - bottom), (width, height))?;
            let packed = join(data.take(size.min(data.0.len()))?)?;
            let mut pixels = Vec::new();
            let stride = 1 + PIXEL * width;
            unpack(skip_header(&packed)?, &mut pixels, stride * height)?;
            let mut pixels = Bytes(&pixels);
            let mut above = Vec::new();
            for row in rows.rev() {
                let [kind, bytes @ ..] = pixels.take(stride)? else {
                    break;
                };
                let row = &mut screen.bytes[row];
                row.copy_from_slice(bytes);
                undo(*kind, row, &above)?;
                above = row.to_vec();
            }
            is_whole |= (width, height) == (screen.width, screen.height);
        }
        Ok(is_whole)
    }
}
