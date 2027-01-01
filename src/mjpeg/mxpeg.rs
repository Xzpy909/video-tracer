//! MxPEG of cameras by Mobotix. These are JPEG images where only some macroblocks are new, and a
//! comment says which.

use std::sync::Arc;

use super::{Decoder as Images, Facts, Image, Process, Target, number};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, Samples};
use crate::output::Output;

pub(crate) struct Decoder {
    images: Images,
    /// The header of the last image that had one.
    header: Option<Vec<u8>>,
    /// The macroblocks that were there at least once.
    known: Vec<u8>,
    /// Whether all were.
    is_complete: bool,
    is_damaged: bool,
}

/// Which macroblocks are new.
struct Changes {
    columns: usize,
    rows: usize,
    bits: Vec<u8>,
}

impl Changes {
    /// Reads a comment. Others have nothing of interest.
    fn read(data: &[u8]) -> Result<Option<Changes>> {
        if !data.starts_with(b"MXM") || data.len() <= 12 {
            return Ok(None);
        }
        let word = |at: usize| usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
        let (columns, rows) = (word(4), word(6));
        let bits = data[12..].get(..(columns * rows).div_ceil(8));
        Ok(Some(Changes {
            columns,
            rows,
            bits: bits.ok_or(Error::UnexpectedEnd)?.to_vec(),
        }))
    }
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            images: Images::new(),
            header: None,
            known: Vec::new(),
            is_complete: false,
            is_damaged: false,
        }
    }

    fn start(&mut self, facts: &mut Facts) -> Result<Image> {
        let header = self.header.as_ref();
        let header = header.ok_or(Error::Missing("the header of an image"))?;
        let target = Target::Frame(self.images.take_last());
        self.images
            .new_image(header, Process::BASELINE, target, facts)
    }

    /// Reads all segments. Returns which macroblocks are new, if it does not have all.
    fn read(
        &mut self,
        data: &[u8],
        image: &mut Option<Image>,
        facts: &mut Facts,
    ) -> Result<Option<Changes>> {
        let mut changes: Option<Changes> = None;
        let mut restart_interval = 0;
        let mut at = 0;
        loop {
            let next = data[at..]
                .windows(2)
                .position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff));
            let Some(next) = next else {
                return Ok(changes);
            };
            let marker = data[at + next + 1];
            at += next + 2;
            match marker {
                0xd9 => return Ok(changes),
                0xd8 if image.is_some() => return Ok(changes),
                0x01 | 0xd0..=0xd8 => continue,
                _ => {}
            }
            let size = data.get(at..at + 2).map(|size| number(size, 0));
            let segment = size.and_then(|size| data.get(at + 2..at + size.max(2)));
            let segment = segment.ok_or(Error::UnexpectedEnd)?;
            at += 2 + segment.len();
            match marker {
                0xc0 => {
                    if image.is_some() {
                        return Err(Error::Invalid("an image has two headers"));
                    }
                    self.header = Some(segment.to_vec());
                    *image = Some(self.start(facts)?);
                }
                0xc4 => self.images.read_codes(segment)?,
                0xdb => self.images.read_weights(segment)?,
                0xdd if segment.len() >= 2 => restart_interval = number(segment, 0),
                0xfe => {
                    if let Some(new) = Changes::read(segment)? {
                        self.add(&new);
                        changes = Some(new);
                    }
                }
                0xda => {
                    if image.is_none() {
                        if changes.is_none() {
                            return Err(Error::Missing("the header of an image"));
                        }
                        *image = Some(self.start(facts)?);
                    }
                    let Some(image) = image.as_mut() else {
                        continue;
                    };
                    let mut scan = image.read_scan_header(segment, &self.images)?;
                    if let Some(changes) = &changes {
                        let size = (image.width.div_ceil(16), image.height.div_ceil(16));
                        if size != (changes.columns, changes.rows) {
                            return Err(Error::Invalid("the number of macroblocks"));
                        }
                        scan.changed.clone_from(&changes.bits);
                    }
                    let tables = &self.images.tables;
                    let (size, result) =
                        image.read_scan(&scan, tables, restart_interval, &data[at..]);
                    at += size;
                    result?;
                }
                _ => {}
            }
        }
    }

    /// Remembers which macroblocks are known.
    fn add(&mut self, changes: &Changes) {
        if self.known.len() != changes.bits.len() {
            self.known = vec![0; changes.bits.len()];
        }
        for (known, bits) in self.known.iter_mut().zip(&changes.bits) {
            *known |= bits;
        }
        self.is_complete |= self.known.iter().all(|&known| known == 0xff);
    }
}

impl Format for Decoder {
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let facts = &mut Facts::new();
        let mut image = None;
        let result = self.read(data, &mut image, facts);
        // Some packets only have sound.
        let Some(image) = image else {
            return result.map(|_| ());
        };
        let is_key = matches!(result, Ok(None));
        self.is_complete |= is_key;
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let size = (image.width, image.height);
        let mut info = facts.info(size, image.missing(), self.is_damaged, timestamp);
        info.is_key = is_key;
        let picture = Arc::new(image.picture);
        self.images.last = Some(picture.clone());
        if self.is_complete {
            let samples = Samples::Bytes(picture);
            output.show(Frame { samples, info });
        }
        result.map(|_| ())
    }

    fn reset(&mut self) {
        self.images.last = None;
        self.known.clear();
        self.is_complete = false;
        self.is_damaged = false;
    }
}
