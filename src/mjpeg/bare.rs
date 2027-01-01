//! JPEG images without their headers, because all of them have the same: SP5X of cameras with
//! chips by Sunplus, and AMV of small media players.

use std::sync::Arc;

use super::{Decoder as Images, Facts, Process, Target, turn};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, Samples};
use crate::output::Output;

/// The weights for luma, and for Cb and Cr.
#[rustfmt::skip]
pub(super) const WEIGHTS: [[u16; 64]; 2] = [
    [
        13,  9, 10, 11, 10,  8, 13, 11, 10, 11, 14, 14, 13, 15, 19, 32,
        21, 19, 18, 18, 19, 39, 28, 30, 23, 32, 46, 41, 49, 48, 46, 41,
        45, 44, 51, 58, 74, 62, 51, 54, 70, 55, 44, 45, 64, 87, 65, 70,
        76, 78, 82, 83, 82, 50, 62, 90, 97, 90, 80, 96, 74, 81, 82, 79,
    ],
    [
        14, 14, 14, 19, 17, 19, 38, 21, 21, 38, 79, 53, 45, 53, 79, 79,
        79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79,
        79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79,
        79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79,
    ],
];

pub(crate) struct Decoder {
    is_amv: bool,
    size: Option<(usize, usize)>,
    images: Images,
}

impl Decoder {
    pub fn new(is_amv: bool) -> Decoder {
        let mut images = Images::new();
        images.weights = [Some(WEIGHTS[0]), Some(WEIGHTS[1]), None, None];
        Decoder {
            is_amv,
            size: None,
            images,
        }
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let size = self.size.ok_or(Error::Missing("the size of the video"))?;
        let too_large = Error::Unsupported("a picture this large");
        let sizes = [size.1, size.0].map(|size| u16::try_from(size).map_err(|_| too_large));
        let [[a, b], [c, d]] = [sizes[0]?.to_be_bytes(), sizes[1]?.to_be_bytes()];
        // What the headers of a JPEG image would have.
        let image_header = [8, a, b, c, d, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1];
        let scan_header = [3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0];
        let facts = &mut Facts::new();
        let target = Target::Frame(self.images.take_last());
        let mut image = self
            .images
            .new_image(&image_header, Process::BASELINE, target, facts)?;
        let scan = image.read_scan_header(&scan_header, &self.images)?;
        let tables = &self.images.tables;
        let result = if self.is_amv {
            // These still have the markers for the start and the end.
            let data = data.get(2..data.len().max(4) - 2);
            image
                .read_scan(&scan, tables, 0, data.unwrap_or_default())
                .1
        } else {
            let data = data.get(14..).ok_or(Error::UnexpectedEnd);
            data.and_then(|data| image.read_plain_scan(&scan, tables, data))
        };
        let info = facts.info(size, image.missing(), result.is_err(), timestamp);
        let picture = Arc::new(image.picture);
        self.images.last = Some(picture.clone());
        let samples = Samples::Bytes(match self.is_amv {
            // The last row comes first.
            true => Arc::new(turn(&picture, size.1)),
            false => picture,
        });
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.images.last = None;
    }
}
