//! Motion JPEG format B of QuickTime. Each field has a header that says where the tables and the
//! codes are, and there are no markers.

use std::sync::Arc;

use super::{Decoder as Images, Facts, Process, Target, number};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{FieldOrder, Frame, Samples};
use crate::output::Output;

/// The numbers in the header of a field.
const NUMBERS: usize = 10;

pub(crate) struct Decoder {
    images: Images,
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder {
            images: Images::new(),
        }
    }
}

/// One of the images in a packet.
struct Field<'a> {
    data: &'a [u8],
    /// The size, and where the parts are. Those that are missing have 0.
    numbers: [usize; NUMBERS],
}

impl<'a> Field<'a> {
    fn new(data: &'a [u8]) -> Result<Field<'a>> {
        let header = data.first_chunk::<{ 4 * NUMBERS }>();
        let header = header.ok_or(Error::UnexpectedEnd)?;
        if header[4..8] != *b"mjpg" {
            return Err(Error::Invalid("the header of a field"));
        }
        let numbers = header.as_chunks().0.iter();
        let numbers: Vec<_> = numbers.map(|&n| u32::from_be_bytes(n) as usize).collect();
        Ok(Field {
            data,
            numbers: numbers.try_into().unwrap(),
        })
    }

    /// A part that starts with its size.
    fn segment(&self, index: usize) -> Result<Option<&'a [u8]>> {
        let at = self.numbers[index];
        let Some(rest) = self.data.get(at..).filter(|rest| at > 0 && rest.len() > 2) else {
            return Ok(None);
        };
        let segment = rest.get(2..number(rest, 0).max(2));
        segment.map(Some).ok_or(Error::UnexpectedEnd)
    }

    fn weights(&self) -> Result<Option<&'a [u8]>> {
        self.segment(5)
    }

    fn codes(&self) -> Result<Option<&'a [u8]>> {
        self.segment(6)
    }

    fn image(&self) -> Result<&'a [u8]> {
        self.segment(7)?
            .ok_or(Error::Missing("the header of an image"))
    }

    fn scan(&self) -> Result<&'a [u8]> {
        self.segment(8)?
            .ok_or(Error::Missing("the header of a scan"))
    }

    /// The codes of the coefficients.
    fn coefficients(&self) -> Result<&'a [u8]> {
        let end = self.numbers[8].saturating_add(self.numbers[2]);
        let end = end.min(self.data.len());
        let data = self.data.get(self.numbers[9]..end);
        data.ok_or(Error::UnexpectedEnd)
    }
}

impl Images {
    fn read_field(
        &mut self,
        field: &Field,
        target: Target,
        facts: &mut Facts,
    ) -> Result<(super::Image, Result<()>)> {
        if let Some(segment) = field.weights()? {
            self.read_weights(segment)?;
        }
        if let Some(segment) = field.codes()? {
            self.read_codes(segment)?;
        }
        let mut image = self.new_image(field.image()?, Process::BASELINE, target, facts)?;
        let result = (field.scan())
            .and_then(|header| image.read_scan_header(header, self))
            .and_then(|scan| image.read_plain_scan(&scan, &self.tables, field.coefficients()?));
        Ok((image, result))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.images.set_size(width, height);
    }

    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let facts = &mut Facts::new();
        let first = Field::new(data)?;
        let header = first.image()?;
        if header.len() < 6 {
            return Err(Error::UnexpectedEnd);
        }
        let next = first.numbers[4];
        let has_fields = next > 0 && self.images.are_fields(number(header, 1));
        let second = data.get(next..).filter(|_| has_fields).map(Field::new);
        let last = self.images.take_last();
        let target = match has_fields {
            true => Target::First(last),
            false => Target::Frame(last),
        };
        let (mut image, mut result) = self.images.read_field(&first, target, facts)?;
        let (mut size, mut missing) = ((image.width, image.height), image.missing());
        if let Some(second) = second {
            size.1 *= 2;
            let (columns, rows) = (image.columns, image.rows);
            let target = Target::Second(1, image.picture);
            let (second, read) = self.images.read_field(&second?, target, facts)?;
            if (second.columns, second.rows) != (columns, rows) {
                return Err(Error::Invalid("the fields of a frame are not alike"));
            }
            missing += second.missing();
            result = result.and(read);
            image = second;
        }
        let mut info = facts.info(size, missing, result.is_err(), timestamp);
        info.interlaced = has_fields.then_some(FieldOrder::TopFirst);
        let picture = Arc::new(image.picture);
        self.images.last = Some(picture.clone());
        let samples = Samples::Bytes(picture);
        output.show(Frame { samples, info });
        result
    }

    fn reset(&mut self) {
        self.images.last = None;
    }
}
