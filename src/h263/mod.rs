//! H.263 video (ITU-T H.263), which phones and video calls used, and many `.3gp` files have.
//!
//! This covers the first version, and most of what later ones can do. Macroblocks are the
//! same as in MPEG-4, which has them from here.
//!
//! Sorenson Spark is the first version with another header for pictures, and another way to
//! store large coefficients. Flash videos (`.flv`) have it. Intel H.263 only has another header.
//! RealVideo 1 and 2 are like H.263
//! too, see [`real`].

mod headers;
mod macroblocks;
#[cfg(test)]
mod random;
pub(crate) mod real;
pub(crate) mod render;
mod tables;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::mpeg4::headers::Quirks;
use crate::mpeg4::macroblocks::{Macroblock, Motion};
use crate::mpeg4::render::{Context, for_each_row};
use crate::output::Output;
use crate::picture::Picture;

use headers::{Clock, Kind, Options, PictureHeader};
use macroblocks::Macroblocks;
use tables::QUANTS_CHROMA;

/// Where each packet of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    let places = stream.windows(3).enumerate();
    let starts = places.filter(|(_, bytes)| matches!(bytes, [0, 0, 0x80..=0x83]));
    starts.map(|(at, _)| at).collect()
}

/// A picture that later ones can be predicted from.
#[derive(Clone)]
struct Reference {
    picture: Arc<Picture<u8>>,
    macroblocks: Arc<Vec<Macroblock>>,
    is_damaged: bool,
}

/// Which of the formats a stream has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    H263,
    SorensonSpark,
    Intel,
    Real1,
    Real2,
}

pub(crate) struct Decoder {
    variant: Variant,
    threads: usize,
    options: Option<Options>,
    clock: Clock,
    /// The two last pictures that others can be predicted from, the older one first.
    references: [Option<Reference>; 2],
    /// Whether there was a B picture. Only then others have to wait until they are shown.
    has_late_pictures: bool,
    macroblocks: Macroblocks,
    /// Only for RealVideo.
    real: real::State,
}

impl Decoder {
    pub fn new(variant: Variant, threads: usize) -> Decoder {
        Decoder {
            variant,
            threads,
            options: None,
            clock: Clock::default(),
            references: [None, None],
            has_late_pictures: false,
            macroblocks: Macroblocks::default(),
            real: real::State::default(),
        }
    }

    fn decode_picture(
        &mut self,
        data: &[u8],
        timestamp: Option<i64>,
        output: &mut Output,
    ) -> Result<()> {
        let mut bits = BitReader::new(data);
        let options = &mut self.options;
        let header = match self.variant {
            Variant::H263 => PictureHeader::read(&mut bits, options, &mut self.clock)?,
            Variant::Intel => PictureHeader::read_intel(&mut bits, options, self.real.size)?,
            _ => PictureHeader::read_spark(&mut bits, options)?,
        };
        let options = self.options.ok_or(Error::Missing("the first header"))?;
        self.has_late_pictures |= header.kind == Kind::B;
        if options.macroblocks() / 8 > bits.left() || header.first >= options.macroblocks() {
            return Err(Error::UnexpectedEnd);
        }
        self.show_picture(&options, &header, timestamp, output, |macroblocks, next| {
            macroblocks.read(bits, &options, &header, next)
        })
    }

    /// Decodes a picture with what `read` finds in its slices.
    fn show_picture(
        &mut self,
        options: &Options,
        header: &PictureHeader,
        timestamp: Option<i64>,
        output: &mut Output,
        read: impl FnOnce(&mut Macroblocks, Option<&[Macroblock]>) -> Result<()>,
    ) -> Result<()> {
        let size = [options.width, options.height].map(|size| size.next_multiple_of(16));
        for reference in &mut self.references {
            reference.take_if(|reference| {
                let plane = &reference.picture.planes[0];
                [plane.width, plane.height] != size
            });
        }
        let (references, needed) = match header.kind {
            Kind::I => ([self.references[1].clone(), None], 0),
            Kind::P => ([self.references[1].clone(), None], 1),
            Kind::B => (self.references.clone(), 2),
        };
        if references[..needed].iter().any(Option::is_none) {
            return Err(Error::Missing("a frame to predict from"));
        }

        let next = references[1].as_ref();
        let next = next.map(|next| next.macroblocks.as_slice());
        let result = read(&mut self.macroblocks, next);
        let all = &self.macroblocks.all;
        let is_missing = |macroblock: &&Macroblock| macroblock.motion == Motion::Missing;
        let missing = all.iter().filter(is_missing).count();
        if result.is_err() && missing == all.len() {
            return result;
        }
        let context = Context {
            width: options.width,
            height: options.height,
            has_quarter_pixels: false,
            rounds_down: header.rounds_down && header.kind != Kind::B,
            warp: None,
            quirks: Quirks::default(),
            references: references
                .each_ref()
                .map(|r| r.as_ref().map(|r| &*r.picture)),
            coefficients: &self.macroblocks.coefficients,
        };
        let mut picture = if options.overlaps && header.kind == Kind::P {
            let mut picture = context.new_picture()?;
            for_each_row(&mut picture, all, self.threads, |row| {
                for (column, macroblock) in row.macroblocks.iter().enumerate() {
                    if macroblock.motion != Motion::Intra {
                        render::predict_overlapped(&context, row, column, all);
                        context.predict_chroma(row, column, macroblock);
                    }
                    context.add_blocks(row, column, macroblock);
                }
            });
            picture
        } else {
            context.render_picture(all, self.threads)?
        };
        if options.has_filter {
            let columns = options.columns();
            let quants = &self.macroblocks.quants;
            render::filter(&mut picture, columns, quants, |quant| {
                match options.has_modified_quant {
                    true => QUANTS_CHROMA[usize::from(quant)],
                    false => quant,
                }
            });
        }

        let mut info = FrameInfo::new(options.width, options.height, timestamp);
        info.pixel_aspect = options.pixel_aspect;
        info.is_key = header.kind == Kind::I;
        info.missing_macroblocks = missing;
        let mut used = references[..needed].iter().flatten();
        info.is_damaged = result.is_err() || used.any(|r| r.is_damaged);
        let picture = Arc::new(picture);
        let is_damaged = info.is_damaged;
        let frame = Frame {
            samples: Samples::Bytes(picture.clone()),
            info,
        };
        if header.kind == Kind::B || header.is_disposable {
            output.show(frame);
            return result;
        }
        match self.has_late_pictures {
            true => output.show_later(frame),
            false => output.show(frame),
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
        self.real.size = Some((width, height));
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        // In the other formats, everything is in the pictures.
        match self.variant {
            Variant::Real1 | Variant::Real2 => self.configure_real(config),
            _ => Ok(()),
        }
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if matches!(self.variant, Variant::Real1 | Variant::Real2) {
            return self.decode_real(data, timestamp, output);
        }
        if self.variant == Variant::SorensonSpark && !data.is_empty() {
            // Coefficients can look like the start of a picture.
            return self.decode_picture(data, timestamp, output);
        }
        if self.variant == Variant::Intel && data.len() == 8 {
            // The last picture stays.
            return Ok(());
        }
        let starts = packet_starts(data);
        if starts.is_empty() {
            return match data.is_empty() {
                true => Ok(()),
                false => Err(Error::Invalid("there is no picture")),
            };
        }
        let mut result = Ok(());
        for (number, &start) in starts.iter().enumerate() {
            let end = starts.get(number + 1).copied().unwrap_or(data.len());
            let timestamp = timestamp.filter(|_| number == 0);
            result = result.and(self.decode_picture(&data[start..end], timestamp, output));
        }
        result
    }

    fn reset(&mut self) {
        self.references = [None, None];
    }
}
