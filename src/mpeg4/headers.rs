//! Everything above the macroblocks: the headers of video object layers (VOL) and
//! of video object planes (VOP), which are the pictures.

use std::sync::LazyLock;

use super::tables::*;
use super::warp::Warp;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::frame::Color;
use crate::picture::check_size;
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

/// The largest quantiser for samples of 8 bits.
const MOST_QUANT: u32 = 31;

/// Global motion compensation: the whole picture is moved, turned or zoomed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Sprite {
    /// Number of points that have a vector, up to 3.
    pub points: usize,
    /// Vectors are in steps of half a sample, a quarter and so on up to 3.
    pub accuracy: u32,
}

/// A `VideoObjectLayer` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Layer {
    /// `video_object_type_indication`
    pub object_type: u8,
    pub width: usize,
    pub height: usize,
    pub pixel_aspect: Option<(u32, u32)>,
    /// Whether there are no B pictures, if the stream says something about that.
    pub low_delay: Option<bool>,
    /// The number of units of time in a second.
    pub resolution: u32,
    /// 0 if it is not known.
    increment_bits: u32,
    pub is_interlaced: bool,
    pub sprite: Option<Sprite>,
    quant_bits: u32,
    /// For intra and other macroblocks, by rows. Without them, coefficients are
    /// quantised as in H.263.
    pub matrices: Option<[[u8; 64]; 2]>,
    pub has_quarter_pixels: bool,
    /// How many bits in the header of a picture tell how complex it is: for all
    /// pictures, more for P, and more for B.
    estimation_bits: [u32; 3],
    /// Whether pictures can consist of several packets.
    pub has_packets: bool,
    /// Whether the vectors in a packet come before the coefficients.
    pub is_partitioned: bool,
    pub has_reversible_codes: bool,
}

impl Layer {
    pub fn columns(&self) -> usize {
        self.width.div_ceil(16)
    }

    pub fn rows(&self) -> usize {
        self.height.div_ceil(16)
    }

    /// What to expect from a video that has no such header. This was so with the first
    /// versions of OpenDivX.
    pub fn without_header(width: usize, height: usize) -> Result<Layer> {
        check_size(width, height)?;
        Ok(Layer {
            object_type: 0,
            width,
            height,
            pixel_aspect: None,
            low_delay: None,
            resolution: 1 << 15,
            // The first picture shows how many there are.
            increment_bits: 0,
            is_interlaced: false,
            sprite: None,
            quant_bits: 5,
            matrices: None,
            has_quarter_pixels: false,
            estimation_bits: [0; 3],
            has_packets: false,
            is_partitioned: false,
            has_reversible_codes: false,
        })
    }

    pub fn parse(bits: &mut BitReader) -> Result<Layer> {
        bits.skip(1);
        let object_type = bits.take(8) as u8;
        if matches!(object_type, 14 | 15) {
            return Err(Error::Unsupported("the studio profile of MPEG-4"));
        }
        let mut version = 1;
        if bits.flag() {
            version = bits.take(4);
            bits.skip(3);
        }
        let pixel_aspect = match bits.take(4) {
            1 => Some((1, 1)),
            2 => Some((12, 11)),
            3 => Some((10, 11)),
            4 => Some((16, 11)),
            5 => Some((40, 33)),
            15 => Some((bits.take(8), bits.take(8))),
            _ => None,
        };
        let mut low_delay = None;
        if bits.flag() {
            if bits.take(2) != 1 {
                return Err(Error::Unsupported("MPEG-4 without 4:2:0"));
            }
            low_delay = Some(bits.flag());
            if bits.flag() {
                // Information about buffers.
                bits.skip(79);
            }
        }
        if bits.take(2) != 0 {
            return Err(Error::Unsupported("MPEG-4 objects with a shape"));
        }
        bits.skip(1);
        let resolution = bits.take(16);
        if resolution == 0 {
            return Err(Error::Invalid("a second has no time units"));
        }
        let increment_bits = (32 - (resolution - 1).leading_zeros()).max(1);
        bits.skip(1);
        if bits.flag() {
            bits.skip(increment_bits);
        }
        bits.skip(1);
        let width = bits.take(13) as usize;
        bits.skip(1);
        let height = bits.take(13) as usize;
        bits.skip(1);
        check_size(width, height)?;
        let is_interlaced = bits.flag();
        // OBMC. Encoders that write the wrong thing here do not use it either.
        bits.skip(1);
        let sprite = match bits.take(if version == 1 { 1 } else { 2 }) {
            0 => None,
            2 => {
                let (points, accuracy) = (bits.take(6) as usize, bits.take(2));
                if points > 3 {
                    return Err(Error::Invalid("too many points for global motion"));
                }
                if bits.flag() {
                    return Err(Error::Unsupported("sprites that change their brightness"));
                }
                Some(Sprite { points, accuracy })
            }
            _ => return Err(Error::Unsupported("static sprites")),
        };
        let mut quant_bits = 5;
        if bits.flag() {
            quant_bits = bits.take(4);
            if bits.take(4) != 8 {
                return Err(Error::Unsupported("MPEG-4 without 8 bits per sample"));
            }
            if !(3..=9).contains(&quant_bits) {
                quant_bits = 5;
            }
        }
        let matrices = bits.flag().then(|| {
            [MATRIX_INTRA, MATRIX_INTER].map(|default| match bits.flag() {
                true => read_matrix(bits),
                false => default,
            })
        });
        let has_quarter_pixels = version != 1 && bits.flag();
        let estimation_bits = match bits.flag() {
            true => [0; 3],
            false => {
                let before = bits.clone();
                read_estimation(bits).unwrap_or_else(|| {
                    *bits = before;
                    [0; 3]
                })
            }
        };
        let has_packets = !bits.flag();
        let is_partitioned = bits.flag();
        let has_reversible_codes = is_partitioned && bits.flag();
        if version != 1 {
            if bits.flag() {
                return Err(Error::Unsupported("MPEG-4 with a choice of references"));
            }
            if bits.flag() {
                return Err(Error::Unsupported("pictures with reduced resolution"));
            }
        }
        if bits.flag() {
            bits.skip(6);
            let factors = [0; 4].map(|_| bits.take(5));
            // Some encoders write a 1 here by mistake.
            if !factors.contains(&0) {
                return Err(Error::Unsupported("scalable video"));
            }
        }
        Ok(Layer {
            object_type,
            width,
            height,
            pixel_aspect: pixel_aspect.filter(|&(x, y)| x > 0 && y > 0),
            low_delay,
            resolution,
            increment_bits,
            is_interlaced,
            sprite,
            quant_bits,
            matrices,
            has_quarter_pixels,
            estimation_bits,
            has_packets,
            is_partitioned,
            has_reversible_codes,
        })
    }
}

/// The last value stands for all that are left.
fn read_matrix(bits: &mut BitReader) -> [u8; 64] {
    let mut matrix = [0; 64];
    let mut last = 0;
    let mut is_finished = false;
    for at in ZIGZAG {
        if !is_finished {
            match bits.take(8) as u8 {
                0 => is_finished = true,
                value => last = value,
            }
        }
        matrix[usize::from(at)] = last;
    }
    matrix
}

/// Reads `define_vop_complexity_estimation_header`, or gives up if it looks
/// wrong.
fn read_estimation(bits: &mut BitReader) -> Option<[u32; 3]> {
    const ALL: usize = 0;
    const P: usize = 1;
    const B: usize = 2;
    let mut sizes = [0; 3];
    let mut read_group = |bits: &mut BitReader, group: &[(usize, u32)]| {
        if !bits.flag() {
            for &(kind, size) in group {
                sizes[kind] += size * bits.take(1);
            }
        }
    };
    let method = bits.take(2);
    if method >= 2 {
        return Some(sizes);
    }
    read_group(bits, &[(ALL, 8); 6]);
    read_group(bits, &[(ALL, 8), (P, 8), (P, 8), (ALL, 8)]);
    bits.marker().ok()?;
    read_group(bits, &[(ALL, 8), (ALL, 8), (ALL, 8), (ALL, 4)]);
    read_group(bits, &[(P, 8), (P, 8), (B, 8), (P, 8), (P, 8), (P, 8)]);
    bits.marker().ok()?;
    if method == 1 {
        sizes[ALL] += 8 * bits.take(1);
        sizes[P] += 8 * bits.take(1);
    }
    Some(sizes)
}

/// Reads the colors in a `VisualObject`.
pub(super) fn read_color(bits: &mut BitReader) -> Color {
    let mut color = Color::default();
    if bits.flag() {
        bits.skip(7);
    }
    let object_type = bits.take(4);
    if matches!(object_type, 1 | 2) && bits.flag() {
        bits.skip(3);
        color.full_range = Some(bits.flag());
        if bits.flag() {
            color.primaries = bits.take(8) as u8;
            color.transfer = bits.take(8) as u8;
            color.matrix = bits.take(8) as u8;
        }
    }
    color
}

/// Reads the time in a `Group_of_VideoObjectPlane`, in seconds.
pub(super) fn read_group_time(bits: &mut BitReader) -> i64 {
    let hours = bits.take(5);
    let minutes = bits.take(6);
    bits.skip(1);
    i64::from(bits.take(6) + 60 * (minutes + 60 * hours))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    I,
    P,
    B,
    /// Like P, with global motion.
    S,
}

impl Kind {
    /// Whether other pictures can be predicted from it.
    pub fn is_reference(self) -> bool {
        self != Kind::B
    }
}

/// The distances in time from the last picture to the next one and to the one in
/// between, which direct prediction needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Distances {
    pub next: i32,
    pub this: i32,
    /// The same for fields, in halves of a frame.
    pub next_field: i32,
    pub this_field: i32,
}

/// Follows the time in the stream.
#[derive(Debug, Clone, Default)]
pub(super) struct Clock {
    /// Whole seconds before the last picture that is not a B picture.
    pub seconds: i64,
    seconds_before: i64,
    /// Time of that picture, and how long after the one before it.
    last: i64,
    distance: i64,
    /// How long a frame is, or 0 if not known.
    pub frame_time: i64,
    /// How many bits there are for the time within a second, if that is not what the header
    /// says.
    pub increment_bits: Option<u32>,
}

impl Clock {
    /// Goes on to the next picture. For B pictures it tells the distances, unless
    /// they are impossible.
    fn advance(
        &mut self,
        kind: Kind,
        seconds: i64,
        increment: u32,
        layer: &Layer,
    ) -> Result<Distances> {
        let resolution = i64::from(layer.resolution);
        if kind != Kind::B {
            self.seconds_before = self.seconds;
            self.seconds += seconds;
            let time = self.seconds * resolution + i64::from(increment);
            self.distance = time - self.last;
            self.last = time;
            return Ok(Distances::default());
        }
        let time = (self.seconds_before + seconds) * resolution + i64::from(increment);
        if self.distance <= 0 && time >= self.last && self.distance + resolution > 0 {
            // Some encoders forget to tell that a new second began.
            self.seconds += 1;
            self.last += resolution;
            self.distance += resolution;
        }
        let mut next = self.distance;
        if next <= 0 && time < self.last {
            // The time went back, which some encoders do by mistake. Then this picture is most
            // likely in the middle.
            next = 2 * (self.last - time);
        }
        let this = next - (self.last - time);
        // Pictures of different groups can be next to each other after a jump.
        const WRONG: Error = Error::Invalid("a B picture has an impossible time");
        if next <= this || this <= 0 {
            return Err(WRONG);
        }
        if self.frame_time == 0 {
            self.frame_time = this;
        }
        let frames = |time: i64| divide(time, self.frame_time);
        let start = frames(self.last - next);
        let mut next_field = 2 * (frames(self.last) - start);
        let mut this_field = 2 * (frames(time) - start);
        if next_field <= this_field || this_field <= 1 {
            (this_field, next_field) = (2, 4);
            if layer.is_interlaced {
                return Err(WRONG);
            }
        }
        let small = |value: i64| i32::try_from(value).map_err(|_| WRONG);
        Ok(Distances {
            next: small(next)?,
            this: small(this)?,
            next_field: small(next_field)?,
            this_field: small(this_field)?,
        })
    }
}

/// Divides and rounds, halves away from 0.
pub(super) fn divide(a: i64, b: i64) -> i64 {
    let half = b >> 1;
    (if a >= 0 { a + half } else { a - half }) / b
}

/// The header of a picture.
#[derive(Debug, Clone)]
pub(super) struct PictureHeader {
    pub kind: Kind,
    /// Whether to round halves down between samples.
    pub rounds_down: bool,
    /// From which quantiser on the first coefficient is not coded separately.
    pub dc_threshold: u32,
    pub top_field_first: bool,
    pub has_vertical_scan: bool,
    pub warp: Option<Warp>,
    pub quant: u32,
    /// How large vectors can be, forwards and backwards.
    pub vector_codes: [u32; 2],
    pub distances: Distances,
}

/// Whether a picture has any contents. Those without only say that nothing
/// changes.
pub(super) fn is_coded(data: &[u8], layer: &Layer, clock: &Clock) -> bool {
    let mut bits = BitReader::new(data);
    bits.skip(2);
    while bits.flag() {}
    bits.skip(1 + clock.increment_bits.unwrap_or(layer.increment_bits) + 1);
    bits.flag()
}

impl PictureHeader {
    /// Reads the header. Without any more data, a picture is the same as the last
    /// one, and there is `None`.
    pub fn parse(
        bits: &mut BitReader,
        layer: &Layer,
        clock: &mut Clock,
        quirks: &Quirks,
    ) -> Result<Option<PictureHeader>> {
        let kind = [Kind::I, Kind::P, Kind::B, Kind::S][bits.take(2) as usize];
        let has_rounding = kind == Kind::P || kind == Kind::S && layer.sprite.is_some();
        let mut seconds = 0;
        while bits.flag() {
            seconds += 1;
        }
        bits.skip(1);
        let mut size = clock.increment_bits.unwrap_or(layer.increment_bits);
        if size == 0 || bits.peek(size + 1) & 1 == 0 {
            // Some streams have another size. After it, there are two bits that
            // are 1, and a few that are most often 0.
            let looks_right = |size: &u32| match has_rounding {
                true => bits.peek(size + 6) & 0x37 == 0x30,
                false => bits.peek(size + 5) & 0x1f == 0x18,
            };
            size = (1..16).find(looks_right).unwrap_or(16);
            clock.increment_bits = Some(size);
        }
        let increment = bits.take(size);
        let distances = clock.advance(kind, seconds, increment, layer);
        bits.skip(1);
        bits.check()?;
        if !bits.flag() {
            return Ok(None);
        }
        let distances = distances?;
        let rounds_down = has_rounding && bits.flag();
        let [all, p, b] = layer.estimation_bits;
        bits.skip(all);
        if kind != Kind::I {
            bits.skip(p);
        }
        if kind == Kind::B {
            bits.skip(b);
        }
        let dc_threshold = DC_THRESHOLDS[bits.take(3) as usize].into();
        let top_field_first = layer.is_interlaced && bits.flag();
        let has_vertical_scan = layer.is_interlaced && bits.flag();
        let warp = match layer.sprite {
            Some(sprite) if kind == Kind::S => Some(read_warp(bits, layer, sprite, quirks)?),
            _ => None,
        };
        let quant = bits.take(layer.quant_bits).min(MOST_QUANT);
        if quant == 0 {
            return Err(Error::Invalid("a picture has the quantiser 0"));
        }
        let mut vector_codes = [1; 2];
        if kind != Kind::I {
            vector_codes[0] = bits.take(3);
        }
        if kind == Kind::B {
            vector_codes[1] = bits.take(3);
        }
        if vector_codes.contains(&0) {
            return Err(Error::Invalid("the size of vectors is 0"));
        }
        bits.check()?;
        Ok(Some(PictureHeader {
            kind,
            rounds_down,
            dc_threshold,
            top_field_first,
            has_vertical_scan,
            warp,
            quant,
            vector_codes,
            distances,
        }))
    }

    /// The number of zeros before the 1 in the marker of a packet.
    pub fn marker_zeros(&self) -> u32 {
        let [forwards, backwards] = self.vector_codes;
        match self.kind {
            Kind::I => 16,
            Kind::P | Kind::S => 15 + forwards,
            Kind::B => 15 + forwards.max(backwards).max(2),
        }
    }
}

fn read_warp(bits: &mut BitReader, layer: &Layer, sprite: Sprite, quirks: &Quirks) -> Result<Warp> {
    static SIZES: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(WARPING_SIZES));
    let mut vectors = [[0; 2]; 3];
    for vector in &mut vectors[..sprite.points] {
        for (index, value) in vector.iter_mut().enumerate() {
            let size = SIZES.read(bits)?.into();
            *value = read_difference(bits, size);
            if index == 1 || !quirks.is_divx_413 {
                bits.skip(1);
            }
        }
    }
    Ok(Warp::new(
        layer.width,
        layer.height,
        sprite,
        vectors,
        quirks.is_divx_413,
    ))
}

/// Reads a number whose size is known. If the first bit is 0, it is negative.
#[inline(always)]
pub(crate) fn read_difference(bits: &mut BitReader, size: u32) -> i32 {
    if size == 0 {
        return 0;
    }
    let value = bits.take(size) as i32;
    match value >> (size - 1) {
        0 => value - (1 << size) + 1,
        _ => value,
    }
}

/// The header of a packet.
#[derive(Debug, Clone)]
pub(super) struct PacketHeader {
    /// Number of the first macroblock.
    pub first: usize,
    /// The new quantiser, or 0 to keep the last one.
    pub quant: u32,
    /// The global motion again, if it is there.
    pub warp: Option<Warp>,
}

impl PacketHeader {
    /// Reads the header with the marker before it, at the start of a byte.
    pub fn parse(
        bits: &mut BitReader,
        layer: &Layer,
        picture: &PictureHeader,
        quirks: &Quirks,
    ) -> Result<PacketHeader> {
        let zeros = picture.marker_zeros();
        if bits.take(zeros + 1) != 1 {
            return Err(Error::Invalid("the marker of a packet"));
        }
        let count = layer.columns() * layer.rows();
        let first = bits.take(address_bits(count)) as usize;
        if !(1..count).contains(&first) {
            return Err(Error::Invalid("a packet starts outside of the picture"));
        }
        let quant = bits.take(layer.quant_bits).min(MOST_QUANT);
        let mut warp = None;
        if bits.flag() {
            // The most important parts of the picture's header again.
            while bits.flag() {}
            bits.skip(1 + layer.increment_bits + 1 + 2 + 3);
            if let (Some(_), Some(sprite)) = (&picture.warp, layer.sprite) {
                warp = Some(read_warp(bits, layer, sprite, quirks)?);
            }
            if picture.kind != Kind::I {
                bits.skip(3);
            }
            if picture.kind == Kind::B {
                bits.skip(3);
            }
        }
        bits.check()?;
        Ok(PacketHeader { first, quant, warp })
    }
}

/// How many bits the number of a macroblock has.
pub(super) fn address_bits(count: usize) -> u32 {
    (usize::BITS - (count - 1).leading_zeros()).max(1)
}

/// Which encoder wrote a stream, from what it says about itself.
#[derive(Debug, Clone, Default)]
pub(super) struct Encoder {
    /// Version, and number of the build.
    divx: Option<(u32, u32)>,
    /// libavcodec
    lavc: Option<u32>,
    xvid: Option<u32>,
    /// Whether packets can have a B picture after another one, and then empty
    /// ones follow.
    pub is_packed: bool,
    pub fourcc: Option<[u8; 4]>,
}

/// What some encoders do in another way than the standard says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Quirks {
    /// Use the same inverse transform as Xvid.
    pub has_xvid_transform: bool,
    /// Beyond the size of the video, the samples of its edge are repeated even if
    /// there are others.
    pub has_tight_edge: bool,
    /// The first coefficient that others are predicted from is not limited.
    pub has_unlimited_dc: bool,
    /// Chroma vectors are rounded in another way with quarters of a sample.
    pub quarter_chroma: QuarterChroma,
    /// The same with halves, for fields.
    pub has_plain_field_chroma: bool,
    /// The early way to get diagonal quarters of a sample.
    pub has_old_quarters: bool,
    /// Vectors for global motion have no marker in the middle, and they are
    /// rounded differently.
    pub is_divx_413: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum QuarterChroma {
    #[default]
    Standard,
    /// Halves are rounded to odd values.
    Odd,
    /// By a table.
    Table,
}

/// Reads a number at the start of a text. Gives the rest too.
fn number(text: &[u8]) -> Option<(u32, &[u8])> {
    let end = text.iter().position(|c| !c.is_ascii_digit());
    let (digits, rest) = text.split_at(end.unwrap_or(text.len()));
    let value = std::str::from_utf8(digits).ok()?.parse().ok()?;
    Some((value, rest))
}

impl Encoder {
    /// Reads `user_data`.
    pub fn read(&mut self, text: &[u8]) {
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        let text = &text[..end];
        if let Some((version, rest)) = text.strip_prefix(b"DivX").and_then(number) {
            let build = rest.strip_prefix(b"Build").or(rest.strip_prefix(b"b"));
            if let Some((build, rest)) = build.and_then(number) {
                self.divx = Some((version, build));
                self.is_packed = rest.first() == Some(&b'p');
            }
        }
        if let Some((build, _)) = text.strip_prefix(b"XviD").and_then(number) {
            self.xvid = Some(build);
        }
        if let Some(rest) = text.strip_prefix(b"Lavc") {
            let mut parts = rest.split(|&c| c == b'.').map(number);
            let mut part = || parts.next().flatten().map(|(value, _)| value & 0xff);
            if let (Some(a), Some(b), Some(c)) = (part(), part(), part()) {
                self.lavc = Some(a << 16 | b << 8 | c);
            }
        }
        if let Some(rest) = text.strip_prefix(b"FFmpe") {
            // Such as `FFmpeg0.4.6b4600`, and later `FFmpeg v0.4.7 / libavcodec
            // build: 4650`.
            let after_b = rest.splitn(2, |&c| c == b'b').nth(1);
            let after_build = rest.windows(7).position(|part| part == b"build: ");
            let after_build = after_build.map(|at| &rest[at + 7..]);
            let build = after_b.and_then(number).or(after_build.and_then(number));
            self.lavc = build.map(|(build, _)| build).or(self.lavc);
        }
        if text == b"ffmpeg" {
            self.lavc = Some(4600);
        }
    }

    pub fn is_divx(&self) -> bool {
        self.divx.is_some()
    }

    pub fn quirks(&self, layer: &Layer) -> Quirks {
        let mut xvid = self.xvid;
        let mut divx = self.divx;
        if (xvid, divx, self.lavc) == (None, None, None) {
            match &self.fourcc.unwrap_or_default() {
                b"XVID" | b"XVIX" | b"RMP4" | b"ZMP4" | b"SIPP" => xvid = Some(0),
                b"DIVX" if layer.object_type == 0 && layer.low_delay.is_none() => {
                    divx = Some((400, u32::MAX));
                }
                _ => {}
            }
        }
        if xvid.is_some() {
            divx = None;
        }
        let is_xvid = |last: u32| xvid.is_some_and(|build| build <= last);
        let is_lavc = |last: u32| self.lavc.is_some_and(|build| build <= last);
        let (version, build) = divx.unwrap_or((0, 0));
        Quirks {
            has_xvid_transform: xvid.is_some(),
            has_tight_edge: is_xvid(12) || is_lavc(4669) || divx.is_some() && version < 500,
            has_unlimited_dc: is_xvid(32) || is_lavc(4712),
            quarter_chroma: if version > 502 && build < 1814 {
                QuarterChroma::Table
            } else if version >= 500 && build < 1814 || is_xvid(1) {
                QuarterChroma::Odd
            } else {
                QuarterChroma::Standard
            },
            has_plain_field_chroma: divx.is_some(),
            has_old_quarters: is_lavc(4652),
            is_divx_413: (version, build) == (500, 413),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoders_in_user_data() {
        let read = |text: &str| {
            let mut encoder = Encoder::default();
            encoder.read(text.as_bytes());
            (encoder.divx, encoder.lavc, encoder.xvid, encoder.is_packed)
        };
        assert_eq!(read("DivX503b1393p"), (Some((503, 1393)), None, None, true));
        assert_eq!(
            read("DivX501Build413"),
            (Some((501, 413)), None, None, false)
        );
        assert_eq!(read("XviD0046\0\0"), (None, None, Some(46), false));
        assert_eq!(read("Lavc60.31.102"), (None, Some(0x3c1f66), None, false));
        assert_eq!(read("FFmpeg0.4.6b4600"), (None, Some(4600), None, false));
        let late = "FFmpeg v0.4.7 / libavcodec build: 4650";
        assert_eq!(read(late), (None, Some(4650), None, false));
        assert_eq!(read("DivX"), (None, None, None, false));
    }

    /// Goes through pictures with their kind, the seconds that they tell, and the time within
    /// a second. Returns how far each B picture is from the one before, and the next one.
    fn distances(pictures: &[(Kind, i64, u32)]) -> Vec<Result<(i32, i32)>> {
        let mut layer = Layer::without_header(16, 16).unwrap();
        layer.resolution = 30;
        let mut clock = Clock::default();
        let mut found = Vec::new();
        for &(kind, seconds, increment) in pictures {
            let distances = clock.advance(kind, seconds, increment, &layer);
            if kind == Kind::B {
                found.push(distances.map(|distances| (distances.this, distances.next)));
            }
        }
        found
    }

    #[test]
    fn wrong_times() {
        use Kind::{B, I, P};
        let right = [
            (I, 0, 27),
            (P, 1, 0),
            (B, 0, 28),
            (B, 0, 29),
            (P, 0, 2),
            (B, 0, 1),
        ];
        assert_eq!(distances(&right), [Ok((1, 3)), Ok((2, 3)), Ok((1, 2))]);
        // The P picture does not tell that there is a new second.
        let forgotten = [
            (I, 0, 28),
            (P, 0, 1),
            (B, 0, 29),
            (B, 1, 0),
            (P, 0, 3),
            (B, 0, 2),
        ];
        assert_eq!(distances(&forgotten), [Ok((1, 3)), Ok((2, 3)), Ok((1, 2))]);
        // The time goes back.
        let backward = [(I, 0, 12), (P, 0, 11), (B, 0, 10)];
        assert_eq!(distances(&backward), [Ok((1, 2))]);
        let impossible = [(I, 0, 1), (P, 0, 3), (B, 0, 4)];
        assert!(distances(&impossible)[0].is_err());
    }
}
