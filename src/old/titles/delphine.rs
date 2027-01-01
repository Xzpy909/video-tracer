//! CIN by Delphine Software. The rows go from the bottom to the top. Where a picture ends early, the
//! rest is not that of the last one, but of the one before.

use super::*;

pub(crate) struct Cin {
    /// The last picture and the one before.
    last: [Vec<u8>; 2],
}

impl Game for Cin {
    fn new(screen: &mut Screen, _: &[u8]) -> Result<Cin> {
        Ok(Cin {
            last: [screen.pixels.clone(), screen.pixels.clone()],
        })
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let has_numbers = bytes.byte()? != 0;
        let count = bytes.small_word()?;
        let kind = bytes.byte()?;
        for number in 0..count {
            let number = match has_numbers {
                true => bytes.byte()?.into(),
                false => usize::from(number),
            };
            let [blue, green, red] = bytes.array()?;
            let color = screen.palette.get_mut(number);
            *color.ok_or(Error::Invalid("too many colors"))? = [red, green, blue];
        }

        let [last, now] = &mut self.last;
        let (size, data) = (now.len(), bytes.0);
        let result = match kind {
            9 | 34 => runs(data, now),
            35 | 36 => codes(data, size).and_then(|data| runs(&data, now)),
            37 => codes(data, size).map(|pixels| {
                now[..pixels.len()].copy_from_slice(&pixels);
                pixels.len()
            }),
            38 | 39 => copies(data, now),
            _ => Ok(0),
        };
        let has_differences = matches!(kind, 34 | 36 | 39);
        if has_differences {
            for (pixel, &last) in now.iter_mut().zip(&*last) {
                *pixel = pixel.wrapping_add(last);
            }
        }
        let rows = screen.pixels.chunks_exact_mut(screen.width).rev();
        for (row, now) in rows.zip(now.chunks_exact(screen.width)) {
            row.copy_from_slice(now);
        }
        self.last.swap(0, 1);
        result.map(|done| Shown::whole_if(done == size && !has_differences))
    }
}

/// Codes with 4 bits for the 15 bytes that are most frequent, and 12 bits for the others.
fn codes(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let (table, data) = data.split_at_checked(15).ok_or(Error::UnexpectedEnd)?;
    let mut halves = data.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    let mut output = Vec::new();
    while output.len() < most {
        let Some(half) = halves.next() else { break };
        output.push(match table.get(usize::from(half)) {
            Some(&byte) => byte,
            None => match (halves.next(), halves.next()) {
                (Some(high), Some(low)) => high << 4 | low,
                // One half more at the end, which makes the size even.
                _ => break,
            },
        });
    }
    Ok(output)
}

/// Runs of pixels. Gives how many there are.
fn runs(data: &[u8], pixels: &mut [u8]) -> Result<usize> {
    let mut bytes = Bytes(data);
    let mut pen = Pen::new(pixels);
    while bytes.0.len() > 1 && pen.left() > 0 {
        let code = bytes.byte()?;
        let count = usize::from(code & 0x7f) + 1;
        let most = count.min(pen.left());
        match code & 0x80 {
            0 => pen.put(&bytes.take(count)?[..most])?,
            _ => pen.fill(most, bytes.byte()?)?,
        }
    }
    Ok(pen.at)
}

/// Pixels, and copies from the same picture. Gives how many there are.
fn copies(data: &[u8], pixels: &mut [u8]) -> Result<usize> {
    let mut bytes = Bytes(data);
    let mut pen = Pen::new(pixels);
    while !bytes.0.is_empty() {
        let flags = bytes.byte()?;
        for bit in 0..8 {
            if bytes.0.is_empty() || pen.left() == 0 {
                return Ok(pen.at);
            }
            if flags >> bit & 1 != 0 {
                pen.put(bytes.take(1)?)?;
                continue;
            }
            let word = usize::from(bytes.small_word()?);
            let count = (word & 15) + 2;
            pen.repeat((word >> 4) + 1, count.min(pen.left()))?;
        }
    }
    Ok(pen.at)
}
