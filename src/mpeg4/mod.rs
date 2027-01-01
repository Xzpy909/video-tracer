//! MPEG-4 Part 2 video (ISO/IEC 14496-2), which DivX and Xvid write.
//!
//! This covers the simple and the advanced simple profile, data partitioning, and the simple
//! studio profile in [`studio`].
//! Early encoders have bugs that others had to follow. The ones that FFmpeg knows
//! are handled here too, see [`headers::Quirks`].

pub(crate) mod headers;
pub(crate) mod macroblocks;
mod quarter;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_studio;
pub(crate) mod render;
mod studio;
pub(crate) mod tables;
mod warp;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::codec::starts_before_pictures;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::{Picture, check_size};
use crate::startcode::sections;

use headers::{Clock, Encoder, Kind, Layer, PictureHeader};
use macroblocks::{Macroblock, Macroblocks, Motion};
use render::Context;

const FIRST_LAYER: u8 = 0x20;
const LAST_LAYER: u8 = 0x2f;
const SEQUENCE: u8 = 0xb0;
const USER_DATA: u8 = 0xb2;
const GROUP: u8 = 0xb3;
const VISUAL_OBJECT: u8 = 0xb5;
const PICTURE: u8 = 0xb6;

/// Where each packet of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let is_header = |code| {
        matches!(
            code,
            0..=LAST_LAYER | SEQUENCE | USER_DATA | GROUP | VISUAL_OBJECT
        )
    };
    starts_before_pictures(stream, is_header, |code| code == PICTURE)
}

/// A picture that later ones can be predicted from.
#[derive(Clone)]
struct Reference {
    picture: Arc<Picture<u8>>,
    macroblocks: Arc<Vec<Macroblock>>,
    is_damaged: bool,
}

pub(crate) struct Decoder {
    threads: usize,
    /// The size in the container.
    size: Option<(usize, usize)>,
    /// Whether the headers of the video may tell another size, which is wrong.
    has_wrong_size: bool,
    layer: Option<Layer>,
    encoder: Encoder,
    color: Color,
    clock: Clock,
    /// The two last pictures that others can be predicted from, the older one
    /// first.
    references: [Option<Reference>; 2],
    /// Whether there was a B picture although the headers say that there is none.
    has_late_pictures: bool,
    macroblocks: Macroblocks,
    /// Pictures that came together with another one in a packet. They are there
    /// for the next packets, which are empty.
    waiting: VecDeque<Vec<u8>>,
    /// For videos with the studio profile.
    studio: Option<studio::Decoder>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            size: None,
            has_wrong_size: false,
            layer: None,
            encoder: Encoder::default(),
            color: Color::default(),
            clock: Clock::default(),
            references: [None, None],
            has_late_pictures: false,
            macroblocks: Macroblocks::default(),
            waiting: VecDeque::new(),
            studio: None,
        }
    }

    /// Looks whether the headers in a packet belong to a video with the studio profile.
    fn find_studio(&mut self, data: &[u8]) {
        match studio::find(data) {
            Some(true) if self.studio.is_none() => {
                self.studio = Some(studio::Decoder::new(self.threads));
            }
            Some(false) => self.studio = None,
            _ => {}
        }
    }

    /// Reads any header but that of a picture.
    fn read_header(&mut self, code: u8, data: &[u8]) -> Result<()> {
        let bits = &mut BitReader::new(data);
        match code {
            FIRST_LAYER..=LAST_LAYER => {
                let mut layer = Layer::parse(bits)?;
                if let Some((width, height)) = self.size.filter(|_| self.has_wrong_size) {
                    check_size(width, height)?;
                    (layer.width, layer.height) = (width, height);
                }
                self.layer = Some(layer);
                self.clock.frame_time = 0;
                self.clock.increment_bits = None;
            }
            USER_DATA => self.encoder.read(data),
            GROUP => self.clock.seconds = headers::read_group_time(bits),
            VISUAL_OBJECT => self.color = headers::read_color(bits),
            _ => return Ok(()),
        }
        bits.check()
    }

    /// How many pictures a packet has that are not only copies.
    fn count_pictures(&self, data: &[u8]) -> usize {
        let Some(layer) = &self.layer else { return 0 };
        sections(data)
            .filter(|section| section.code == PICTURE)
            .filter(|section| headers::is_coded(section.data, layer, &self.clock))
            .count()
    }

    fn has_low_delay(&self, layer: &Layer) -> bool {
        if self.has_late_pictures {
            return false;
        }
        layer.low_delay.unwrap_or(match layer.object_type {
            // The simple profile has no B pictures.
            1 => true,
            // Neither have DivX 4 and the first versions of Xvid.
            0 => !self.encoder.is_divx(),
            _ => false,
        })
    }

    fn decode_picture(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let layer = match (&self.layer, self.size) {
            (Some(layer), _) => layer.clone(),
            (None, Some((width, height))) => Layer::without_header(width, height)?,
            (None, None) => return Err(Error::Missing("a header of MPEG-4 video")),
        };
        let quirks = self.encoder.quirks(&layer);
        let mut bits = BitReader::new(data);
        let header = PictureHeader::parse(&mut bits, &layer, &mut self.clock, &quirks)?;
        let Some(header) = header else {
            // Nothing changes.
            return Ok(());
        };
        let (width, height) = (16 * layer.columns(), 16 * layer.rows());
        for reference in &mut self.references {
            reference.take_if(|reference| {
                let plane = &reference.picture.planes[0];
                (plane.width, plane.height) != (width, height)
            });
        }
        let references = match header.kind {
            Kind::I | Kind::P | Kind::S => [self.references[1].clone(), None],
            Kind::B => self.references.clone(),
        };
        let needed = match header.kind {
            Kind::I => 0,
            Kind::P | Kind::S => 1,
            Kind::B => 2,
        };
        if references[..needed].iter().any(Option::is_none) {
            return Err(Error::Missing("a frame to predict from"));
        }

        let next = references[1].as_ref();
        let result = self.macroblocks.read(
            bits,
            &layer,
            &header,
            &quirks,
            next.map(|next| next.macroblocks.as_slice()),
        );
        let missing = self.macroblocks.all.iter();
        let missing = missing.filter(|macroblock| macroblock.motion == Motion::Missing);
        let missing = missing.count();
        if result.is_err() && missing == self.macroblocks.all.len() {
            // It may not even be a picture.
            return result;
        }
        let context = Context {
            width: layer.width,
            height: layer.height,
            has_quarter_pixels: layer.has_quarter_pixels,
            rounds_down: header.rounds_down,
            warp: header.warp.as_ref(),
            quirks,
            references: references
                .each_ref()
                .map(|r| r.as_ref().map(|r| &*r.picture)),
            coefficients: &self.macroblocks.coefficients,
        };
        let picture = context.render_picture(&self.macroblocks.all, self.threads)?;

        let mut info = FrameInfo::new(layer.width, layer.height, timestamp);
        info.pixel_aspect = layer.pixel_aspect;
        info.color = self.color;
        info.is_key = header.kind == Kind::I;
        info.interlaced = layer.is_interlaced.then_some(match header.top_field_first {
            true => FieldOrder::TopFirst,
            false => FieldOrder::BottomFirst,
        });
        info.missing_macroblocks = missing;
        let mut used = references[..needed].iter().flatten();
        info.is_damaged = result.is_err() || used.any(|r| r.is_damaged);

        let picture = Arc::new(picture);
        let is_damaged = info.is_damaged;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        if !header.kind.is_reference() {
            self.has_late_pictures = true;
            output.show(frame);
            return result;
        }
        match self.has_low_delay(&layer) {
            true => output.show(frame),
            false => output.show_later(frame),
        }
        self.references.swap(0, 1);
        self.references[1] = Some(Reference {
            picture,
            macroblocks: Arc::new(std::mem::take(&mut self.macroblocks.all)),
            is_damaged,
        });
        result
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        let fourcc = fourcc.map(|c| c.to_ascii_uppercase());
        // Microsoft's encoder always wrote 320x240 at first.
        self.has_wrong_size = &fourcc == b"MP4S";
        self.encoder.fourcc = Some(fourcc);
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.find_studio(config);
        if let Some(studio) = &mut self.studio {
            return studio.configure(config);
        }
        for section in sections(config).take_while(|section| section.code != PICTURE) {
            self.read_header(section.code, section.data)?;
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        self.find_studio(data);
        if let Some(studio) = &mut self.studio {
            return studio.decode(data, timestamp, output);
        }
        let mut result = Ok(());
        let mut is_first = true;
        // The format that is called WV1F in AVI files has this in place of the start code, at
        // least for P pictures.
        if let Some(data) = data.strip_prefix(b"WV0\xf0") {
            return self.decode_picture(data, timestamp, output);
        }
        // The one that waits should have come out by now if there are several new ones, but
        // the empty packet for it is missing.
        if self.encoder.is_packed && !self.waiting.is_empty() && self.count_pictures(data) > 1 {
            self.finish(output);
        }
        for section in sections(data) {
            if section.code != PICTURE {
                if section.code == SEQUENCE {
                    self.waiting.clear();
                }
                result = result.and(self.read_header(section.code, section.data));
                continue;
            }
            if self.encoder.is_packed && (!is_first || !self.waiting.is_empty()) {
                let layer = self.layer.as_ref();
                if layer.is_some_and(|layer| headers::is_coded(section.data, layer, &self.clock)) {
                    self.waiting.push_back(section.data.to_vec());
                }
                if !is_first {
                    continue;
                }
                if let Some(data) = self.waiting.pop_front() {
                    result = result.and(self.decode_picture(&data, timestamp, output));
                }
            } else {
                let timestamp = timestamp.filter(|_| is_first);
                result = result.and(self.decode_picture(section.data, timestamp, output));
            }
            is_first = false;
        }
        result
    }

    fn finish(&mut self, output: &mut Output) {
        while let Some(data) = self.waiting.pop_front() {
            // Nobody asks for errors any more.
            let _ = self.decode_picture(&data, None, output);
        }
    }

    fn reset(&mut self) {
        self.references = [None, None];
        self.waiting.clear();
        if let Some(studio) = &mut self.studio {
            studio.reset();
        }
    }
}
