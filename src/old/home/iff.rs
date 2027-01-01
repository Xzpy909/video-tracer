//! IFF pictures of the Amiga, and animations made of them (ANIM). A packet is what a `FORM` has:
//! its type and then chunks with names. Most pictures are divided into planes of bits.

use super::deltas::Planes;
use super::*;

/// What is the same for all pictures of a video.
#[derive(Clone)]
struct Header {
    form: [u8; 4],
    width: usize,
    height: usize,
    /// The number of bits for a color, without a mask.
    bits: usize,
    has_mask: bool,
    compression: u8,
    /// "Hold and modify": how many bits are for a color.
    held_bits: Option<u32>,
    /// Whether colors from 32 on are the first ones, half as bright.
    is_half_bright: bool,
}

/// What there is of the chunks that matter.
#[derive(Default)]
struct Chunks<'a> {
    header: Option<&'a [u8]>,
    colors: Option<&'a [u8]>,
    mode: u32,
    /// How a difference is stored.
    animation: Option<&'a [u8]>,
    body: Option<&'a [u8]>,
    difference: Option<&'a [u8]>,
    /// For the form `DEEP`.
    location: Option<&'a [u8]>,
    order: Option<&'a [u8]>,
    steps: Option<&'a [u8]>,
}

impl<'a> Chunks<'a> {
    fn read(mut bytes: Bytes<'a>) -> Result<Chunks<'a>> {
        let mut chunks = Chunks::default();
        while bytes.0.len() >= 8 {
            let name: [u8; 4] = bytes.array()?;
            let size = u32::from_be_bytes(bytes.array()?) as usize;
            // Some files end too early, and many leave out the last byte.
            let data = bytes.take(size.min(bytes.0.len()))?;
            bytes.take((size % 2).min(bytes.0.len()))?;
            let place = match &name {
                b"BMHD" | b"DGBL" => &mut chunks.header,
                b"CMAP" => &mut chunks.colors,
                b"ANHD" => &mut chunks.animation,
                b"BODY" | b"ABIT" | b"DBOD" => &mut chunks.body,
                b"DLTA" => &mut chunks.difference,
                b"DLOC" => &mut chunks.location,
                b"DPEL" => &mut chunks.order,
                b"TVDC" => &mut chunks.steps,
                b"CAMG" => {
                    chunks.mode = u32::from_be_bytes(Bytes(data).array()?);
                    continue;
                }
                _ => continue,
            };
            *place = Some(data);
        }
        Ok(chunks)
    }
}

impl Header {
    fn read(form: [u8; 4], data: &[u8], mode: u32) -> Result<Header> {
        let mut bytes = Bytes(data);
        let (width, height) = (bytes.word()?.into(), bytes.word()?.into());
        bytes.take(4)?;
        let bits = usize::from(bytes.byte()?);
        // The rest can be missing.
        let mask = bytes.byte().unwrap_or(0);
        let compression = bytes.byte().unwrap_or(0);
        let is_known = match &form {
            b"RGB8" | b"RGBN" => true,
            b"PBM " | b"ACBM" => (1..=8).contains(&bits),
            _ => matches!(bits, 1..=8 | 24 | 32),
        };
        if !is_known {
            return Err(Error::Unsupported("this number of bits per pixel"));
        }
        let is_held = mode & 0x800 != 0 && bits <= 8;
        Ok(Header {
            form,
            width,
            height,
            bits,
            has_mask: mask == 1,
            compression,
            held_bits: is_held.then_some(if bits > 6 { 6 } else { 4 }),
            is_half_bright: mode & 0x80 != 0 && bits == 6 && !is_held,
        })
    }
}

#[derive(Default)]
pub(crate) struct Iff {
    header: Option<Header>,
    palette: Option<Box<Palette>>,
    /// The picture that is shown, and the one before. Most differences are to the latter, because
    /// an Amiga changes one while it shows the other.
    shown: Planes,
    before: Planes,
}

impl Game for Iff {
    const HAS_SIZE: bool = true;

    fn new(_: &mut Screen, _: &[u8]) -> Result<Iff> {
        Ok(Iff::default())
    }

    fn read(&mut self, screen: &mut Screen, data: &[u8]) -> Result<Shown> {
        let mut bytes = Bytes(data);
        let form: [u8; 4] = bytes.array()?;
        if !matches!(
            &form,
            b"ILBM" | b"PBM " | b"ACBM" | b"DEEP" | b"RGB8" | b"RGBN"
        ) {
            return Err(Error::Invalid("the type of a form"));
        }
        let chunks = Chunks::read(bytes)?;
        if form == *b"DEEP" {
            return read_deep(screen, &chunks);
        }
        // What is in a later difference is the same.
        if let Some(header) = chunks.header
            && (self.header.is_none() || chunks.body.is_some())
        {
            self.header = Some(Header::read(form, header, chunks.mode)?);
        }
        let header = self.header.clone().ok_or(Error::Missing("the header"))?;
        if let Some(colors) = chunks.colors {
            self.set_palette(&header, colors)?;
        }
        if let Some(body) = chunks.body {
            let size = (header.width, header.height);
            let has_palette = header.bits <= 8 && header.held_bits.is_none();
            screen.set_size(size, has_palette)?;
            match (&form, header.compression) {
                (b"RGB8" | b"RGBN", 4) => read_repeated(screen, form == *b"RGB8", body)?,
                (b"PBM ", _) => self.show_bytes(screen, &header, body)?,
                (b"ILBM" | b"ACBM", _) => {
                    self.shown = read_planes(&header, body)?;
                    self.before = self.shown.clone();
                    self.show(screen, &header);
                }
                _ => return Err(Error::Unsupported("this compression")),
            }
            return Ok(Shown::Whole);
        }
        let Some(data) = chunks.difference else {
            return Ok(Shown::Nothing);
        };
        if self.shown.data.is_empty() {
            return Err(Error::Invalid("a difference without a picture"));
        }
        let mut info = Bytes(chunks.animation.ok_or(Error::Missing("the kind"))?);
        let kind = info.byte()?;
        info.take(19)?;
        let flags = u32::from_be_bytes(info.array()?);
        // Brushes are changed in place.
        let is_xor = kind == 5 && flags == 2;
        if !is_xor {
            std::mem::swap(&mut self.shown, &mut self.before);
        }
        let result = self.shown.change(kind, flags, data);
        self.show(screen, &header);
        result.map(|()| Shown::Change)
    }
}

impl Iff {
    fn set_palette(&mut self, header: &Header, data: &[u8]) -> Result<()> {
        let palette = self.palette.get_or_insert_with(|| Box::new([[0; 3]; 256]));
        set_colors(palette, 0, data, |color| color)?;
        if header.is_half_bright {
            let (first, second) = palette[..64].split_at_mut(32);
            for (dark, color) in second.iter_mut().zip(first) {
                *dark = color.map(|value| value / 2);
            }
        }
        Ok(())
    }

    /// The palette, or shades of gray if there is none.
    fn palette(&self, header: &Header) -> Palette {
        if let Some(palette) = &self.palette {
            return **palette;
        }
        let bits = header.held_bits.unwrap_or(header.bits as u32);
        std::array::from_fn(|number| match bits {
            8 => [number as u8; 3],
            _ => [((number * 255) >> bits).min(255) as u8; 3],
        })
    }

    /// Shows a picture where every pixel is a byte.
    fn show_bytes(&self, screen: &mut Screen, header: &Header, body: &[u8]) -> Result<()> {
        let mut bytes = Bytes(body);
        let palette = self.palette(header);
        let mut row = vec![0; header.width];
        for y in 0..header.height {
            match header.compression {
                0 => {
                    row.copy_from_slice(bytes.take(header.width)?);
                    bytes.take((header.width % 2).min(bytes.0.len()))?;
                }
                1 => unpack(&mut bytes, &mut row)?,
                _ => return Err(Error::Unsupported("this compression")),
            }
            let mut pixels: Vec<u32> = row.iter().map(|&pixel| pixel.into()).collect();
            show_row(screen, header, &palette, y, &mut pixels);
        }
        Ok(())
    }

    /// Shows the planes.
    fn show(&self, screen: &mut Screen, header: &Header) {
        let palette = self.palette(header);
        let mut pixels = vec![0; header.width];
        for y in 0..header.height {
            from_planes(&mut pixels, header.bits, |plane| self.shown.row(y, plane));
            show_row(screen, header, &palette, y, &mut pixels);
        }
        *screen.palette = palette;
    }
}

/// Shows one row, whatever its pixels are.
fn show_row(screen: &mut Screen, header: &Header, palette: &Palette, y: usize, row: &mut [u32]) {
    let places = y * row.len()..(y + 1) * row.len();
    let Some(colors) = &mut screen.colors else {
        *screen.palette = *palette;
        for (place, &pixel) in screen.pixels[places].iter_mut().zip(&*row) {
            *place = pixel as u8;
        }
        return;
    };
    match header.held_bits {
        Some(bits) => modify(row, bits, palette, |_, value| {
            value << (8 - bits) | value >> (2 * bits - 8)
        }),
        // The lowest bits are red.
        None => {
            for pixel in row.iter_mut() {
                *pixel = pixel.swap_bytes() >> 8;
            }
        }
    }
    colors[places].copy_from_slice(row);
}

/// Reads all planes of a picture.
fn read_planes(header: &Header, body: &[u8]) -> Result<Planes> {
    let count = header.bits + usize::from(header.has_mask);
    let mut planes = Planes::new(header.width, header.height, count);
    let mut bytes = Bytes(body);
    match (&header.form, header.compression) {
        // One plane after the other.
        (b"ACBM", 0 | 1) => {
            for plane in 0..count {
                for y in 0..header.height {
                    let row = planes.row_mut(y, plane);
                    row.copy_from_slice(bytes.take(row.len())?);
                }
            }
        }
        (b"ILBM", 0) => {
            let data = bytes.take(planes.data.len())?;
            planes.data.copy_from_slice(data);
        }
        (b"ILBM", 1) => {
            for row in planes.rows_mut() {
                unpack(&mut bytes, row)?;
            }
        }
        (b"ILBM", 2) => {
            for plane in 0..count {
                read_columns(&mut bytes, &mut planes, plane)?;
            }
        }
        _ => return Err(Error::Unsupported("this compression")),
    }
    Ok(planes)
}

/// Unpacks runs until the row is full.
fn unpack(bytes: &mut Bytes, row: &mut [u8]) -> Result<()> {
    let mut pen = Pen::new(row);
    while pen.left() > 0 {
        let count = bytes.byte()? as i8;
        match count {
            0.. => {
                let data = bytes.take(count as usize + 1)?;
                pen.put(&data[..data.len().min(pen.left())])?;
            }
            -128 => {}
            _ => {
                let count = pen.left().min(1 + usize::from(count.unsigned_abs()));
                pen.fill(count, bytes.byte()?)?;
            }
        }
    }
    Ok(())
}

/// Reads a plane as programs for the Atari ST store it: columns with runs of 16 bits.
fn read_columns(bytes: &mut Bytes, planes: &mut Planes, plane: usize) -> Result<()> {
    if bytes.array()? != *b"VDAT" {
        return Err(Error::Invalid("the start of a plane"));
    }
    bytes.take(4)?;
    let count = usize::from(bytes.word()?).checked_sub(2);
    let commands = bytes.take(count.ok_or(Error::Invalid("the number of commands"))?)?;
    let height = planes.height;
    let all = height * planes.row_size / 2;
    let mut at = 0;
    for &command in commands {
        if at == all {
            break;
        }
        let count = match command as i8 {
            0 | 1 => bytes.word()?.into(),
            count => usize::from(count.unsigned_abs()),
        };
        let run: Option<[u8; 2]> = match command as i8 {
            1.. => Some(bytes.array()?),
            _ => None,
        };
        for _ in 0..count.min(all - at) {
            let pair = run.map_or_else(|| bytes.array(), Ok)?;
            let row = planes.row_mut(at % height, plane);
            row[at / height * 2..][..2].copy_from_slice(&pair);
            at += 1;
        }
    }
    Ok(())
}

/// Reads the forms `RGB8` and `RGBN`, where each color has a number of pixels.
fn read_repeated(screen: &mut Screen, is_large: bool, body: &[u8]) -> Result<()> {
    let mut bytes = Bytes(body);
    let colors = screen.colors.as_mut().unwrap();
    let mut at = 0;
    while at < colors.len() {
        let (color, count) = match is_large {
            true => {
                let [red, green, blue, count] = bytes.array()?;
                ([red, green, blue], count & 127)
            }
            false => {
                let value = bytes.word()?;
                let color = [12, 8, 4].map(|shift| (value >> shift & 15) as u8 * 17);
                (color, value as u8 & 7)
            }
        };
        let mut count = usize::from(count);
        if count == 0 {
            count = bytes.byte()?.into();
        }
        if count == 0 {
            count = bytes.word()?.into();
        }
        if count == 0 {
            return Err(Error::Invalid("the length of a run"));
        }
        let end = colors.len().min(at + count);
        colors[at..end].fill(join(color));
        at = end;
    }
    Ok(())
}

/// Reads the form `DEEP`, where all colors of a pixel have 8 bits.
fn read_deep(screen: &mut Screen, chunks: &Chunks) -> Result<Shown> {
    let mut header = Bytes(chunks.header.ok_or(Error::Missing("the header"))?);
    let mut size = (header.word()?, header.word()?);
    let compression = header.word()?;
    if let Some(location) = chunks.location {
        let mut location = Bytes(location);
        size = (location.word()?, location.word()?);
    }
    let size = (usize::from(size.0), usize::from(size.1));
    // The kind of each part of a pixel, and its number of bits.
    let mut order = Bytes(chunks.order.ok_or(Error::Missing("the order of colors"))?);
    let count = u32::from_be_bytes(order.array()?) as usize;
    if !(3..=4).contains(&count) {
        return Err(Error::Unsupported("these parts of a pixel"));
    }
    // Where each part goes in a color.
    let mut shifts = [None; 4];
    for shift in &mut shifts[..count] {
        *shift = match (order.word()?, order.word()?) {
            (1, 8) => Some(16),
            (2, 8) => Some(8),
            (3, 8) => Some(0),
            // How opaque it is, in two ways.
            (4 | 17, 8) => None,
            _ => return Err(Error::Unsupported("these parts of a pixel")),
        };
    }
    let Some(body) = chunks.body else {
        return Ok(Shown::Nothing);
    };
    screen.set_size(size, false)?;
    let colors = screen.colors.as_mut().unwrap();
    colors.fill(0);
    let mut bytes = Bytes(body);
    let join = |pixel: &[u8]| {
        let parts = pixel.iter().zip(shifts);
        parts.fold(0, |color, (&value, shift)| {
            color | shift.map_or(0, |shift| u32::from(value) << shift)
        })
    };
    match compression {
        0 => {
            let pixels = bytes.take(count * colors.len())?.chunks_exact(count);
            for (color, pixel) in colors.iter_mut().zip(pixels) {
                *color = join(pixel);
            }
        }
        1 => {
            let mut at = 0;
            while at < colors.len() {
                let head = bytes.byte()? as i8;
                let size = match head {
                    0.. => head as usize + 1,
                    _ => 1 + usize::from(head.unsigned_abs()),
                };
                let end = colors.len().min(at + size);
                let places = &mut colors[at..end];
                if head < 0 {
                    places.fill(join(bytes.take(count)?));
                } else {
                    for color in places {
                        *color = join(bytes.take(count)?);
                    }
                }
                at = end;
            }
        }
        5 => {
            let mut table = Bytes(chunks.steps.ok_or(Error::Missing("the table of steps"))?);
            let mut steps = [0; 16];
            for step in &mut steps {
                *step = table.word()? as u8;
            }
            for row in colors.chunks_exact_mut(size.0) {
                for shift in &shifts[..count] {
                    read_steps(&mut bytes, &steps, row, *shift)?;
                }
            }
        }
        _ => return Err(Error::Unsupported("this compression")),
    }
    Ok(Shown::Whole)
}

/// Reads one part of all pixels in a row. Four bits are a step from the pixel before, or the
/// length of a run if that is 0.
fn read_steps(
    bytes: &mut Bytes,
    steps: &[u8; 16],
    row: &mut [u32],
    shift: Option<u32>,
) -> Result<()> {
    let mut value = 0u8;
    let mut is_run = false;
    let mut x = 0;
    while x < row.len() {
        let byte = bytes.byte()?;
        for number in [byte >> 4, byte & 15] {
            let count = match (is_run, steps[usize::from(number)]) {
                (true, _) => usize::from(number) + 1,
                (false, 0) => {
                    is_run = true;
                    continue;
                }
                (false, step) => {
                    value = value.wrapping_add(step);
                    1
                }
            };
            is_run = false;
            let end = row.len().min(x + count);
            if let Some(shift) = shift {
                for color in &mut row[x..end] {
                    *color |= u32::from(value) << shift;
                }
            }
            x = end;
        }
    }
    Ok(())
}
