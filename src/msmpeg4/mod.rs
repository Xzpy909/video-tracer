//! What Microsoft made out of early drafts of MPEG-4: Microsoft MPEG-4 in three versions,
//! where the last one is also known as DivX 3, and then WMV1 and WMV2 (Windows Media
//! Video 7 and 8).
//!
//! Each version has shorter codes than the one before. The next one became VC-1, which has
//! many of their tables.

mod headers;
mod macroblocks;
mod predict;
#[cfg(test)]
pub(crate) mod random;
pub(crate) mod spatial;
mod spatial_tables;
mod tables;
mod transform;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::h263::render::filter;
use crate::output::Output;
use crate::picture::{Picture, check_size};

use headers::{Config, PictureHeader, State};
use macroblocks::{Macroblocks, Reader};

/// The versions in the order in which they came.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Version {
    V1,
    V2,
    V3,
    Wmv1,
    Wmv2,
}

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    match stream.is_empty() {
        true => Vec::new(),
        false => vec![0],
    }
}

#[cfg_attr(test, derive(Clone))]
pub(crate) struct Decoder {
    version: Version,
    size: Option<[usize; 2]>,
    config: Option<Config>,
    state: State,
    /// The last picture, and whether it is damaged.
    reference: Option<(Arc<Picture<u8>>, bool)>,
    macroblocks: Macroblocks,
}

impl Decoder {
    pub fn new(version: Version) -> Decoder {
        Decoder {
            version,
            size: None,
            config: None,
            state: State::default(),
            reference: None,
            macroblocks: Macroblocks::default(),
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        if self.size != Some([width, height]) {
            self.size = Some([width, height]);
            self.reference = None;
        }
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if self.version == Version::Wmv2 {
            self.config = Some(Config::read(config)?);
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        if self.version == Version::Wmv2 && self.config.is_none() {
            return Err(Error::Missing("the headers"));
        }
        check_size(size[0], size[1])?;
        let config = self.config.as_ref();
        let mut bits = BitReader::new(data);
        let header = PictureHeader::read(&mut bits, self.version, config, &mut self.state, size)?;
        let Some(header) = header else {
            // The last picture stays.
            return Ok(());
        };
        let reference = self.reference.as_ref();
        let mut picture = match reference {
            Some((reference, _)) => Picture::clone(reference),
            None if !header.is_key => return Err(Error::Missing("a frame to predict from")),
            None => {
                let [width, height] = size.map(|size| size.next_multiple_of(16));
                Picture::new(width, height, Default::default(), 3, 128)?
            }
        };
        let has_filter = config.is_some_and(|config| config.has_deblocking);
        let all = size.map(|size| size.div_ceil(16)).iter().product::<usize>();
        let (count, result) = if header.is_other_kind {
            let quant = header.quant;
            let scale = (2 * quant, (quant - 1) | 1);
            spatial::Reader::new(&mut bits, &mut picture, quant, scale, has_filter).read()
        } else {
            let mut reader = Reader {
                version: self.version,
                config,
                header: &header,
                size,
                reference: reference.map(|reference| &*reference.0),
                picture: &mut picture,
                known: &mut self.macroblocks,
                bits: &mut bits,
            };
            reader.read()
        };
        if header.is_key && result.is_ok() {
            self.state.finish(&mut bits, self.version);
        }
        #[cfg(test)]
        random::end_picture(bits.position());
        if count == 0 {
            return result;
        }
        if has_filter && !header.is_other_kind {
            let columns = size[0].div_ceil(16);
            filter(&mut picture, columns, &self.macroblocks.quants, |quant| {
                quant
            });
        }

        let mut info = FrameInfo::new(size[0], size[1], timestamp);
        info.is_key = header.is_key;
        info.missing_macroblocks = all - count;
        let was_damaged = !header.is_key && reference.is_some_and(|reference| reference.1);
        info.is_damaged = result.is_err() || was_damaged;
        let picture = Arc::new(picture);
        self.reference = Some((picture.clone(), info.is_damaged));
        output.show(Frame {
            samples: Samples::Bytes(picture),
            info,
        });
        result
    }

    fn reset(&mut self) {
        self.reference = None;
    }
}
