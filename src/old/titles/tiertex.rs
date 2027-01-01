//! SEQ by Tiertex, in a few games. Blocks of 8x8 pixels have a few colors, runs, or some new
//! pixels.

use super::*;

pub(crate) struct Seq;

impl Game for Seq {
    const SIZE: Option<(usize, usize)> = Some((256, 128));

    fn new(_: &mut Screen, _: &[u8]) -> Result<Seq> {
        Ok(Seq)
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let flags = bytes.byte()?;
        if flags & 1 != 0 {
            set_colors(&mut screen.palette, 0, bytes.take(768)?, vga)?;
        }
        if flags & 2 == 0 {
            return Ok(Shown::Change);
        }
        let kinds = bytes.take(128)?;
        let mut is_whole = true;
        for number in 0..512 {
            let kind = kinds[number / 4] >> (2 * (number % 4)) & 3;
            let start = number / 32 * 8 * 256 + number % 32 * 8;
            let mut block = [[0; 8]; 8];
            for (y, row) in block.iter_mut().enumerate() {
                row.copy_from_slice(&screen.pixels[start + 256 * y..][..8]);
            }
            match kind {
                0 => {}
                1 => read_block(&mut bytes, &mut block)?,
                2 => block = square(bytes.take(64)?),
                _ => loop {
                    // A few pixels with their places.
                    let [place, pixel] = bytes.array()?;
                    block[usize::from(place >> 3 & 7)][usize::from(place & 7)] = pixel;
                    if place & 0x80 != 0 {
                        break;
                    }
                },
            }
            is_whole &= matches!(kind, 1 | 2);
            for (y, row) in block.iter().enumerate() {
                screen.pixels[start + 256 * y..][..8].copy_from_slice(row);
            }
        }
        Ok(Shown::whole_if(is_whole))
    }
}

/// Divides 64 pixels into rows.
fn square(pixels: &[u8]) -> [[u8; 8]; 8] {
    let mut rows = [[0; 8]; 8];
    rows.as_flattened_mut().copy_from_slice(pixels);
    rows
}

/// Reads a block with runs, or with up to 128 colors of its own.
fn read_block(bytes: &mut Bytes, block: &mut [[u8; 8]; 8]) -> Result<()> {
    let count = bytes.byte()?;
    if count & 0x80 != 0 {
        match count & 3 {
            1 => *block = read_runs(bytes)?,
            2 => {
                let columns = read_runs(bytes)?;
                *block = std::array::from_fn(|y| columns.map(|column| column[y]));
            }
            _ => {}
        }
        return Ok(());
    }
    if count == 0 {
        return Err(Error::Invalid("the number of colors"));
    }
    let bits = (u8::BITS - (count - 1).leading_zeros()).max(1);
    let colors = bytes.take(count.into())?;
    for row in block {
        // The lowest bits come first.
        let data = bytes.take(bits as usize)?;
        let all = (data.iter().rev()).fold(0u64, |all, &byte| all << 8 | u64::from(byte));
        for (x, pixel) in row.iter_mut().enumerate() {
            let number = all >> (x as u32 * bits) & ((1 << bits) - 1);
            let color = colors.get(number as usize);
            *pixel = *color.ok_or(Error::Invalid("the number of a color"))?;
        }
    }
    Ok(())
}

/// Reads runs for 64 pixels. All lengths come first. They are negative if a pixel is repeated.
fn read_runs(bytes: &mut Bytes) -> Result<[[u8; 8]; 8]> {
    let mut counts = Vec::new();
    let mut size = 0;
    while size < 64 && counts.len() < 64 {
        let byte = bytes.byte()?;
        for half in [byte & 15, byte >> 4] {
            if size < 64 {
                let count = (half ^ 8) as i8 - 8;
                size += usize::from(count.unsigned_abs());
                counts.push(count);
            }
        }
    }
    let mut pixels = [0; 64];
    let mut pen = Pen::new(&mut pixels);
    for count in counts {
        let size = usize::from(count.unsigned_abs());
        let most = size.min(pen.left());
        match count < 0 {
            true => pen.fill(most, bytes.byte()?)?,
            false => pen.put(&bytes.take(size)?[..most])?,
        }
    }
    Ok(square(&pixels))
}
