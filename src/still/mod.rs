//! Formats for still images, which some video uses for each of its frames.

mod bmp;
mod dpx;
mod png;
#[cfg(test)]
mod random;
mod targa;
mod tiff;

use std::borrow::Cow;
use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

/// Reads a whole file.
type Read = fn(&[u8]) -> Result<Image<'_>>;

/// Decodes images. Only CorePNG needs something from the container.
pub(crate) struct Decoder {
    read: Read,
    /// Whether an image can be the difference from the last one.
    has_changes: bool,
    is_key: Option<bool>,
    last: Option<Last>,
}

/// The last image, if others can need it.
struct Last {
    size: (usize, usize),
    rows: Rows<'static>,
    is_damaged: bool,
}

impl Decoder {
    fn new(read: Read) -> Decoder {
        Decoder {
            read,
            has_changes: false,
            is_key: None,
            last: None,
        }
    }

    pub fn png() -> Decoder {
        Decoder::new(png::read)
    }

    pub fn tiff() -> Decoder {
        Decoder::new(tiff::read)
    }

    pub fn targa() -> Decoder {
        Decoder::new(targa::read)
    }

    pub fn bmp() -> Decoder {
        Decoder::new(bmp::read)
    }

    pub fn dpx() -> Decoder {
        Decoder::new(dpx::read)
    }

    /// Adds the last image to one of CorePNG, if it needs that, and returns whether it does.
    fn add_last(&mut self, image: &mut Image) -> Result<bool> {
        let Contents::Rows(rows) = &mut image.contents else {
            return Ok(false);
        };
        let last = match (self.is_key, &self.last) {
            // The first one cannot need another.
            (Some(true), _) | (None, None) => None,
            (Some(false), Some(last)) => Some(last),
            (Some(false), None) => return Err(Error::Missing("the last frame")),
            (None, Some(_)) => return Err(Error::Missing("whether it is a key frame")),
        };
        if let Some(last) = last {
            if matches!(rows.store, Store::Packed(..8)) {
                return Err(Error::Unsupported(
                    "differences of samples with so few bits",
                ));
            }
            if last.size != image.size || !last.rows.is_like(rows) {
                return Err(Error::Invalid("the kind of the image changes"));
            }
            for (byte, &last) in rows.data.to_mut().iter_mut().zip(&*last.rows.data) {
                *byte = byte.wrapping_add(last);
            }
            image.is_damaged |= last.is_damaged;
        }
        let is_changed = last.is_some();
        self.last = Some(Last {
            size: image.size,
            rows: Rows {
                data: Cow::Owned(rows.data.to_vec()),
                palette: rows.palette.clone(),
                ..*rows
            },
            is_damaged: image.is_damaged,
        });
        Ok(is_changed)
    }
}

impl Format for Decoder {
    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.has_changes = &fourcc == b"PNG1";
    }

    fn set_key_frame(&mut self, is_key: bool) {
        self.is_key = Some(is_key);
    }

    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if !data.is_empty() {
            let mut image = (self.read)(data)?;
            let is_changed = self.has_changes && self.add_last(&mut image)?;
            let mut frame = image.frame(timestamp)?;
            frame.info.is_key = !is_changed;
            output.show(frame);
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

/// Red, green, blue and how opaque it is, for each number.
type Palette = [[u8; 4]; 256];

/// How the samples of a row are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    /// With up to 16 bits each and without gaps, the highest bit first.
    Packed(u8),
    /// Two bytes each, of which this many bits are used.
    Words { is_big: bool, depth: u8 },
}

/// What the samples of a pixel are. Another one can come after these, which tells how opaque it
/// is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Gray,
    Rgb,
    Bgr,
    /// The one for how opaque it is comes first here.
    Abgr,
}

impl Order {
    /// Where the samples of each plane are.
    fn places(self) -> &'static [usize] {
        match self {
            Order::Gray => &[0, 1],
            Order::Rgb => &[1, 2, 0, 3],
            Order::Bgr => &[1, 0, 2, 3],
            Order::Abgr => &[2, 1, 3, 0],
        }
    }
}

/// An image without compression.
#[derive(Debug)]
struct Image<'a> {
    size: (usize, usize),
    contents: Contents<'a>,
    color: Color,
    pixel_aspect: Option<(u32, u32)>,
    /// Whether some of it is missing.
    is_damaged: bool,
}

#[derive(Debug)]
enum Contents<'a> {
    Rows(Rows<'a>),
    /// Three planes with 8 bits.
    Yuv(Picture<u8>),
}

#[derive(Debug)]
struct Rows<'a> {
    data: Cow<'a, [u8]>,
    /// Where the first row starts.
    start: usize,
    /// From one row to the next one.
    stride: usize,
    store: Store,
    /// How many samples a pixel has.
    channels: usize,
    order: Order,
    is_upside_down: bool,
    /// Whether 0 is the brightest.
    is_inverted: bool,
    palette: Option<Box<Palette>>,
}

impl<'a> Rows<'a> {
    /// Rows from top to bottom, one right after another.
    fn new(data: Cow<'a, [u8]>, stride: usize, store: Store, channels: usize) -> Rows<'a> {
        Rows {
            data,
            start: 0,
            stride,
            store,
            channels,
            order: if channels < 3 {
                Order::Gray
            } else {
                Order::Rgb
            },
            is_upside_down: false,
            is_inverted: false,
            palette: None,
        }
    }

    /// Whether the bytes of another image have the same places and meaning.
    fn is_like(&self, other: &Rows) -> bool {
        let layout = |rows: &Rows| {
            let place = (rows.start, rows.stride, rows.data.len());
            (place, rows.store, rows.channels, rows.palette.is_some())
        };
        layout(self) == layout(other)
    }

    fn picture<S: Sample>(&self, (width, height): (usize, usize)) -> Result<Picture<S>> {
        let (chroma, planes) = match &self.palette {
            Some(palette) if palette.iter().all(|color| color[3] == 255) => {
                (ChromaFormat::Yuv444, 3)
            }
            Some(_) => (ChromaFormat::Yuv444, 4),
            None if self.order == Order::Gray => (ChromaFormat::Gray, self.channels),
            None => (ChromaFormat::Yuv444, self.channels),
        };
        let mut picture = Picture::tight(width, height, chroma, planes, S::from_word(0))?;
        let (depth, is_packed) = match self.store {
            Store::Packed(bits) => (bits, true),
            Store::Words { depth, .. } => (depth, false),
        };
        let row_size = match is_packed {
            true => (width * self.channels * usize::from(depth)).div_ceil(8),
            false => 2 * width * self.channels,
        };
        let data = self.data.get(self.start..).unwrap_or_default();
        if self.stride < row_size || data.len() < self.stride * (height - 1) + row_size {
            return Err(Error::UnexpectedEnd);
        }
        let most = u16::MAX >> (16 - depth);
        let inverted = if self.is_inverted { most } else { 0 };
        // Values with fewer bits get 8.
        let factor = if depth < 8 && self.palette.is_none() {
            255 / most
        } else {
            1
        };
        let mut room = Vec::new();
        for (y, row) in data.chunks(self.stride).take(height).enumerate() {
            let row = &row[..row_size];
            let y = match self.is_upside_down {
                true => height - 1 - y,
                false => y,
            };
            room.clear();
            match self.store {
                Store::Packed(8) if self.palette.is_none() => {
                    let invert = inverted as u8;
                    for (plane, &place) in picture.planes.iter_mut().zip(self.order.places()) {
                        let samples = &mut plane.samples[y * width..][..width];
                        pick(row, self.channels, place, samples, |byte| {
                            S::from_word((byte ^ invert).into())
                        });
                    }
                    continue;
                }
                Store::Packed(8) => room.extend(row.iter().map(|&byte| u16::from(byte) ^ inverted)),
                Store::Packed(bits) => {
                    unpack(row, bits, |value| room.push((value ^ inverted) * factor));
                }
                Store::Words { is_big: true, .. } => {
                    let pairs = row.as_chunks().0.iter();
                    room.extend(pairs.map(|&pair| u16::from_be_bytes(pair) & most ^ inverted));
                }
                Store::Words { .. } => {
                    let pairs = row.as_chunks().0.iter();
                    room.extend(pairs.map(|&pair| u16::from_le_bytes(pair) & most ^ inverted));
                }
            }
            match &self.palette {
                Some(palette) => {
                    for (plane, color) in picture.planes.iter_mut().zip([1, 2, 0, 3]) {
                        let samples = plane.samples[y * width..][..width].iter_mut();
                        for (sample, &number) in samples.zip(&room) {
                            *sample =
                                S::from_word(palette[usize::from(number) & 255][color].into());
                        }
                    }
                }
                None => {
                    for (plane, &place) in picture.planes.iter_mut().zip(self.order.places()) {
                        let samples = &mut plane.samples[y * width..][..width];
                        pick(&room, self.channels, place, samples, S::from_word);
                    }
                }
            }
        }
        Ok(picture)
    }
}

/// Refuses an image if nearly all of it is missing. Damaged headers can ask for a huge one.
fn check_found(found: usize, needed: usize) -> Result<()> {
    match found <= needed / 20 {
        true => Err(Error::UnexpectedEnd),
        false => Ok(()),
    }
}

/// Takes one sample out of each pixel.
fn pick<T: Copy, S>(
    row: &[T],
    channels: usize,
    place: usize,
    samples: &mut [S],
    convert: impl Fn(T) -> S,
) {
    /// The same for a size that the compiler knows.
    fn known<T: Copy, S, const N: usize>(
        row: &[T],
        place: usize,
        samples: &mut [S],
        convert: impl Fn(T) -> S,
    ) {
        for (sample, pixel) in samples.iter_mut().zip(row.as_chunks::<N>().0) {
            *sample = convert(pixel[place]);
        }
    }
    match channels {
        1 => known::<T, S, 1>(row, place, samples, convert),
        2 => known::<T, S, 2>(row, place, samples, convert),
        3 => known::<T, S, 3>(row, place, samples, convert),
        _ => known::<T, S, 4>(row, place, samples, convert),
    }
}

/// Gives the numbers with this many bits, up to 16, that are in some bytes.
fn unpack(data: &[u8], bits: u8, mut give: impl FnMut(u16)) {
    let (mut buffer, mut count) = (0u32, 0);
    for &byte in data {
        buffer = buffer << 8 | u32::from(byte);
        count += 8;
        while count >= bits {
            count -= bits;
            give((buffer >> count) as u16 & u16::MAX >> (16 - bits));
        }
    }
}

/// Turns pixels with 16 bits into bytes for red, green and blue.
fn widen(pixels: impl Iterator<Item = u16>, sizes: [u32; 3]) -> Vec<u8> {
    let [_, green, blue] = sizes;
    let shifts = [green + blue, blue, 0];
    let color = |pixel: u16, index: usize| {
        let bits = sizes[index];
        let value = u32::from(pixel) >> shifts[index] & ((1 << bits) - 1);
        (value << (8 - bits) | value >> (2 * bits - 8)) as u8
    };
    pixels
        .flat_map(|pixel| [0, 1, 2].map(|index| color(pixel, index)))
        .collect()
}

impl<'a> Image<'a> {
    fn new(size: (usize, usize), rows: Rows<'a>) -> Image<'a> {
        let matrix = match rows.palette.is_none() && rows.order == Order::Gray {
            true => 2,
            false => 0,
        };
        Image {
            size,
            contents: Contents::Rows(rows),
            color: Color {
                matrix,
                full_range: Some(true),
                ..Color::default()
            },
            pixel_aspect: None,
            is_damaged: false,
        }
    }

    fn frame(self, timestamp: Option<i64>) -> Result<Frame> {
        check_size(self.size.0, self.size.1)?;
        let mut info = FrameInfo::new(self.size.0, self.size.1, timestamp);
        let samples = match self.contents {
            Contents::Yuv(picture) => Samples::Bytes(Arc::new(picture)),
            Contents::Rows(rows) => match rows.store {
                Store::Packed(depth @ 9..) | Store::Words { depth, .. } => {
                    info.bit_depth = depth;
                    Samples::Words(Arc::new(rows.picture(self.size)?))
                }
                Store::Packed(_) => Samples::Bytes(Arc::new(rows.picture(self.size)?)),
            },
        };
        info.is_key = true;
        info.is_damaged = self.is_damaged;
        info.color = self.color;
        info.pixel_aspect = self.pixel_aspect;
        let mut frame = Frame { samples, info };
        if matches!(frame.plane_count(), 2 | 4) {
            frame.info.alpha_depth = frame.info.bit_depth;
        }
        Ok(frame)
    }
}

/// Numbers in a header. The ones after the end are 0.
#[derive(Debug, Clone, Copy)]
struct Numbers<'a> {
    data: &'a [u8],
    is_big: bool,
}

impl Numbers<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N] {
        let found = self.data.get(at..).and_then(|rest| rest.first_chunk());
        found.copied().unwrap_or([0; N])
    }

    fn short(&self, at: usize) -> u16 {
        match self.is_big {
            true => u16::from_be_bytes(self.bytes(at)),
            false => u16::from_le_bytes(self.bytes(at)),
        }
    }

    fn long(&self, at: usize) -> u32 {
        match self.is_big {
            true => u32::from_be_bytes(self.bytes(at)),
            false => u32::from_le_bytes(self.bytes(at)),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::random::raw;
    use crate::{Codec, Decoder, Error, Frame};

    fn decode(codec: Codec, data: &[u8]) -> Result<Frame, Error> {
        let mut decoder = Decoder::new(codec);
        decoder.decode(data, None)?;
        Ok(decoder.next_frame().unwrap())
    }

    /// FFmpeg gives up on some of these, which have runs across rows that cannot be seen.
    #[test]
    fn bitmap_with_runs() {
        let bitmap = |height: i32, bits: u8, runs: &[u8]| {
            let compression = if bits == 8 { 1 } else { 2 };
            let numbers = [
                0,
                0,
                62,
                40,
                3,
                height,
                i32::from(bits) << 16 | 1,
                compression,
            ];
            let mut file = b"BM".to_vec();
            file.extend(numbers.iter().flat_map(|n| n.to_le_bytes()));
            file.extend([0; 12]);
            file.extend([2, 0, 0, 0, 0, 0, 0, 0]);
            file.extend([1, 2, 3, 0, 4, 5, 6, 0]);
            file.extend(runs);
            file
        };
        // Three pixels, the next row, a step to the right, two pixels one after another.
        let runs = [3, 1, 0, 0, 0, 2, 1, 0, 1, 1, 0, 1];
        let frame = decode(Codec::Bmp, &bitmap(2, 8, &runs)).unwrap();
        assert!(!frame.is_damaged());
        let green = [2, 5, 2, 5, 5, 5];
        assert_eq!(raw(&frame)[..6], green);
        // The same from top to bottom.
        let frame = decode(Codec::Bmp, &bitmap(-2, 8, &runs)).unwrap();
        assert_eq!(raw(&frame)[..6], [5, 5, 5, 2, 5, 2]);
        // Numbers with four bits, which take turns.
        let frame = decode(
            Codec::Bmp,
            &bitmap(2, 4, &[3, 0x10, 0, 0, 0, 3, 1, 0, 0, 1]),
        )
        .unwrap();
        assert_eq!(raw(&frame)[..6], [2, 5, 2, 5, 2, 5]);
        // There is no third row.
        let frame = decode(Codec::Bmp, &bitmap(2, 8, &[0, 0, 0, 0, 1, 1])).unwrap();
        assert!(frame.is_damaged());
    }

    /// The rows that are there are shown, and the others are black.
    #[test]
    fn part_of_an_image() {
        let chunk = |name: &[u8; 4], contents: &[u8]| {
            let size = (contents.len() as u32).to_be_bytes();
            [&size, &name[..], contents, &[0; 4]].concat()
        };
        let png = |rows: &[u8]| {
            let size = rows.len() as u8;
            let packed = [&[0x78, 1, 1, size, 0, !size, 255], rows].concat();
            [
                &b"\x89PNG\r\n\x1a\n"[..],
                &chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 3, 8, 0, 0, 0, 0]),
                &chunk(b"gAMA", &[0, 1, 0x86, 0xa0]),
                &chunk(b"IDAT", &packed),
                &chunk(b"IEND", &[]),
            ]
            .concat()
        };
        let frame = decode(Codec::Png, &png(&[0, 1, 2, 2, 1, 1, 1, 7, 7])).unwrap();
        assert_eq!(raw(&frame), [1, 2, 2, 3, 7, 14]);
        assert_eq!(frame.color().transfer, 8);
        assert!(!frame.is_damaged());
        for rows in [&[0, 1, 2, 2, 1][..], &[0, 1, 2, 5, 1, 1, 1, 7, 7]] {
            let frame = decode(Codec::Png, &png(rows)).unwrap();
            assert!(frame.is_damaged());
            assert_eq!(raw(&frame)[..2], [1, 2]);
            assert_eq!(raw(&frame)[4..], [0, 0]);
        }
        assert!(decode(Codec::Png, &png(&[])).is_err());

        let mut targa = [0; 18];
        (targa[2], targa[12], targa[14], targa[16]) = (11, 2, 2, 8);
        let runs = [&targa[..], &[0x81, 9]].concat();
        let frame = decode(Codec::Targa, &runs).unwrap();
        assert_eq!(raw(&frame), [0, 0, 9, 9]);
        assert!(frame.is_damaged());
    }
}
