//! Motion JPEG of small media players with chips by SigmaTel, in files `.smv`. Each image has
//! several pictures, one below the other.

use std::sync::Arc;

use super::{Decoder as Images, part};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, Samples};
use crate::output::Output;

pub(crate) struct Decoder {
    /// How many pictures there are in an image.
    count: Option<usize>,
    images: Images,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            count: None,
            images: Images::new(),
        }
    }
}

impl Format for Decoder {
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        let count = config.first_chunk().ok_or(Error::UnexpectedEnd)?;
        self.count = Some(u32::from_le_bytes(*count) as usize);
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let count = self.count.ok_or(Error::Missing("the number of pictures"))?;
        let (frame, result) = self.images.decode_frame(data, timestamp)?;
        let Samples::Bytes(all) = &frame.samples else {
            return result;
        };
        let height = frame.info.height.checked_div(count).unwrap_or(0);
        if height == 0 {
            return Err(Error::Invalid("the number of pictures in an image"));
        }
        for index in 0..count {
            let mut info = frame.info.clone();
            info.height = height;
            if index > 0 {
                info.timestamp = None;
            }
            let samples = Samples::Bytes(Arc::new(part(all, index * height, height)));
            output.show(Frame { samples, info });
        }
        result
    }

    fn reset(&mut self) {
        self.images.last = None;
    }
}
