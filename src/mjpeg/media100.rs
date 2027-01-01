//! Media 100 (or Media 100i), for television studios. Each frame has two fields, and these are
//! JPEG images without the usual headers.

use std::sync::Arc;

use super::{Decoder as Images, Facts, Process, Target};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::picture::Picture;

pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    images: Images,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            size: None,
            images: Images::new(),
        }
    }
}

/// One of the two parts of a packet.
struct Field<'a> {
    /// The weights for luma, and for Cb and Cr.
    weights: [[u16; 64]; 2],
    /// Nothing but codes.
    data: &'a [u8],
}

/// Takes a field from the front of the data.
fn take_field<'a>(data: &mut &'a [u8]) -> Result<Field<'a>> {
    /// Both tables have four bytes for each weight.
    const TABLES: usize = 2 * 64 * 4;
    // First comes a number that is not needed, and after the tables another one.
    let header = data.split_first_chunk::<{ 4 + TABLES + 8 }>();
    let (header, rest) = header.ok_or(Error::UnexpectedEnd)?;
    let (numbers, _) = header.as_chunks::<4>();
    let numbers: Vec<_> = numbers.iter().map(|&n| u32::from_be_bytes(n)).collect();
    // The size counts in steps of four bytes too. The other half means something else.
    let size = 4 * (numbers[130] & 0xffff) as usize;
    let (field, rest) = rest.split_at(size.min(rest.len()));
    *data = rest;
    let weights = [1, 65].map(|start| std::array::from_fn(|i| numbers[start + i] as u16 & 0xff));
    Ok(Field {
        weights,
        data: field,
    })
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
        let (width, height) = self.size.ok_or(Error::Missing("the size of the video"))?;
        let too_large = Error::Unsupported("a picture this large");
        let size = [height / 2, width].map(|size| u16::try_from(size).map_err(|_| too_large));
        let [[a, b], [c, d]] = [size[0]?.to_be_bytes(), size[1]?.to_be_bytes()];
        // What the headers of a JPEG image would have.
        let image_header = [8, a, b, c, d, 3, 1, 0x21, 0, 2, 0x11, 1, 3, 0x11, 1];
        let scan_header = [3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0];

        let mut rest = data;
        let fields = [take_field(&mut rest), take_field(&mut rest)];
        let mut result = Ok(());
        let mut missing = 0;
        let mut picture: Option<Picture<u8>> = self.images.take_last();
        for (index, field) in fields.into_iter().enumerate() {
            let target = match (index, picture.take()) {
                (1, Some(picture)) => Target::Second(1, picture),
                (_, picture) => Target::First(picture),
            };
            let facts = &mut Facts::default();
            let mut image =
                self.images
                    .new_image(&image_header, Process::BASELINE, target, facts)?;
            let read = field.and_then(|field| {
                let [luma, chroma] = field.weights;
                self.images.weights = [Some(luma), Some(chroma), None, None];
                let scan = image.read_scan_header(&scan_header, &self.images)?;
                image.read_plain_scan(&scan, &self.images.tables, field.data)
            });
            missing += image.missing();
            result = result.and(read);
            picture = Some(image.picture);
        }
        let picture = Arc::new(picture.unwrap());
        self.images.last = Some(picture.clone());
        let mut info = FrameInfo::new(width, height / 2 * 2, timestamp);
        // Black is 16 in real files, as television has it.
        info.color = Color {
            matrix: 6,
            full_range: Some(false),
            ..Color::default()
        };
        info.interlaced = Some(FieldOrder::TopFirst);
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.images.last = None;
    }
}
