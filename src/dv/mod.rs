//! DV, from camcorders and professional recorders: DV and DVCAM (IEC 61834), DVCPRO and
//! DVCPRO50 (ITU-R BT.1618, SMPTE ST 314) and DVCPRO HD (ITU-R BT.1620, SMPTE ST 370).
//!
//! Every frame stands alone and has the same size. It consists of segments with five
//! macroblocks from different places. Each block has a fixed area for its codes. What
//! does not fit goes to where other blocks of the macroblock have left space, and then to
//! where other macroblocks of the segment have.

mod layout;
#[cfg(test)]
mod random;
mod tables;

use std::sync::Arc;

use crate::bits::BitReader;
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::frame::{Color, FieldOrder, Frame, FrameInfo, Samples, reduce};
use crate::idct;
use crate::output::Output;
use crate::parallel;
use crate::picture::{ChromaFormat, Picture};
use crate::scan::ZIGZAG;
use crate::vlc::Vlc;

use layout::{BLOCK, Kind, MACROBLOCKS, Segment};

/// The most blocks in a macroblock.
const MOST_BLOCKS: usize = 8;

/// Where each frame of a raw stream starts.
pub(crate) fn packet_starts(stream: &[u8]) -> Vec<usize> {
    // The header at the start of a sequence, if it is the first of a frame.
    let is_start = |data: &[u8]| matches!(data, [0x1f, sequence, 0, kind, ..] if sequence >> 4 == 0 && kind & 0x7f == 0x3f);
    let mut starts = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let data = &stream[at..];
        if !is_start(data) {
            // After damage, look for the next one.
            at += 1;
            continue;
        }
        starts.push(at);
        at += Kind::find(data).map_or(BLOCK, |kind| kind.bytes());
    }
    if starts.is_empty() && !stream.is_empty() {
        starts.push(0);
    }
    starts
}

/// Bits that blocks have left for others.
#[derive(Default)]
struct Pool {
    bytes: Vec<u8>,
    count: usize,
}

impl Pool {
    fn clear(&mut self) {
        self.bytes.clear();
        self.count = 0;
    }

    /// Takes all bits up to a place.
    fn append(&mut self, bits: &mut BitReader, end: usize) {
        while bits.position() < end {
            // Fill the last byte first.
            let free = 8 - self.count % 8;
            if free == 8 {
                self.bytes.push(0);
            }
            let count = free.min(end - bits.position());
            let value = bits.take(count as u32) as u8;
            *self.bytes.last_mut().unwrap() |= value << (free - count);
            self.count += count;
        }
    }
}

/// The start of a code whose other bits are somewhere else.
#[derive(Clone, Copy, Default)]
struct Start {
    bits: u32,
    count: u32,
}

/// A block whose coefficients are being read.
struct Reader<'a> {
    /// The place of the last coefficient. From 64 on, the block has ended.
    at: usize,
    start: Start,
    order: &'static [u8; 64],
    steps: &'a [u32; 64],
}

impl Reader<'_> {
    fn is_finished(&self) -> bool {
        self.at >= 64
    }

    /// Reads coefficients up to the end of the block or of the data.
    #[inline(always)]
    fn read(
        &mut self,
        codes: &Vlc,
        bits: &mut BitReader,
        end: usize,
        block: &mut idct::Block,
    ) -> Result<()> {
        if self.start.count > 0 {
            // Put both parts of the code together.
            let Start { bits: start, count } = self.start;
            let left = (end - bits.position()).min((32 - count) as usize) as u32;
            let word = (start << (32 - count)) | (bits.peek(left) << (32 - count - left));
            let bytes = word.to_be_bytes();
            let mut whole = BitReader::new(&bytes);
            let code = codes.read(&mut whole)?;
            let length = whole.position() as u32;
            if length > count + left {
                bits.skip(left);
                let count = count + left;
                self.start = Start {
                    bits: word >> (32 - count),
                    count,
                };
                return Ok(());
            }
            bits.skip(length - count);
            self.start = Start::default();
            self.add(code, block)?;
        }
        while !self.is_finished() {
            let before = bits.position();
            let code = codes.read(bits)?;
            if bits.position() > end {
                let count = (end - before) as u32;
                bits.back_to(before);
                self.start = Start {
                    bits: bits.take(count),
                    count,
                };
                return Ok(());
            }
            self.add(code, block)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn add(&mut self, code: u16, block: &mut idct::Block) -> Result<()> {
        self.at += usize::from(code >> 9) + 1;
        if self.is_finished() {
            // The code for the end goes much further.
            return match self.at > usize::from(tables::END) {
                true => Ok(()),
                false => Err(Error::Invalid("too many coefficients")),
            };
        }
        let value = u32::from(code >> 1 & 0xff).wrapping_mul(self.steps[self.at]);
        let value = value as i32;
        let value = if code & 1 != 0 {
            value.wrapping_neg()
        } else {
            value
        };
        let value = value.wrapping_add(1 << 13) >> 14;
        block[usize::from(self.order[self.at])] = value as i16;
        Ok(())
    }
}

/// What to multiply coefficients with, for one kind of video.
struct Steps {
    kind: Kind,
    /// For high definition: luma and chroma, 4 classes of blocks and 16 quantizers.
    /// Otherwise: the last class or another one, 2 kinds of transforms and 22 quantizers.
    tables: Vec<[u32; 64]>,
}

impl Steps {
    fn new(kind: Kind) -> Steps {
        let mut tables = Vec::new();
        if let Some(weights) = kind.weights() {
            for weights in weights {
                for class in 0..4 {
                    for step in tables::HD_STEPS {
                        tables
                            .push(weights.map(|weight| (step << (class + 9)) * u32::from(weight)));
                    }
                }
            }
            return Steps { kind, tables };
        }
        for shift in 1..3 {
            for weights in [&tables::WEIGHTS, &tables::FIELD_WEIGHTS] {
                for steps in tables::STEPS {
                    tables.push(std::array::from_fn(|i| {
                        let group = tables::GROUPS.iter().position(|&end| i < end).unwrap();
                        u32::from(weights[i]) << (steps[group] + shift)
                    }));
                }
            }
        }
        Steps { kind, tables }
    }

    fn find(&self, block: usize, class: usize, quantizer: usize, by_fields: bool) -> &[u32; 64] {
        let index = match self.kind.is_hd() {
            true => 64 * usize::from(block >= 4) + 16 * class + quantizer,
            false => {
                let offset = tables::CLASS_OFFSETS[class];
                44 * usize::from(class == 3) + 22 * usize::from(by_fields) + quantizer + offset
            }
        };
        &self.tables[index]
    }
}

/// The samples of a segment before they get to their places.
#[derive(Clone)]
struct Decoded {
    blocks: [[[u8; 64]; MOST_BLOCKS]; MACROBLOCKS],
    /// Whether the rows of a macroblock come from one field and then from the other.
    by_fields: [bool; MACROBLOCKS],
    is_lost: [bool; MACROBLOCKS],
    error: Option<Error>,
}

/// Decodes a segment.
fn decode_segment(data: &[u8], steps: &Steps, codes: &Vlc) -> Decoded {
    let kind = steps.kind;
    let mut decoded = Decoded {
        blocks: [[[0; 64]; MOST_BLOCKS]; MACROBLOCKS],
        by_fields: [false; MACROBLOCKS],
        is_lost: [false; MACROBLOCKS],
        error: None,
    };
    let mut blocks = [[[0; 64]; MOST_BLOCKS]; MACROBLOCKS];
    let mut readers = Vec::with_capacity(MACROBLOCKS * MOST_BLOCKS);
    let mut pool = Pool::default();
    let mut rest = Pool::default();
    // After an error nobody knows whose bits come next.
    let mut result = Ok(());
    for (number, data) in data.as_chunks::<BLOCK>().0.iter().enumerate() {
        let quantizer = usize::from(data[3] & 15);
        let mut data = &data[4..];
        pool.clear();
        let mut own_result = Ok(());
        let first = readers.len();
        for (index, block) in blocks[number][..kind.blocks()].iter_mut().enumerate() {
            let size = kind.block_size(index);
            let mut bits = BitReader::new(&data[..size]);
            data = &data[size..];
            let dc = bits.take_signed(9);
            let by_fields = bits.flag();
            let class = bits.take(2) as usize;
            if index == 0 {
                decoded.by_fields[number] = kind.is_hd() && by_fields;
                // This value stands for an error.
                decoded.is_lost[number] = dc == -256;
            }
            let has_field_rows = by_fields && !kind.is_hd();
            // Gray is 0 in the stream, but 128 in the picture.
            block[0] = (4 * dc + 1024) as i16;
            let mut reader = Reader {
                at: 0,
                start: Start::default(),
                order: if has_field_rows {
                    &tables::FIELD_ORDER
                } else {
                    &ZIGZAG
                },
                steps: steps.find(index, class, quantizer, by_fields),
            };
            let read = reader.read(codes, &mut bits, 8 * size, block);
            own_result = own_result.and(read);
            if reader.is_finished() {
                pool.append(&mut bits, 8 * size);
            }
            readers.push((has_field_rows, reader));
        }
        if own_result.is_ok() {
            let mut bits = BitReader::new(&pool.bytes);
            let readers = &mut readers[first..];
            for ((_, reader), block) in readers.iter_mut().zip(&mut blocks[number]) {
                if own_result.is_ok() && !reader.is_finished() {
                    own_result = reader.read(codes, &mut bits, pool.count, block);
                }
            }
            if readers.iter().all(|(_, reader)| reader.is_finished()) {
                rest.append(&mut bits, pool.count);
            }
        }
        result = result.and(own_result);
    }
    let mut bits = BitReader::new(&rest.bytes);
    for (number, (_, reader)) in readers.iter_mut().enumerate() {
        if result.is_ok() && !reader.is_finished() {
            let block = &mut blocks[number / kind.blocks()][number % kind.blocks()];
            result = reader.read(codes, &mut bits, rest.count, block);
        }
    }
    decoded.error = result.err();

    for (number, (has_field_rows, _)) in readers.iter().enumerate() {
        let (macroblock, index) = (number / kind.blocks(), number % kind.blocks());
        let block = &mut blocks[macroblock][index];
        match has_field_rows {
            true => idct::fields_2_4_8(block),
            false => idct::simple(block),
        }
        idct::put(block, &mut decoded.blocks[macroblock][index], 8);
    }
    decoded
}

/// Puts rows of a block into a plane.
struct Target<'a> {
    picture: &'a mut Picture<u8>,
}

impl Target<'_> {
    /// `step` is the distance between the lines.
    fn put(&mut self, plane: usize, (x, y): (usize, usize), step: usize, rows: &[u8]) {
        let plane = &mut self.picture.planes[plane];
        let start = y * plane.width + x;
        let lines = plane.samples[start..].chunks_mut(step * plane.width);
        for (line, row) in lines.zip(rows.as_chunks::<8>().0) {
            line[..8].copy_from_slice(row);
        }
    }

    /// Puts four blocks into a square, or two of them on top of each other.
    fn put_square(
        &mut self,
        plane: usize,
        (x, y): (usize, usize),
        by_fields: bool,
        blocks: &[[u8; 64]],
    ) {
        let across = blocks.len() / 2;
        let (step, down) = if by_fields { (2, 1) } else { (1, 8) };
        for (number, block) in blocks.iter().enumerate() {
            let place = (x + 8 * (number % across), y + down * (number / across));
            self.put(plane, place, step, block);
        }
    }

    /// Puts blocks next to each other.
    fn put_row(&mut self, plane: usize, (x, y): (usize, usize), blocks: &[[u8; 64]]) {
        for (number, block) in blocks.iter().enumerate() {
            self.put(plane, (x + 8 * number, y), 1, block);
        }
    }

    /// Puts blocks from one field and then from the other into 8 lines. The second half
    /// of each block goes to the right.
    fn put_row_by_fields(&mut self, plane: usize, (x, y): (usize, usize), blocks: &[[u8; 64]]) {
        let across = blocks.len() / 2;
        for (number, block) in blocks.iter().enumerate() {
            let (x, y) = (x + 8 * (number % across), y + number / across);
            self.put(plane, (x, y), 2, &block[..32]);
            self.put(plane, (x + 8 * across, y), 2, &block[32..]);
        }
    }

    /// Puts a macroblock to its place, which is in units of 8 luma samples.
    fn put_macroblock(
        &mut self,
        kind: Kind,
        (x, y): (usize, usize),
        by_fields: bool,
        blocks: &[[u8; 64]; MOST_BLOCKS],
    ) {
        let place = (8 * x, 8 * y);
        let (x_shift, y_shift) = kind.chroma().shifts(1);
        let chroma_place = (place.0 >> x_shift, place.1 >> y_shift);
        if kind.is_hd() {
            // The last lines of the picture are only half as many.
            let is_low = 8 * y + 8 == kind.size().1;
            let areas = [
                (0, place, &blocks[..4]),
                (2, chroma_place, &blocks[4..6]),
                (1, chroma_place, &blocks[6..]),
            ];
            for (plane, place, blocks) in areas {
                match (is_low, by_fields) {
                    (false, _) => self.put_square(plane, place, by_fields, blocks),
                    (true, false) => self.put_row(plane, place, blocks),
                    (true, true) => self.put_row_by_fields(plane, place, blocks),
                }
            }
            return;
        }
        let is_narrow = kind.chroma() == ChromaFormat::Yuv411 && place.0 == 704;
        match kind.chroma() {
            // There are two blocks without any use.
            ChromaFormat::Yuv422 => self.put_row(0, place, &[blocks[0], blocks[2]]),
            ChromaFormat::Yuv411 if !is_narrow => self.put_row(0, place, &blocks[..4]),
            _ => self.put_square(0, place, false, &blocks[..4]),
        }
        for (plane, block) in [(2, &blocks[4]), (1, &blocks[5])] {
            if !is_narrow {
                self.put(plane, chroma_place, 1, block);
                continue;
            }
            // At the edge there is only half of the width, but twice the height.
            let plane = &mut self.picture.planes[plane];
            let start = chroma_place.1 * plane.width + chroma_place.0;
            let lines = plane.samples[start..].chunks_mut(plane.width);
            let rows = block.as_chunks::<8>().0;
            let left = rows.iter().map(|row| &row[..4]);
            let right = rows.iter().map(|row| &row[4..]);
            for (line, row) in lines.zip(left.chain(right)) {
                line[..4].copy_from_slice(row);
            }
        }
    }
}

pub(crate) struct Decoder {
    threads: usize,
    codes: Vlc,
    steps: Option<(Steps, Vec<Segment>)>,
    /// The last frame, for what is lost in the next one.
    last: Option<Arc<Picture<u8>>>,
}

impl Decoder {
    pub fn new(threads: usize) -> Decoder {
        Decoder {
            threads,
            codes: tables::table(),
            steps: None,
            last: None,
        }
    }

    fn decode_frame(&mut self, data: &[u8], timestamp: Option<i64>) -> Result<(Frame, Result<()>)> {
        let last_kind = self.steps.as_ref().map(|(steps, _)| steps.kind);
        // Damage may have hit only the header.
        let same = last_kind.filter(|kind| kind.bytes() == data.len());
        let kind = Kind::find(data).or(same);
        let kind = kind.ok_or(Error::Invalid("this is no frame of DV"))?;
        if data.len() < kind.bytes() {
            return Err(Error::UnexpectedEnd);
        }
        if last_kind != Some(kind) {
            self.steps = Some((Steps::new(kind), kind.segments()));
            self.last = None;
        }
        let (steps, segments) = self.steps.as_ref().unwrap();
        let (width, height) = kind.size();
        let mut picture = match self.last.take() {
            // Nobody else may have this frame any more, and then it need not be copied.
            Some(last) => Arc::unwrap_or_clone(last),
            None => Picture::new(width, height, kind.chroma(), 3, 128)?,
        };

        let mut decoded = vec![None; segments.len()];
        let work = segments.chunks(27).zip(decoded.chunks_mut(27)).collect();
        parallel::for_each(self.threads, work, |(segments, decoded)| {
            for (segment, decoded) in segments.iter().zip(decoded) {
                let data = &data[segment.start..][..MACROBLOCKS * BLOCK];
                *decoded = Some(decode_segment(data, steps, &self.codes));
            }
        });
        let mut target = Target {
            picture: &mut picture,
        };
        let mut missing = 0;
        let mut result = Ok(());
        let is_second_half = data[1] & 0x0c != 0;
        for (segment, decoded) in segments.iter().zip(decoded.into_iter().flatten()) {
            if let Some(error) = decoded.error {
                missing += MACROBLOCKS;
                result = result.and(Err(error));
            }
            for (number, &place) in segment.places.iter().enumerate() {
                if decoded.is_lost[number] {
                    missing += usize::from(decoded.error.is_none());
                    continue;
                }
                let place = kind.real_place(place, is_second_half);
                let by_fields = decoded.by_fields[number];
                target.put_macroblock(kind, place, by_fields, &decoded.blocks[number]);
            }
        }
        if missing > 0 {
            result = result.and(Err(Error::Invalid("the recording has lost parts")));
        }

        let picture = Arc::new(picture);
        self.last = Some(picture.clone());
        let mut info = FrameInfo::new(width, height, timestamp);
        let (color, aspect) = match (kind.is_hd(), height) {
            (true, _) => (1, (16, 9)),
            (false, 480) => (6, (4, 3)),
            (false, _) => (5, (4, 3)),
        };
        info.color = Color {
            primaries: color,
            transfer: if kind.is_hd() { 1 } else { 6 },
            matrix: color,
            full_range: Some(false),
        };
        info.pixel_aspect = kind.pixel_aspect(aspect);
        // The pack that describes the video.
        if let &[0x61, _, display, fields, ..] = &data[5 * BLOCK + 53..] {
            let is_wide = match display & 7 {
                2 => true,
                7 => data[4] & 7 == 0,
                _ => false,
            };
            if is_wide {
                info.pixel_aspect = kind.pixel_aspect((16, 9));
            }
            let bit = fields & 0x40 != 0;
            let is_interlaced = match (kind.is_hd(), height) {
                (true, height) => height == 1080,
                (false, _) => fields & 0x10 != 0,
            };
            info.interlaced = is_interlaced.then_some(match bit == kind.is_hd() {
                true => FieldOrder::TopFirst,
                false => FieldOrder::BottomFirst,
            });
        }
        info.is_key = true;
        info.missing_macroblocks = missing;
        info.is_damaged = result.is_err();
        let samples = Samples::Bytes(picture);
        Ok((Frame { samples, info }, result))
    }
}

impl Format for Decoder {
    fn configure(&mut self, _config: &[u8]) -> Result<()> {
        // Frames have it all.
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let (frame, result) = self.decode_frame(data, timestamp)?;
        output.show(frame);
        result
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

impl Kind {
    /// The shape of a pixel for a shape of the picture.
    fn pixel_aspect(self, (width, height): (u32, u32)) -> Option<(u32, u32)> {
        let (columns, rows) = self.size();
        Some(reduce(width * rows as u32, height * columns as u32))
    }
}
