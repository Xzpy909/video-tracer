//! MSS2. Pixels have real colors, next to numbers that help to predict others. Rectangles with
//! something like a video are a part of their own, as I pictures of WMV3.

use super::super::{Bytes, Canvas, Pixels};
use super::coder::{Coder, Coder2};
use super::runs::{self, Part};
use super::{Models, Rectangle, Screen, Setup};
use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::{Plane, check_size};
use crate::vc1;

const MOST_VIDEOS: usize = 20;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    config: Option<Vec<u8>>,
    pub(super) video: Option<Video>,
}

#[cfg_attr(test, derive(Clone))]
pub(super) struct Video {
    free: usize,
    split: i32,
    /// Where the last packet with such a number was split.
    pub last_split: usize,
    pub screen: Screen,
    /// The numbers and colors of the picture before the last one that had a vector.
    spare: (Vec<u8>, Vec<u32>),
    pub models: [Models; 2],
    /// What the last picture had, if there was one.
    kind: Option<Pixels>,
    /// Whether all models were read without an error since the last key frame.
    is_ready: bool,
}

/// The parts of the picture with videos.
#[derive(Default)]
pub(super) struct Videos {
    /// The second value tells whether there is data for it. Otherwise it is gray.
    pub parts: Vec<(Rectangle, bool)>,
    /// Whether the video is the whole picture.
    pub is_all: bool,
    /// Videos are only where the pixels have this number.
    pub mask: Option<u8>,
}

impl Videos {
    pub fn read(coder: &mut impl Coder, (width, height): (usize, usize)) -> Result<Videos> {
        let mut videos = Videos {
            is_all: !coder.bit(),
            ..Videos::default()
        };
        let mut first = 0;
        while coder.bit() {
            if videos.parts.len() == MOST_VIDEOS || videos.is_all {
                return Err(Error::Invalid("the parts with videos"));
            }
            let x = first + coder.number(width - first);
            let y = coder.number(height);
            let part = Rectangle {
                x,
                y,
                width: coder.number(width - x) + 1,
                height: coder.number(height - y) + 1,
            };
            videos.parts.push((part, false));
            first = x;
        }
        if videos.is_all {
            let all = Rectangle {
                x: 0,
                y: 0,
                width,
                height,
            };
            videos.parts.push((all, false));
        }
        for (index, part) in videos.parts.iter_mut().enumerate() {
            if !videos.is_all && coder.bit() {
                return Err(Error::Unsupported("parts of parts with videos"));
            }
            if index == 0 && coder.bit() {
                videos.mask = Some(coder.number(256) as u8);
            }
            part.1 = coder.number(2) == 1;
        }
        Ok(videos)
    }

    /// The parts of the picture that have models of their own. `split` tells where there are two.
    pub fn parts_to_draw(
        &self,
        (width, height): (usize, usize),
        split: Option<&mut usize>,
    ) -> Result<Vec<Rectangle>> {
        let all = self.rest((width, height))?;
        let (top, bottom) = (all.y, all.y + all.height);
        let split = match split {
            Some(split) if all.height >= 10 => split,
            _ => return Ok(vec![all]),
        };
        if all.height < height {
            *split = top + *split * all.height / height;
        }
        *split = (*split).clamp(top + 1, bottom - 1);
        let part = |y: usize, end: usize| Rectangle {
            x: 0,
            y,
            width,
            height: end - y,
        };
        Ok(vec![part(top, *split), part(*split, bottom)])
    }

    /// The part of the picture that has to be drawn, as videos cover the others.
    fn rest(&self, (width, height): (usize, usize)) -> Result<Rectangle> {
        // The start and the end in both directions.
        let mut rest = [(0, width), (0, height)];
        let parts = self.parts.iter().filter(|_| self.mask.is_none());
        for (part, _) in parts {
            let part = [
                (part.x, part.x + part.width),
                (part.y, part.y + part.height),
            ];
            for (own, other) in [(0, 1), (1, 0)] {
                if part[other].0 > rest[other].0 || part[other].1 < rest[other].1 {
                    continue;
                }
                let (start, end) = part[own];
                let rest = &mut rest[own];
                if start <= rest.0 && end >= rest.0 {
                    rest.0 = end.min(rest.1);
                }
                if end >= rest.1 {
                    rest.1 = rest.1.min(start.max(rest.0));
                }
            }
        }
        let [(x, end_x), (y, end_y)] = rest;
        match x < width && y < height {
            true => Ok(Rectangle {
                x,
                y,
                width: end_x - x,
                height: end_y - y,
            }),
            false => Err(Error::Invalid("videos cover everything")),
        }
    }
}

/// Makes a plane with half of the size larger.
fn enlarge(plane: &mut Plane<u8>, width: usize, height: usize) {
    let (width, height) = (width.next_multiple_of(2), height.next_multiple_of(2));
    let stride = plane.width;
    // For each place the nearer sample and the other one. There is none outside.
    let near = |at: usize, size: usize| {
        let other = match at % 2 {
            0 => (at / 2).saturating_sub(1),
            _ => (at / 2 + 1).min(size / 2 - 1),
        };
        (at / 2, other)
    };
    let mix = |near: u8, other: u8, rounding: u32| {
        ((3 * u32::from(near) + u32::from(other) + rounding) >> 2) as u8
    };
    let half = width / 2;
    let mut tall = vec![0; half * height];
    for (y, row) in tall.chunks_exact_mut(half).enumerate() {
        let (first, second) = near(y, height);
        let [first, second] = [first, second].map(|y| &plane.samples[y * stride..][..half]);
        for (sample, (&near, &other)) in row.iter_mut().zip(first.iter().zip(second)) {
            *sample = mix(near, other, 2);
        }
    }
    let samples = tall.chunks_exact(half).flat_map(|row| {
        (0..width).map(move |x| {
            let (first, second) = near(x, width);
            mix(row[first], row[second], 1)
        })
    });
    *plane = Plane {
        width,
        height,
        samples: samples.collect(),
    };
}

impl Screen {
    /// Draws a video into its part of the picture, or gray without one.
    fn draw_video(&mut self, data: Option<&[u8]>, part: Rectangle, mask: Option<u8>) -> Result<()> {
        let Rectangle { width, height, .. } = part;
        let video = match data {
            Some(data) => {
                let (mut picture, is_small) = vc1::decode_for_screen(data, width, height)?;
                if is_small {
                    let [y, u, v] = &mut picture.planes[..] else {
                        unreachable!()
                    };
                    enlarge(y, width, height);
                    enlarge(u, width.div_ceil(2), height.div_ceil(2));
                    enlarge(v, width.div_ceil(2), height.div_ceil(2));
                }
                Some(picture)
            }
            None => None,
        };
        let colors = self.colors.as_mut().ok_or(Error::Missing("the colors"))?;
        for y in 0..height {
            let start = (part.y + y) * self.size.0 + part.x;
            let colors = &mut colors[start..][..width];
            let numbers = &self.numbers[start..][..width];
            let rows = video.as_ref().map(|video| {
                let row = |plane: usize, y: usize| {
                    let plane = &video.planes[plane];
                    &plane.samples[y * plane.width..][..plane.width]
                };
                [row(0, y), row(1, y / 2), row(2, y / 2)]
            });
            for (x, (color, &number)) in colors.iter_mut().zip(numbers).enumerate() {
                if mask.is_some_and(|mask| mask != number) {
                    continue;
                }
                *color = rows.map_or(0x80_8080, |[y, u, v]| {
                    let y = i32::from(y[x]);
                    let u = i32::from(u[x / 2]) - 128;
                    let v = i32::from(v[x / 2]) - 128;
                    let red = y + ((91881 * v + 32768) >> 16);
                    let green = y + ((-22554 * u - 46802 * v + 32768) >> 16);
                    let blue = y + ((116130 * u + 32768) >> 16);
                    let bytes = [0, red, green, blue].map(|sample| sample.clamp(0, 255) as u8);
                    u32::from_be_bytes(bytes)
                });
            }
        }
        Ok(())
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.video = None;
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        Setup::new(config, self.size, true)?;
        self.config = Some(config.to_vec());
        self.video = None;
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let config = self.config.as_ref();
        let config = config.ok_or(Error::Missing("the configuration"))?;
        let video = match &mut self.video {
            Some(video) => video,
            video => {
                let setup = Setup::new(config, self.size, true)?;
                check_size(setup.size.0, setup.size.1)?;
                let count = setup.size.0 * setup.size.1;
                let models = Models::new(setup.colors, true);
                video.insert(Video {
                    free: setup.free,
                    split: setup.split,
                    last_split: 0,
                    screen: Screen::new(setup.size, setup.palette, true),
                    spare: (vec![0; count], vec![0; count]),
                    models: [models.clone(), models],
                    kind: None,
                    is_ready: false,
                })
            }
        };
        let (is_key, result) = video.read(data);
        let Some(kind) = video.kind else {
            return result;
        };
        let (width, height) = video.screen.size;
        let mut canvas = Canvas::new(width, height);
        let colors = video.screen.colors.as_deref().unwrap_or_default();
        for (colors, y) in colors.chunks_exact(width).zip((0..height).rev()) {
            canvas.row(y).copy_from_slice(colors);
        }
        let flags = (is_key, result.is_err());
        canvas.show(
            (width, height),
            kind,
            &[[0; 3]; 256],
            timestamp,
            flags,
            output,
        )?;
        result
    }

    fn reset(&mut self) {
        self.video = None;
    }
}

impl Video {
    /// Reads a picture. Also returns whether it is a key frame.
    fn read(&mut self, data: &[u8]) -> (bool, Result<()>) {
        let is_key = data[0] & 0x80 != 0;
        (is_key, self.read_picture(data, is_key))
    }

    /// Prepares for a picture with this vector.
    pub fn start(&mut self, vector: (i32, i32), has_runs: bool) {
        let screen = &mut self.screen;
        screen.vector = vector;
        // Blocks that come from a part that is drawn earlier need the picture before.
        if vector.0 < 0 || vector.1 < 0 {
            let colors = screen.colors.get_or_insert_default();
            let new = match has_runs {
                true => (screen.numbers.clone(), colors.clone()),
                false => std::mem::take(&mut self.spare),
            };
            screen.last = Some((
                std::mem::replace(&mut screen.numbers, new.0),
                std::mem::replace(colors, new.1),
            ));
        }
    }

    fn read_picture(&mut self, data: &[u8], is_key: bool) -> Result<()> {
        let (width, height) = self.screen.size;
        let mut bits = BitReader::new(data);
        bits.skip(if is_key { 8 } else { 1 });
        let has_videos = bits.flag();
        let has_vector = !is_key && bits.flag();
        let has_runs = bits.flag();
        let has_15_bits = has_runs && bits.flag();
        if self.split > 0 {
            self.last_split = self.split as usize;
        } else if self.split == 0 {
            self.last_split = height;
        } else if bits.flag() {
            self.last_split = match bits.flag() {
                true => {
                    let size = if bits.flag() { 16 } else { 12 };
                    bits.take(size) as usize
                }
                false => (bits.take(8) << 4) as usize,
            };
        } else if is_key {
            self.last_split = height / 2;
        }
        let split = self.last_split;
        let is_split = self.split != 0;
        if is_split && (split < usize::from(!has_15_bits) || split >= height) {
            return Err(Error::Invalid("where the picture is split"));
        }
        bits.align();
        bits.check()?;
        let mut data = data.get(bits.position() / 8..).unwrap_or_default();
        if data.is_empty() {
            return Err(Error::UnexpectedEnd);
        }
        if has_15_bits && (has_videos || has_vector || is_split && split > 0) {
            return Err(Error::Invalid("how the picture is stored"));
        }
        let kind = match has_15_bits {
            true => Pixels::Bits15,
            false => Pixels::Rgb,
        };
        if !is_key && self.kind != Some(kind) {
            return Err(Error::Missing("a key frame"));
        }
        let mut videos = Videos::default();
        if has_videos {
            let mut coder = Coder2::new(data);
            videos = Videos::read(&mut coder, (width, height))?;
            data = coder.rest()?;
        }

        let mut vector = (0, 0);
        let mut bytes = Bytes(data);
        if is_key && !has_15_bits {
            if self.free > 0 {
                let count = usize::from(bytes.byte()?);
                if count > self.free {
                    return Err(Error::Invalid("the number of colors"));
                }
                let colors = bytes.take(3 * count)?.as_chunks::<3>().0;
                let palette = &mut self.screen.palette[256 - self.free..];
                for (color, &[red, green, blue]) in palette.iter_mut().zip(colors) {
                    *color = u32::from_be_bytes([0, red, green, blue]);
                }
            }
        } else if has_vector {
            let [x, y] = [bytes.word()?, bytes.word()?].map(i32::from);
            vector = (x - width as i32, y - height as i32);
        }
        data = bytes.0;
        if data.is_empty() {
            return Err(Error::UnexpectedEnd);
        }

        self.kind = Some(kind);
        if is_key {
            self.is_ready = !has_15_bits;
            self.models.iter_mut().for_each(Models::reset);
        }
        if has_15_bits {
            let colors = self.screen.colors.get_or_insert_default();
            return runs::read_15_bits(data, colors, (width, height), is_key);
        }
        self.start(vector, has_runs);
        let screen = &mut self.screen;
        let result = match has_runs {
            true => {
                let mut bits = BitReader::new(data);
                let result = read_runs(&mut bits, screen, is_key, is_split.then_some(split));
                result.map(|()| data.get(bits.position() / 8..).unwrap_or_default())
            }
            false if videos.is_all && videos.mask.is_none() => {
                screen.numbers.fill(0);
                Ok(data)
            }
            false if !self.is_ready => Err(Error::Missing("a key frame")),
            false => {
                let split = is_split.then_some(&mut self.last_split);
                let parts = videos.parts_to_draw(screen.size, split)?;
                let result = read_models(data, screen, &mut self.models, parts, is_key);
                self.is_ready = result.is_ok();
                result
            }
        };
        if let Some(last) = screen.last.take() {
            self.spare = last;
        }
        data = result?;

        for &(part, has_data) in &videos.parts {
            let mut own = None;
            if has_data {
                let size = data.first_chunk().ok_or(Error::UnexpectedEnd)?;
                let size = u32::from_le_bytes(*size) as usize;
                if size == 0 {
                    return Err(Error::Invalid("the size of a video"));
                }
                // The last byte of the size is the first one of the video.
                own = Some(&data[3..]);
                data = data.get(size.saturating_add(3)..).unwrap_or_default();
            }
            screen.draw_video(own, part, videos.mask)?;
        }
        Ok(())
    }
}

fn read_runs(
    bits: &mut BitReader,
    screen: &mut Screen,
    is_key: bool,
    split: Option<usize>,
) -> Result<()> {
    let (width, height) = screen.size;
    let split = split.unwrap_or(height);
    for rows in [0..split, split..height] {
        if rows.is_empty() {
            continue;
        }
        let part = Part {
            start: rows.start * width,
            width,
            height: rows.len(),
            has_above: rows.start > 0,
        };
        runs::read_coded(bits, screen, is_key.then_some(part))?;
        bits.align();
    }
    Ok(())
}

/// Reads the pixels that no video covers, and returns what follows.
fn read_models<'a>(
    data: &'a [u8],
    screen: &mut Screen,
    models: &mut [Models; 2],
    parts: Vec<Rectangle>,
    is_key: bool,
) -> Result<&'a [u8]> {
    let mut rest = data;
    for (part, models) in parts.into_iter().zip(models) {
        if rest.is_empty() {
            return Err(Error::UnexpectedEnd);
        }
        let mut coder = Coder2::new(rest);
        screen.read(&mut coder, models, part, is_key)?;
        rest = coder.rest()?;
    }
    Ok(rest)
}
