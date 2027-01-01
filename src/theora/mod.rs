//! Theora, a free format that was made out of VP3, VP3 itself, and VP4, which came after it.
//!
//! VP3 has no headers and another start of each picture. Its tables are always the same, and
//! everything else is as in Theora. VP4 has other codes for nearly everything, and makes the edges
//! of blocks smoother in the last picture where a block is taken from, not in the new one.

mod blocks;
mod headers;
#[cfg(test)]
mod random;
mod render;
mod tokens;
mod vp3;
mod vp4;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Frame, FrameInfo, Samples};
use crate::output::Output;
use crate::parallel;
use crate::picture::{Picture, Plane};

use blocks::Layout;
use headers::{Info, Tables};
use render::Job;
pub(crate) use render::{filter_across, filter_down, transform};

/// There are no raw streams, so this is one packet.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    if stream.is_empty() {
        Vec::new()
    } else {
        vec![0]
    }
}

/// A picture that others are predicted from. Its first row is at the bottom.
#[derive(Clone)]
struct Reference {
    picture: Arc<Picture<u8>>,
    is_damaged: bool,
}

pub(crate) struct Decoder {
    threads: usize,
    /// VP4 is one kind of VP3 here.
    is_vp3: bool,
    is_vp4: bool,
    /// The first header, and what follows from it.
    info: Option<(Info, Layout)>,
    tables: Option<Tables>,
    /// The last picture and the last key frame.
    references: Option<[Reference; 2]>,
}

/// Finds the three headers in what containers have.
fn split_headers(config: &[u8]) -> Result<Vec<&[u8]>> {
    let mut headers = Vec::with_capacity(3);
    let mut rest = config;
    // MKV has their number less one, and then the sizes of the first two as sums of bytes.
    if let [2, sizes @ ..] = config {
        rest = sizes;
        let mut lengths = [0; 2];
        for length in &mut lengths {
            loop {
                let (&byte, others) = rest.split_first().ok_or(Error::UnexpectedEnd)?;
                rest = others;
                *length += usize::from(byte);
                if byte < 255 {
                    break;
                }
            }
        }
        for length in lengths {
            let (header, others) = rest.split_at_checked(length).ok_or(Error::UnexpectedEnd)?;
            headers.push(header);
            rest = others;
        }
        headers.push(rest);
        return Ok(headers);
    }
    // Others have the size before each one.
    while let Some((size, others)) = rest.split_first_chunk() {
        let size = usize::from(u16::from_be_bytes(*size));
        let (header, others) = others.split_at_checked(size).ok_or(Error::UnexpectedEnd)?;
        headers.push(header);
        rest = others;
    }
    Ok(headers)
}

/// Reads whether a picture is a key frame, and its qualities.
fn read_start(bits: &mut BitReader) -> Result<(bool, Vec<usize>)> {
    bits.skip(1); // This is not a header.
    let is_key = !bits.flag();
    let mut qualities = vec![bits.take(6) as usize];
    while qualities.len() < 3 && bits.flag() {
        qualities.push(bits.take(6) as usize);
    }
    if is_key && bits.take(3) > 0 {
        return Err(Error::Unsupported("this kind of key frame"));
    }
    Ok((is_key, qualities))
}

/// The same for VP3.
fn read_vp3_start(bits: &mut BitReader, info: &Info) -> Result<(bool, Vec<usize>)> {
    let is_key = !bits.flag();
    bits.skip(1);
    let quality = bits.take(6) as usize;
    if is_key {
        bits.skip(8); // the size, which is usually 0
        match (bits.take(5), info.is_vp4) {
            (0 | 1, false) | (3, true) => {}
            _ => return Err(Error::Unsupported("this version of VP3 or VP4")),
        }
        if bits.flag() {
            return Err(Error::Unsupported("this kind of key frame"));
        }
        bits.skip(2);
        if info.is_vp4 {
            let size = [0; 2].map(|_| 16 * bits.take(8) as usize);
            if size != [info.coded_height, info.coded_width] {
                return Err(Error::Invalid("the size of the picture"));
            }
            // How much larger it is shown, and two bits that are always 0.
            bits.skip(18);
        }
    }
    Ok((is_key, vec![quality]))
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            is_vp3: false,
            is_vp4: false,
            info: None,
            tables: None,
            references: None,
        }
    }

    pub fn vp3(threads: usize) -> Decoder {
        Decoder {
            is_vp3: true,
            tables: Some(Tables::for_vp3()),
            ..Decoder::new(threads)
        }
    }

    pub fn vp4(threads: usize) -> Decoder {
        Decoder {
            is_vp3: true,
            is_vp4: true,
            tables: Some(Tables::for_vp4()),
            ..Decoder::new(threads)
        }
    }

    fn read_header(&mut self, header: &[u8]) -> Result<()> {
        let Some((&[kind, ref name @ ..], data)) = header.split_first_chunk::<7>() else {
            return Err(Error::UnexpectedEnd);
        };
        if name != b"theora" {
            return Err(Error::Invalid("the name in a header"));
        }
        match kind {
            0x80 => {
                let info = Info::new(data)?;
                let layout = Layout::new(&info);
                self.info = Some((info, layout));
                self.references = None;
            }
            0x82 => self.tables = Some(Tables::new(data)?),
            // Comments, and what may come later.
            _ => {}
        }
        Ok(())
    }

    /// Decodes a picture and keeps it. The result tells whether all of it was there.
    fn decode_picture(&mut self, data: &[u8]) -> Result<(bool, Result<()>)> {
        let missing = match self.is_vp3 {
            true => "the size",
            false => "the headers",
        };
        let (info, layout) = self.info.as_ref().ok_or(Error::Missing(missing))?;
        let tables = self.tables.as_ref().ok_or(Error::Missing("the headers"))?;
        let mut bits = BitReader::new(data);
        let bits = &mut bits;
        let (is_key, qualities) = match self.is_vp3 {
            true => read_vp3_start(bits, info)?,
            false => read_start(bits)?,
        };
        if !is_key && self.references.is_none() {
            return Err(Error::Missing("the key frame"));
        }
        let mut planes = blocks::read_coded(bits, layout, is_key)?;
        if !is_key {
            blocks::read_predictions(bits, layout, &mut planes)?;
        }
        blocks::read_qualities(bits, layout, qualities.len(), &mut planes)?;
        let (tokens, result) = match self.is_vp4 {
            true => tokens::read_blocks(bits, &tables.codes, &mut planes),
            false => tokens::read(bits, &tables.codes, &mut planes),
        };

        let references = self.references.as_ref().filter(|_| !is_key);
        let mut picture = match references {
            // Blocks that are not coded stay.
            Some([last, _]) => Picture::clone(&last.picture),
            None => Picture::new(info.coded_width, info.coded_height, info.chroma, 3, 0)?,
        };
        if self.is_vp4 {
            let mut last = [0; 4];
            for (blocks, layout) in planes.iter_mut().zip(&layout.planes) {
                blocks::predict_dc_nearby(blocks, layout, &mut last);
            }
        }
        let factors: Vec<_> = qualities.iter().map(|&q| &tables.factors[q]).collect();
        let jobs: Vec<(usize, &mut Plane<u8>, _)> = picture
            .planes
            .iter_mut()
            .zip(&mut planes)
            .enumerate()
            .map(|(index, (plane, blocks))| (index, plane, blocks))
            .collect();
        parallel::for_each(self.threads, jobs, |(index, plane, blocks)| {
            let layout = &layout.planes[index];
            if !self.is_vp4 {
                blocks::predict_dc(&mut blocks.blocks, layout.width);
            }
            let job = Job {
                layout,
                blocks,
                tokens: &tokens[index],
                factors: &factors,
                index,
                references: references
                    .map(|both| both.each_ref().map(|other| &other.picture.planes[index])),
                is_vp4: self.is_vp4,
                limit: tables.limits[qualities[0]].into(),
            };
            render::render(&job, plane);
        });

        let was_damaged = references.is_some_and(|both| both.iter().any(|other| other.is_damaged));
        let last = Reference {
            picture: Arc::new(picture),
            is_damaged: was_damaged || result.is_err(),
        };
        let golden = match references {
            Some([_, golden]) => golden.clone(),
            None => last.clone(),
        };
        self.references = Some([last, golden]);
        Ok((is_key, result))
    }

    /// The visible part of the last picture, with the first row at the top.
    fn visible(&self) -> Result<Option<Picture<u8>>> {
        let (Some((info, _)), Some([last, _])) = (&self.info, &self.references) else {
            return Ok(None);
        };
        let planes = last
            .picture
            .planes
            .iter()
            .enumerate()
            .map(|(index, plane)| {
                let (x, y) = info.chroma.shifts(index);
                let (width, height) = (info.width.div_ceil(1 << x), info.height.div_ceil(1 << y));
                let mut samples = Vec::with_capacity(width * height);
                let rows = plane.samples.rchunks_exact(plane.width);
                for row in rows.skip(info.top >> y).take(height) {
                    samples.extend_from_slice(&row[info.left >> x..][..width]);
                }
                Plane {
                    samples,
                    width,
                    height,
                }
            });
        Ok(Some(Picture {
            chroma: info.chroma,
            planes: planes.collect(),
        }))
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        let is_same = |info: &Info| (info.width, info.height) == (width, height);
        if !self.is_vp3 || self.info.as_ref().is_some_and(|(info, _)| is_same(info)) {
            return;
        }
        self.info = Info::for_vp3(width, height, self.is_vp4).ok().map(|info| {
            let layout = Layout::new(&info);
            (info, layout)
        });
        self.references = None;
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        if self.is_vp3 {
            return Ok(());
        }
        for header in split_headers(config)? {
            self.read_header(header)?;
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        match data.first() {
            // The last picture is shown for longer.
            None => return Ok(()),
            Some(0x80..) if !self.is_vp3 => return self.read_header(data),
            Some(_) => {}
        }
        let decoded = self.decode_picture(data);
        if let (Err(_), Some([last, _])) = (&decoded, &mut self.references) {
            // The next ones miss what was in this one.
            last.is_damaged = true;
        }
        let (is_key, result) = decoded?;
        if let (Some(picture), Some((info, _)), Some([last, _])) =
            (self.visible()?, &self.info, &self.references)
        {
            let mut frame = FrameInfo::new(info.width, info.height, timestamp);
            frame.pixel_aspect = info.pixel_aspect;
            frame.color = info.color;
            frame.is_key = is_key;
            frame.is_damaged = last.is_damaged;
            output.show(Frame {
                samples: Samples::Bytes(Arc::new(picture)),
                info: frame,
            });
        }
        result
    }

    fn reset(&mut self) {
        self.references = None;
    }
}
