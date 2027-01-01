//! JPEG 2000 (ITU-T T.800) and its faster blocks (HTJ2K, ITU-T T.814). Pictures become smaller and
//! smaller ones with the details that these lack, and the details are stored bit by bit.

mod block;
mod fast;
mod fast_tables;
mod file;
#[cfg(test)]
mod random;
mod tile;
mod wavelet;

use std::sync::Arc;

use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, Frame, FrameInfo, Samples as FrameSamples};
use crate::output::Output;
use crate::picture::{ChromaFormat, Picture, Sample, check_size};

use block::Style;
use file::Hints;
use tile::{Area, Coding, Component, Layout, Order, Quantization, Samples, Stream};

/// Takes numbers from a segment.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (part, rest) = (self.0.split_at_checked(count)).ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(part)
    }

    /// A number with the most significant byte first.
    fn number(&mut self, bytes: usize) -> Result<u32> {
        let bytes = self.take(bytes)?;
        Ok(bytes
            .iter()
            .fold(0, |all, &byte| all << 8 | u32::from(byte)))
    }

    fn byte(&mut self) -> Result<u32> {
        self.number(1)
    }
}

/// What the header says about a component.
struct Channel {
    bits: u32,
    /// How many columns and rows of the picture a sample stands for.
    scale: (u32, u32),
}

/// The size of the picture and its parts.
struct Header {
    profile: u32,
    area: Area,
    /// The first tile, which can start to the left of the picture and above it.
    tile: Area,
    channels: Vec<Channel>,
}

impl Header {
    fn read(data: &[u8]) -> Result<Header> {
        let mut data = Reader(data);
        let profile = data.number(2)?;
        let mut sides = [0; 8];
        for side in &mut sides {
            *side = data.number(4)?;
        }
        let [x1, y1, x0, y0, width, height, left, top] = sides;
        let count = data.number(2)?;
        if x1 > i32::MAX as u32 || y1 > i32::MAX as u32 || x0 >= x1 || y0 >= y1 {
            return Err(Error::Invalid("the size of the picture"));
        }
        let tile = Area {
            x0: left,
            y0: top,
            x1: left.saturating_add(width),
            y1: top.saturating_add(height),
        };
        if left > x0 || top > y0 || tile.x1 <= x0 || tile.y1 <= y0 {
            return Err(Error::Invalid("the size of the tiles"));
        }
        if !(1..=4).contains(&count) {
            return Err(Error::Unsupported("JPEG 2000 with more than 4 components"));
        }
        let mut channels = Vec::new();
        for _ in 0..count {
            // Whether samples are signed makes no difference to what is shown.
            let bits = (data.byte()? & 0x7f) + 1;
            let scale = (data.byte()?, data.byte()?);
            if scale.0 == 0 || scale.1 == 0 {
                return Err(Error::Invalid("the size of a component"));
            }
            if bits > 16 {
                return Err(Error::Unsupported("JPEG 2000 with more than 16 bits"));
            }
            channels.push(Channel { bits, scale });
        }
        Ok(Header {
            profile,
            area: Area { x0, y0, x1, y1 },
            tile,
            channels,
        })
    }

    fn columns(&self) -> u32 {
        let width = self.tile.x1 - self.tile.x0;
        (self.area.x1 - self.tile.x0).div_ceil(width)
    }

    /// Where a tile is, if there is one with this number.
    fn tile(&self, number: u32) -> Option<Area> {
        let (x, y) = (number % self.columns(), number / self.columns());
        let side = |start: u32, end: u32, index: u32| {
            let side = u64::from(start) + u64::from(end - start) * u64::from(index);
            side.min(u32::MAX.into()) as u32
        };
        let Area { x0, y0, x1, y1 } = self.tile;
        let area = Area {
            x0: side(x0, x1, x),
            y0: side(y0, y1, y),
            x1: side(x0, x1, x + 1),
            y1: side(y0, y1, y + 1),
        };
        (area.y0 < self.area.y1).then(|| area.and(self.area))
    }

    /// The samples of a component in the whole picture.
    fn component(&self, number: usize) -> Area {
        let (x, y) = self.channels[number].scale;
        self.area
            .map(|side| side.div_ceil(x), |side| side.div_ceil(y))
    }
}

/// Something that the header says for all components, or for one of them.
#[derive(Clone, Default)]
struct Setting<T> {
    value: Option<T>,
    /// It is not for all components, and so others do not replace it.
    is_own: bool,
}

/// How tiles are stored.
#[derive(Clone, Default)]
struct Settings {
    /// The order of the packets if there are no `orders`.
    order: u8,
    layers: u32,
    /// The first three components are differences.
    has_differences: bool,
    codings: Vec<Setting<Coding>>,
    quantizations: Vec<Setting<Quantization>>,
    shifts: Vec<u32>,
    orders: Vec<Order>,
    /// `orders` are from the header of the picture, and not from that of the tile.
    has_old_orders: bool,
}

impl Settings {
    fn new(count: usize) -> Settings {
        Settings {
            codings: vec![Setting::default(); count],
            quantizations: vec![Setting::default(); count],
            shifts: vec![0; count],
            ..Settings::default()
        }
    }

    /// The same for a tile, which can change everything.
    fn for_tile(&self) -> Settings {
        let mut settings = self.clone();
        (settings.codings.iter_mut()).for_each(|setting| setting.is_own = false);
        (settings.quantizations.iter_mut()).for_each(|setting| setting.is_own = false);
        settings.has_old_orders = true;
        settings
    }

    fn set<T: Clone>(all: &mut [Setting<T>], component: Option<usize>, value: T) -> Result<()> {
        if let Some(component) = component {
            let setting = all.get_mut(component);
            *setting.ok_or(Error::Invalid("the number of a component"))? = Setting {
                value: Some(value),
                is_own: true,
            };
        } else {
            for setting in all.iter_mut().filter(|setting| !setting.is_own) {
                setting.value = Some(value.clone());
            }
        }
        Ok(())
    }

    /// Reads a segment, and ignores those that are not needed.
    fn read(&mut self, marker: u8, data: &[u8]) -> Result<()> {
        let mut data = Reader(data);
        match marker {
            // COD
            0x52 => {
                let flags = data.byte()?;
                self.order = data.byte()? as u8;
                self.layers = data.number(2)?;
                self.has_differences = data.byte()? != 0;
                if self.order > 4 {
                    return Err(Error::Invalid("the order of the packets"));
                }
                Settings::set(&mut self.codings, None, read_coding(&mut data, flags)?)
            }
            // COC
            0x53 => {
                let component = data.byte()? as usize;
                let flags = data.byte()?;
                let coding = read_coding(&mut data, flags)?;
                Settings::set(&mut self.codings, Some(component), coding)
            }
            // QCD and QCC
            0x5c | 0x5d => {
                let component = match marker {
                    0x5c => None,
                    _ => Some(data.byte()? as usize),
                };
                let value = read_quantization(&mut data)?;
                Settings::set(&mut self.quantizations, component, value)
            }
            // RGN
            0x5e => {
                let component = data.byte()? as usize;
                let (kind, shift) = (data.byte()?, data.byte()?);
                let own = self.shifts.get_mut(component);
                if kind != 0 || shift > 30 {
                    return Err(Error::Unsupported("such an important part"));
                }
                *own.ok_or(Error::Invalid("the number of a component"))? = shift;
                Ok(())
            }
            // POC
            0x5f => {
                if std::mem::take(&mut self.has_old_orders) {
                    self.orders.clear();
                }
                while !data.0.is_empty() {
                    let (first_level, first_component) = (data.byte()?, data.byte()? as usize);
                    let (layers, last_level) = (data.number(2)?, data.byte()?);
                    let last_component = match data.byte()? as usize {
                        0 => 256,
                        last => last,
                    };
                    let kind = data.byte()? as u8;
                    if kind > 4 || self.orders.len() == 64 {
                        return Err(Error::Invalid("the order of the packets"));
                    }
                    self.orders.push(Order {
                        kind,
                        first_level,
                        last_level,
                        first_component,
                        last_component,
                        layers,
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The order of all packets.
    fn orders(&self) -> Vec<Order> {
        if self.orders.is_empty() {
            return vec![Order {
                kind: self.order,
                first_level: 0,
                last_level: u32::MAX,
                first_component: 0,
                last_component: usize::MAX,
                layers: self.layers,
            }];
        }
        let orders = self.orders.iter().map(|order| Order {
            layers: order.layers.min(self.layers),
            ..*order
        });
        orders.collect()
    }
}

fn read_coding(data: &mut Reader, flags: u32) -> Result<Coding> {
    let steps = data.byte()?;
    let block = ((data.byte()? & 15) + 2, (data.byte()? & 15) + 2);
    let style = Style(data.byte()? as u8);
    let wavelet = data.byte()?;
    if steps > 32 || block.0 > 10 || block.1 > 10 || block.0 + block.1 > 12 || wavelet > 1 {
        return Err(Error::Invalid("how a component is stored"));
    }
    let mut precincts = vec![(15, 15); steps as usize + 1];
    if flags & 1 != 0 {
        for (number, precinct) in precincts.iter_mut().enumerate() {
            let size = data.byte()?;
            *precinct = (size & 15, size >> 4);
            if number > 0 && (precinct.0 == 0 || precinct.1 == 0) {
                return Err(Error::Invalid("the size of precincts"));
            }
        }
    }
    Ok(Coding {
        steps,
        block,
        precincts,
        style,
        is_whole: wavelet == 1,
    })
}

fn read_quantization(data: &mut Reader) -> Result<Quantization> {
    let kind = data.byte()?;
    let mut bands = Vec::new();
    match kind & 31 {
        0 => bands.extend(data.0.iter().map(|&byte| (u32::from(byte) >> 3, 0))),
        1 => {
            // All others follow from the first.
            let value = data.number(2)?;
            let (exponent, part) = (value >> 11, value & 0x7ff);
            let others = (0..96).map(|band| (exponent.saturating_sub(band / 3), part));
            bands.push((exponent, part));
            bands.extend(others);
        }
        2 => {
            while !data.0.is_empty() {
                let value = data.number(2)?;
                bands.push((value >> 11, value & 0x7ff));
            }
        }
        _ => return Err(Error::Invalid("the steps of the bands")),
    }
    Ok(Quantization {
        guard: kind >> 5,
        bands,
        has_steps: kind & 31 != 0,
    })
}

/// The data of a tile, which can come in several parts.
struct Tile {
    settings: Settings,
    data: Vec<u8>,
    headers: Option<Vec<u8>>,
}

/// A picture while it is read.
struct Image {
    header: Header,
    settings: Settings,
    /// The headers of the packets, if they are all in the header of the picture.
    headers: Option<Vec<u8>>,
    /// How much of `headers` was used.
    used: usize,
    tiles: Vec<Option<Tile>>,
}

/// Takes the next marker, and the segment behind it if it has one.
fn next_segment<'a>(data: &mut Reader<'a>) -> Result<(u8, &'a [u8])> {
    let [0xff, marker] = *data.take(2)? else {
        return Err(Error::Invalid("there is no marker"));
    };
    if matches!(marker, 0x30..=0x3f | 0x93 | 0xd9) {
        return Ok((marker, &[]));
    }
    let size = data.number(2)?;
    let size = (size as usize).checked_sub(2);
    Ok((marker, data.take(size.ok_or(Error::UnexpectedEnd)?)?))
}

impl Image {
    /// Reads the header of the picture after the first marker.
    fn read(data: &mut Reader) -> Result<Image> {
        let (0x51, segment) = next_segment(data)? else {
            return Err(Error::Invalid("the size does not come first"));
        };
        let header = Header::read(segment)?;
        let mut image = Image {
            settings: Settings::new(header.channels.len()),
            header,
            headers: None,
            used: 0,
            tiles: Vec::new(),
        };
        loop {
            let start = data.0;
            let (marker, segment) = next_segment(data)?;
            match marker {
                0x90 | 0xd9 => {
                    data.0 = start;
                    return Ok(image);
                }
                // PPM
                0x60 => {
                    let part = segment.get(1..).ok_or(Error::UnexpectedEnd)?;
                    let headers = image.headers.get_or_insert_default();
                    headers.extend_from_slice(part);
                }
                _ => image.settings.read(marker, segment)?,
            }
        }
    }

    /// Reads the parts of tiles up to the end of the picture.
    fn read_tiles(&mut self, data: &mut Reader) -> Result<()> {
        loop {
            let start = data.0;
            let (marker, segment) = next_segment(data)?;
            match marker {
                0xd9 => return Ok(()),
                0x90 => {
                    let mut segment = Reader(segment);
                    let number = segment.number(2)?;
                    let size = match segment.number(4)? as usize {
                        // The last one can go up to the end.
                        0 => start.len() - if start.ends_with(&[0xff, 0xd9]) { 2 } else { 0 },
                        size => size,
                    };
                    let part = start.get(..size).unwrap_or(start);
                    data.0 = &start[part.len()..];
                    let mut part = Reader(part);
                    next_segment(&mut part)?;
                    self.read_part(number, &mut part)?;
                    if size > start.len() {
                        return Err(Error::UnexpectedEnd);
                    }
                }
                _ => {}
            }
        }
    }

    /// Reads a part of a tile.
    fn read_part(&mut self, number: u32, data: &mut Reader) -> Result<()> {
        if self.header.tile(number).is_none() {
            return Err(Error::Invalid("the number of a tile"));
        }
        let number = number as usize;
        if self.tiles.len() <= number {
            self.tiles.resize_with(number + 1, || None);
        }
        let tile = self.tiles[number].get_or_insert_with(|| Tile {
            settings: self.settings.for_tile(),
            data: Vec::new(),
            headers: None,
        });
        loop {
            let (marker, segment) = next_segment(data)?;
            match marker {
                0x93 => break,
                // PPT
                0x61 => {
                    let part = segment.get(1..).ok_or(Error::UnexpectedEnd)?;
                    let headers = tile.headers.get_or_insert_default();
                    headers.extend_from_slice(part);
                }
                _ => tile.settings.read(marker, segment)?,
            }
        }
        tile.data.extend_from_slice(data.0);
        if let Some(headers) = &self.headers {
            let mut rest = Reader(&headers[self.used..]);
            let size = rest.number(4)? as usize;
            let part = rest.take(size)?;
            self.used += 4 + size;
            tile.headers.get_or_insert_default().extend_from_slice(part);
        }
        Ok(())
    }

    /// Decodes all tiles into the samples of each component.
    fn decode(&self, threads: usize, planes: &mut [Vec<u16>]) -> Result<()> {
        let mut result = Ok(());
        let count = (0..).take_while(|&number| self.header.tile(number).is_some());
        if count.count() > self.tiles.iter().flatten().count() {
            result = Err(Error::Invalid("a part of the picture is missing"));
        }
        for (number, tile) in self.tiles.iter().enumerate() {
            if let Some(tile) = tile {
                result = result.and(self.decode_tile(number as u32, tile, threads, planes));
            }
        }
        result
    }

    fn decode_tile(
        &self,
        number: u32,
        tile: &Tile,
        threads: usize,
        planes: &mut [Vec<u16>],
    ) -> Result<()> {
        let Some(area) = self.header.tile(number) else {
            return Ok(());
        };
        // A packet has at least a byte, but the last ones can be missing.
        let mut room = tile.data.len() + tile.headers.as_ref().map_or(0, Vec::len) + 4096;
        let mut components = Vec::new();
        let settings = &tile.settings;
        for (number, channel) in self.header.channels.iter().enumerate() {
            let coding = settings.codings[number].value.as_ref();
            let quantization = settings.quantizations[number].value.as_ref();
            let layout = Layout {
                tile: area,
                scale: channel.scale,
                bits: channel.bits,
                coding: coding.ok_or(Error::Missing("how the picture is stored"))?,
                quantization: quantization.ok_or(Error::Missing("the steps of the bands"))?,
                shift: settings.shifts[number],
            };
            components.push(Component::new(&layout, &mut room)?);
        }
        let mut stream = Stream {
            data: &tile.data,
            headers: tile.headers.as_deref(),
        };
        let orders = settings.orders();
        let mut result = tile::read_packets(&mut components, area, &orders, &mut stream);
        let (mut samples, is_fine) = tile::decode(&components, threads);
        if !is_fine {
            result = result.and(Err(Error::Invalid("a block")));
        }
        if settings.has_differences {
            result = result.and(add_differences(&mut samples));
        }
        for (number, samples) in samples.into_iter().enumerate() {
            let bits = self.header.channels[number].bits;
            let (middle, most) = (1 << (bits - 1), (1 << bits) - 1);
            let value = |sample: i32| sample.saturating_add(middle).clamp(0, most) as u16;
            let whole = self.header.component(number);
            let own = components[number].area;
            let (x, y) = ((own.x0 - whole.x0) as usize, (own.y0 - whole.y0) as usize);
            let rows = planes[number].chunks_exact_mut(whole.width()).skip(y);
            let rows = rows.map(|row| &mut row[x..]);
            let width = own.width();
            if width == 0 {
                continue;
            }
            match samples {
                Samples::Whole(samples) => {
                    for (row, samples) in rows.zip(samples.chunks_exact(width)) {
                        let pairs = row.iter_mut().zip(samples);
                        pairs.for_each(|(to, &sample)| *to = value(sample));
                    }
                }
                Samples::Real(samples) => {
                    for (row, samples) in rows.zip(samples.chunks_exact(width)) {
                        let pairs = row.iter_mut().zip(samples);
                        pairs.for_each(|(to, sample)| *to = value(sample.round_ties_even() as i32));
                    }
                }
            }
        }
        result
    }
}

/// Turns brightness and two differences back into red, green and blue.
fn add_differences(samples: &mut [Samples]) -> Result<()> {
    const ERROR: Error = Error::Invalid("the differences of the colors");
    let [first, second, third, ..] = samples else {
        return Err(ERROR);
    };
    match (first, second, third) {
        (Samples::Whole(a), Samples::Whole(b), Samples::Whole(c))
            if a.len() == b.len() && a.len() == c.len() =>
        {
            for ((a, b), c) in a.iter_mut().zip(b).zip(c) {
                let green = a.wrapping_sub(b.wrapping_add(*c) >> 2);
                [*a, *b, *c] = [c.wrapping_add(green), green, b.wrapping_add(green)];
            }
        }
        (Samples::Real(a), Samples::Real(b), Samples::Real(c))
            if a.len() == b.len() && a.len() == c.len() =>
        {
            for ((a, b), c) in a.iter_mut().zip(b).zip(c) {
                let green = *a - 0.34413 * *b - 0.71414 * *c;
                [*a, *b, *c] = [*a + 1.402 * *c, green, *a + 1.772 * *b];
            }
        }
        _ => return Err(ERROR),
    }
    Ok(())
}

/// What the components are.
struct Kind {
    /// Which component each plane of a frame has.
    order: Vec<usize>,
    chroma: ChromaFormat,
    has_alpha: bool,
    color: Color,
}

impl Kind {
    fn new(header: &Header, hints: &Hints) -> Result<Kind> {
        let count = header.channels.len();
        let has_alpha = count.is_multiple_of(2);
        let first = header.channels[0].scale;
        let mut order = hints.order(count)?;
        let shifts = |number: usize| {
            let (x, y) = header.channels[number].scale;
            let shift = |own: u32, first: u32| match (own % first, own / first) {
                (0, ratio) if ratio.is_power_of_two() => Some(ratio.ilog2() as usize),
                _ => None,
            };
            shift(x, first.0).zip(shift(y, first.1))
        };
        const ERROR: Error = Error::Unsupported("such sizes of the components");
        let mut chroma = ChromaFormat::Gray;
        if count > 2 {
            let (x, y) = shifts(order[1]).ok_or(ERROR)?;
            if shifts(order[2]) != Some((x, y)) {
                return Err(ERROR);
            }
            chroma = ChromaFormat::from_shifts(x, y).ok_or(ERROR)?;
        }
        if shifts(order[0]) != Some((0, 0)) || has_alpha && shifts(order[count - 1]) != Some((0, 0))
        {
            return Err(ERROR);
        }
        // Everything else has red, green and blue, unless something says that it does not.
        let is_rgb = chroma == ChromaFormat::Yuv444 && hints.space != Some(18);
        let mut color = Color::default();
        if hints.space.is_some_and(|space| matches!(space, 16..=18)) {
            (color.primaries, color.transfer) = (1, 13);
            color.full_range = Some(true);
            color.matrix = if hints.space == Some(18) { 5 } else { 2 };
        }
        if is_rgb {
            color.matrix = 0;
            color.full_range = Some(true);
            // The profiles for cinemas have X, Y and Z instead.
            if matches!(header.profile, 3 | 4) && count == 3 {
                (color.primaries, color.transfer) = (10, 17);
            }
            order[..3].rotate_left(1);
        }
        Ok(Kind {
            order,
            chroma,
            has_alpha,
            color,
        })
    }
}

/// Puts the planes of a frame together, all with the same number of bits.
fn picture<S: Sample>(
    header: &Header,
    kind: &Kind,
    planes: &[Vec<u16>],
    bits: u32,
) -> Result<Picture<S>> {
    let size = header.component(0);
    let mut picture = Picture::tight(
        size.width(),
        size.height(),
        kind.chroma,
        planes.len(),
        S::from_word(0),
    )?;
    for (plane, &number) in picture.planes.iter_mut().zip(&kind.order) {
        let (stride, height) = (
            header.component(number).width(),
            header.component(number).height(),
        );
        if stride == 0 || height == 0 {
            continue;
        }
        let shift = bits - header.channels[number].bits;
        // Small components can lack a column or row at the end.
        for (y, row) in plane.samples.chunks_exact_mut(plane.width).enumerate() {
            let from = &planes[number][y.min(height - 1) * stride..][..stride];
            let mut last = 0;
            for (x, sample) in row.iter_mut().enumerate() {
                last = from.get(x).map_or(last, |&value| value << shift);
                *sample = S::from_word(last);
            }
        }
    }
    Ok(picture)
}

/// The colors of a picture that has numbers.
fn colors(header: &Header, numbers: &[u16], palette: &[[u8; 3]]) -> Result<Picture<u8>> {
    let size = header.component(0);
    let (width, height) = (size.width(), size.height());
    let mut picture = Picture::tight(width, height, ChromaFormat::Yuv444, 3, 0)?;
    for (plane, place) in picture.planes.iter_mut().zip([1, 2, 0]) {
        for (sample, &number) in plane.samples.iter_mut().zip(numbers) {
            let color = palette.get(usize::from(number));
            *sample = color.map_or(0, |color| color[place]);
        }
    }
    Ok(picture)
}

/// Decodes a picture behind its first marker, and leaves what comes after it.
fn decode(
    data: &mut Reader,
    hints: &Hints,
    threads: usize,
    timestamp: Option<i64>,
) -> Result<(Frame, Result<()>)> {
    let mut image = Image::read(data)?;
    let header = &image.header;
    let size = header.component(0);
    check_size(size.width(), size.height())?;
    let kind = Kind::new(header, hints)?;
    let mut planes: Vec<Vec<u16>> = (0..header.channels.len())
        .map(|number| {
            let area = header.component(number);
            let gray = 1 << (header.channels[number].bits - 1);
            vec![gray; area.width() * area.height()]
        })
        .collect();
    let mut result = image.read_tiles(data);
    result = result.and(image.decode(threads, &mut planes));

    let header = &image.header;
    let bits = header.channels.iter().map(|channel| channel.bits);
    let bits = bits.max().unwrap_or(8).max(8);
    let mut info = FrameInfo::new(size.width(), size.height(), timestamp);
    info.color = kind.color;
    let samples = if let ([numbers], 8, Some(palette)) = (&planes[..], bits, &hints.palette) {
        info.color.matrix = 0;
        info.color.full_range = Some(true);
        FrameSamples::Bytes(Arc::new(colors(header, numbers, palette)?))
    } else if bits == 8 {
        FrameSamples::Bytes(Arc::new(picture(header, &kind, &planes, bits)?))
    } else {
        FrameSamples::Words(Arc::new(picture(header, &kind, &planes, bits)?))
    };
    info.bit_depth = bits as u8;
    info.alpha_depth = if kind.has_alpha { bits as u8 } else { 0 };
    info.pixel_aspect = hints.pixel_aspect;
    info.is_key = true;
    info.is_damaged = result.is_err();
    Ok((Frame { samples, info }, result))
}

pub(crate) struct Decoder {
    threads: usize,
    /// What the container says.
    hints: Hints,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            hints: Hints::default(),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.hints = Hints::default();
        self.hints.read_header(config);
        Ok(())
    }

    fn decode(
        &mut self,
        mut data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut hints = self.hints.clone();
        if data.starts_with(b"\0\0\0\x0cjP  \r\n\x87\n") {
            data = hints.read_file(data);
        }
        // There can be a picture for each field.
        let (mut result, mut has_any) = (Ok(()), false);
        let start = [0xff, 0x4f, 0xff, 0x51];
        while let Some(at) = data.windows(4).position(|bytes| bytes == start) {
            let mut rest = Reader(&data[at + 2..]);
            let timestamp = timestamp.filter(|_| !has_any);
            match decode(&mut rest, &hints, self.threads, timestamp) {
                Ok((frame, new)) => {
                    output.show(frame);
                    has_any = true;
                    result = result.and(new);
                    data = rest.0;
                }
                Err(error) => {
                    result = result.and(Err(error));
                    data = &data[at + 4..];
                }
            }
        }
        if !has_any && result.is_ok() {
            result = Err(Error::Invalid("there is no picture"));
        }
        result
    }

    fn reset(&mut self) {}
}
