//! Motion Pixels, from games. Some rectangles stay or get a single color, and the other pixels are
//! stored as the difference to the one before, in luma, Cb and Cr.

use std::sync::OnceLock;

use super::*;
use crate::bits::BitReader;
use crate::vlc::Vlc;

/// Luma with 5 bits, and the differences to red and blue.
type Yuv = [i32; 3];

#[derive(Default)]
pub(crate) struct MotionPixels {
    size: Option<(usize, usize)>,
    /// The first two bytes of the file's header for the video.
    config: Option<[u8; 2]>,
    canvas: Option<Canvas>,
    /// The first pixel of the row above.
    above: Yuv,
    /// The first pixel of each row.
    firsts: Vec<Yuv>,
    /// Every fourth pixel of every fourth row.
    corners: Vec<Yuv>,
    is_damaged: bool,
}

/// Red, green and blue with 5 bits, without limits.
fn colors([luma, red, blue]: Yuv) -> [i32; 3] {
    [
        (1000 * luma + 701 * red) / 1000,
        (1000 * luma - 357 * red - 172 * blue) / 1000,
        (1000 * luma + 886 * blue) / 1000,
    ]
}

fn to_pixel(yuv: Yuv) -> u32 {
    (colors(yuv).iter()).fold(0, |pixel, color| {
        pixel << 5 | color.clamp(&0, &31).unsigned_abs()
    })
}

/// What the differences of each pixel are. A few colors come from the one next to them in blue.
fn from_pixel(pixel: u32) -> Yuv {
    static ALL: OnceLock<Vec<Yuv>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let mut all = vec![[0; 3]; 1 << 15];
        for luma in 0..32 {
            for (red, blue) in (-31..32).flat_map(|red| (-31..32).map(move |blue| (red, blue))) {
                let colors = colors([luma, red, blue]);
                if colors.iter().all(|color| (0..32).contains(color)) {
                    let place = colors
                        .iter()
                        .fold(0, |place, &color| place << 5 | color as usize);
                    if all[place] == [0; 3] {
                        all[place] = [luma, red, blue];
                    }
                }
            }
        }
        for row in all.as_chunks_mut::<32>().0 {
            for first in 0..31 {
                for at in (first + 1..32).rev() {
                    if row[at] == [0; 3] {
                        row[at] = row[at - 1];
                    }
                }
                for at in 0..31 - first {
                    if row[at] == [0; 3] {
                        row[at] = row[at + 1];
                    }
                }
            }
        }
        all
    });
    all[pixel as usize & 0x7fff]
}

/// Reads the lengths of the codes, which are a tree.
fn read_lengths(
    bits: &mut BitReader,
    lengths: &mut Vec<u8>,
    mut length: u8,
    most: u8,
    count: usize,
) -> Result<()> {
    while bits.flag() {
        length += 1;
        if length > most {
            return Err(Error::Invalid("a code is too long"));
        }
        read_lengths(bits, lengths, length, most, count)?;
    }
    if lengths.len() == count {
        return Err(Error::Invalid("there are too many codes"));
    }
    lengths.push(length);
    Ok(())
}

/// Reads the differences.
struct Reader<'a, 'b> {
    bits: &'a mut BitReader<'b>,
    /// If there are none, all differences are the same.
    codes: Option<Vlc>,
    usual: u16,
    /// After the largest differences, the next one counts twice.
    scales: [i32; 3],
}

impl Reader<'_, '_> {
    /// Changes luma, and also the other two for some pixels.
    fn change(&mut self, yuv: &mut Yuv, count: usize) -> Result<()> {
        for (index, value) in yuv.iter_mut().enumerate().take(count) {
            let code = match &self.codes {
                Some(codes) => codes.read(self.bits)?,
                None => self.usual,
            };
            let code = i32::from(code);
            *value += (code - 7) * self.scales[index];
            self.scales[index] = if matches!(code, 0 | 14) { 2 } else { 1 };
            *value = (*value).clamp(if index == 0 { 0 } else { -32 }, 31);
        }
        Ok(())
    }
}

impl MotionPixels {
    /// Reads the first pixel of a row, which depends on the row above.
    fn start_row(
        &mut self,
        reader: &mut Reader,
        known: &[u8],
        y: usize,
        width: usize,
    ) -> Result<()> {
        let pixel = &mut self.canvas.as_mut().unwrap().pixels[y * width];
        if known[y * width] != 0 {
            reader.scales = [1; 3];
            self.above = from_pixel(*pixel);
            return Ok(());
        }
        reader.change(&mut self.above, if y.is_multiple_of(4) { 3 } else { 1 })?;
        self.firsts[y] = self.above;
        *pixel = to_pixel(self.above);
        Ok(())
    }

    /// Reads the other pixels of a row.
    fn draw_row(
        &mut self,
        reader: &mut Reader,
        known: &[u8],
        y: usize,
        width: usize,
    ) -> Result<()> {
        let pixels = self.canvas.as_mut().unwrap().row(y);
        let known = &known[y * width..];
        let mut yuv = self.firsts[y];
        let corner = |x: usize| (y / 4 * width + x) / 4;
        let mut x = 0;
        if known[0] == 0 {
            reader.scales = [1; 3];
            x = 1;
        }
        while x < width {
            let count = usize::from(known[x]);
            if count > 0 {
                if y.is_multiple_of(4) && (1..4).any(|row| known[x + row * width] < known[x]) {
                    for x in (x.next_multiple_of(4)..x + count).step_by(4) {
                        self.corners[corner(x)] = from_pixel(pixels[x]);
                    }
                }
                x += count;
                reader.scales = [1; 3];
                yuv = from_pixel(pixels[x - 1]);
                continue;
            }
            match (x % 4, y % 4) {
                (0, 0) => {
                    reader.change(&mut yuv, 3)?;
                    self.corners[corner(x)] = yuv;
                }
                (0, _) => {
                    reader.change(&mut yuv, 1)?;
                    let [_, red, blue] = self.corners[corner(x)];
                    yuv = [yuv[0], red, blue];
                }
                _ => reader.change(&mut yuv, 1)?,
            }
            pixels[x] = to_pixel(yuv);
            x += 1;
        }
        Ok(())
    }

    fn change(
        &mut self,
        data: &[u8],
        (width, height): (usize, usize),
        config: [u8; 2],
    ) -> Result<()> {
        let rest = &data[data.len() / 4 * 4..];
        let words = data.as_chunks().0.iter();
        let data: Vec<u8> = (words.flat_map(|&[a, b, c, d]| [d, c, b, a]))
            .chain(rest.iter().copied())
            .collect();
        let bits = &mut BitReader::new(&data);
        let canvas = (self.canvas).get_or_insert_with(|| Canvas::new(width, height));
        // How many pixels to the right of each one are known. Some rows below are looked at too.
        let mut known = vec![0u8; width * (height + 3)];
        let size = (width * height).ilog2() + 1;
        self.firsts.resize(height, [0; 3]);
        self.corners
            .resize(height.div_ceil(4) * width.div_ceil(4), [0; 3]);
        for has_color in [false, true] {
            if !has_color && config[1] & 2 == 0 {
                continue;
            }
            let counts = [(bits.take(12), 8), (bits.take(12), 4)];
            for (count, side) in counts {
                for _ in 0..count {
                    let place = bits.take(size) as usize;
                    let [wide, high] = [(); 2].map(|()| bits.take(side) as usize + 1);
                    let color = if has_color { bits.take(15) } else { 0 };
                    bits.check()?;
                    let (x, y) = (place % width, place / width);
                    let wide = wide.min(width - x);
                    for y in y..height.min(y + high) {
                        known[y * width + x] = wide as u8;
                        if has_color {
                            canvas.row(y)[x..x + wide].fill(color);
                        }
                    }
                }
            }
        }
        let count = bits.take(4) as usize;
        if count == 0 {
            return bits.check();
        }
        if known[0] == 0 {
            canvas.pixels[0] = bits.take(15);
            known[0] = 1;
        }
        let mut usual = 0;
        let codes = if count == 1 {
            usual = bits.take(4) as u16;
            None
        } else {
            let most = bits.take(4) as u8;
            let values: Vec<_> = (0..count).map(|_| bits.take(4) as u16).collect();
            let mut lengths = Vec::new();
            read_lengths(bits, &mut lengths, 0, most, count)?;
            if lengths.len() < count {
                return Err(Error::Invalid("there are too few codes"));
            }
            // They are from the right to the left.
            let mut code = 0u32;
            let pairs = lengths.iter().zip(values).rev();
            Some(Vlc::new(pairs.map(|(&length, value)| {
                let this = code >> (16 - length);
                code += 1 << (16 - length);
                (this, length, value)
            })))
        };
        let size = bits.take(18) + if config[0] == 5 { 0 } else { bits.take(18) };
        if size == 0 {
            return bits.check();
        }
        let mut reader = Reader {
            bits,
            codes,
            usual,
            scales: [1; 3],
        };
        for y in 0..height {
            self.start_row(&mut reader, &known, y, width)?;
        }
        for y in (0..height).step_by(2).chain((1..height).step_by(2)) {
            self.draw_row(&mut reader, &known, y, width)?;
        }
        bits.check()
    }
}

impl Format for MotionPixels {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.reset();
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.config = Some(*config.first_chunk().ok_or(Error::UnexpectedEnd)?);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        check_size(size.0, size.1)?;
        let config = self.config.ok_or(Error::Missing("the configuration"))?;
        let result = self.change(data, size, config);
        self.is_damaged |= result.is_err();
        let flags = (false, self.is_damaged);
        if let Some(canvas) = &self.canvas {
            let kind = Pixels::Bits15;
            canvas.show(size, kind, &[[0; 3]; 256], timestamp, flags, output)?;
        }
        result
    }

    fn reset(&mut self) {
        *self = MotionPixels {
            size: self.size,
            config: self.config,
            ..MotionPixels::default()
        };
    }
}
