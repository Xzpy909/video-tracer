//! MPEG-4 Part 2 video (ISO/IEC 14496-2), which DivX and Xvid write.
//!
//! This covers the simple and the advanced simple profile, and data partitioning.
//! Early encoders have bugs that others had to follow. The ones that FFmpeg knows
//! are handled here too, see [`headers::Quirks`].

mod headers;
mod macroblocks;
mod quarter;
#[cfg(test)]
mod random;
mod render;
mod tables;
mod warp;

use std::collections::VecDeque;
use std::sync::Arc;

use crate::bits::BitReader;
use crate::codec::starts_before_pictures;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::Picture;
use crate::startcode::sections;

use headers::{Clock, Encoder, Kind, Layer, PictureHeader};
use macroblocks::{Macroblock, Macroblocks, Motion};
use render::{Context, Row};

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
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            layer: None,
            encoder: Encoder::default(),
            color: Color::default(),
            clock: Clock::default(),
            references: [None, None],
            has_late_pictures: false,
            macroblocks: Macroblocks::default(),
            waiting: VecDeque::new(),
        }
    }

    /// Reads any header but that of a picture.
    fn read_header(&mut self, code: u8, data: &[u8]) -> Result<()> {
        let bits = &mut BitReader::new(data);
        match code {
            FIRST_LAYER..=LAST_LAYER => {
                self.layer = Some(Layer::parse(bits)?);
                self.clock.frame_time = 0;
            }
            USER_DATA => self.encoder.read(data),
            GROUP => self.clock.seconds = headers::read_group_time(bits),
            VISUAL_OBJECT => self.color = headers::read_color(bits),
            _ => return Ok(()),
        }
        bits.check()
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
        let layer = self.layer.clone();
        let layer = layer.ok_or(Error::Missing("a header of MPEG-4 video"))?;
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
            layer: &layer,
            header: &header,
            quirks: &quirks,
            references: references
                .each_ref()
                .map(|r| r.as_ref().map(|r| &*r.picture)),
            coefficients: &self.macroblocks.coefficients,
        };
        let picture = self.render(&context, width, height)?;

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

    fn render(&self, context: &Context, width: usize, height: usize) -> Result<Picture<u8>> {
        let mut picture = Picture::new(width, height, Default::default(), 3, 128)?;
        let [y, cb, cr] = &mut picture.planes[..] else {
            unreachable!("there are three planes");
        };
        let columns = width / 16;
        let luma = y.samples.chunks_mut(16 * width);
        let chroma = cb.samples.chunks_mut(4 * width);
        let chroma = chroma.zip(cr.samples.chunks_mut(4 * width));
        let macroblocks = self.macroblocks.all.chunks(columns);
        let rows = luma.zip(chroma).zip(macroblocks).enumerate();
        let rows: Vec<Row> = rows
            .map(|(number, ((y, (cb, cr)), macroblocks))| Row {
                number,
                planes: [y, cb, cr],
                macroblocks,
            })
            .collect();
        // Threads take longer to start than small pictures to decode.
        let threads = if width * height < 100_000 {
            1
        } else {
            self.threads
        };
        parallel::for_each(threads, rows, |mut row| context.render(&mut row));
        Ok(picture)
    }
}

impl Format for Decoder {
    fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.encoder.fourcc = Some(fourcc.map(|c| c.to_ascii_uppercase()));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        for section in sections(config).take_while(|section| section.code != PICTURE) {
            self.read_header(section.code, section.data)?;
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let mut result = Ok(());
        let mut is_first = true;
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
                if layer.is_some_and(|layer| headers::is_coded(section.data, layer)) {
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
    }
}
