//! Writes streams with random contents.
//!
//! Most macroblocks are allowed everywhere. The decoder tries them, and refuses the others.

use super::motion::HAS_LARGE_SUMS;
use super::tables::{CHROMA, INTER, INTRA, Table};
use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg};

struct Writer {
    random: Random,
    decoder: Decoder,
    stream: Vec<u8>,
    is_old: bool,
    low_delay: bool,
    /// How many pictures there are that others can be predicted from.
    count: u32,
}

/// How many zeros there are at the end, if there were some before these bits. Gives nothing if
/// there are too many after each other, because FFmpeg does not know long codes, and nothing may
/// look like a start code.
fn count_zeros(data: &[u8], count: usize, mut zeros: u32) -> Option<u32> {
    for i in 0..count {
        let bit = data[i / 8] >> (7 - i % 8) & 1;
        zeros = if bit == 0 { zeros + 1 } else { 0 };
        if zeros > 12 {
            return None;
        }
    }
    Some(zeros)
}

fn copy(bits: &mut BitWriter, data: &[u8], count: usize) {
    for i in 0..count {
        bits.flag(data[i / 8] >> (7 - i % 8) & 1 != 0);
    }
}

/// Writes an exponential Golomb code.
fn write_number(bits: &mut BitWriter, number: u32) {
    bits.put(number + 1, 2 * (number + 1).ilog2() + 1);
}

fn write_signed(bits: &mut BitWriter, number: i32) {
    let sign = u32::from(number > 0);
    write_number(bits, 2 * number.unsigned_abs() - sign);
}

/// Writes one with some bits more.
fn write_longer(bits: &mut BitWriter, number: u32, order: u32) {
    write_number(bits, number >> order);
    bits.put(number & ((1 << order) - 1), order);
}

/// Writes a macroblock that is not skipped. `first` is added to its kind.
fn write_macroblock(random: &mut Random, header: &Header, is_fixed: bool, first: u32) -> BitWriter {
    let mut bits = BitWriter::default();
    let (kind, count) = match header.kind {
        Kind::I => (0, 0),
        Kind::P => (random.below(7).saturating_sub(first), 5 - first),
        Kind::B => (random.below(28).saturating_sub(first), 24 - first),
    };
    let is_intra = header.kind == Kind::I || kind >= count;
    let mut pattern = random.below(64);
    if is_intra {
        if header.kind != Kind::I {
            write_number(&mut bits, count + pattern);
        }
        for _ in 0..4 {
            let is_guess = random.one_in(3);
            bits.flag(is_guess);
            if !is_guess {
                bits.put(random.below(4), 2);
            }
        }
        write_number(&mut bits, random.below(4));
        if header.kind == Kind::I {
            write_number(&mut bits, pattern);
        }
        pattern = PATTERNS[pattern as usize].0.into();
    } else {
        write_number(&mut bits, kind);
        let number = kind + first;
        let mut vectors = 0;
        if header.kind == Kind::P {
            vectors = [0, 1, 2, 2, 4][number as usize];
            if !header.has_one_reference {
                bits.put(random.below(1 << vectors), vectors);
            }
        } else if number == 23 {
            for _ in 0..4 {
                let direction = random.below(4);
                bits.put(direction, 2);
                vectors += u32::from(direction > 0);
            }
        } else if number > 1 {
            vectors = if number < 5 { 1 } else { 2 };
        }
        let most = [3, 20, 300][random.below(3) as usize];
        for _ in 0..2 * vectors {
            write_signed(&mut bits, random.signed(most));
        }
        if number == 0 {
            return bits;
        }
        write_number(&mut bits, pattern);
        pattern = PATTERNS[pattern as usize].1.into();
    }
    if pattern > 0 && !is_fixed {
        write_signed(&mut bits, random.signed(8));
    }
    for block in 0..6 {
        if pattern >> block & 1 != 0 {
            match (block, is_intra) {
                (4.., _) => write_block(random, &mut bits, &CHROMA, 0),
                (_, true) => write_block(random, &mut bits, &INTRA, 1),
                (_, false) => write_block(random, &mut bits, &INTER, 0),
            }
        }
    }
    bits
}

fn write_block(random: &mut Random, bits: &mut BitWriter, tables: &[Table], order: u32) {
    let mut table = 0;
    let mut left = 64;
    let most = [1, 3, 12, 40][random.below(4) as usize];
    let far = 1 + random.below(20);
    let count = 1 + random.below(20);
    for _ in 0..count {
        let distance = 1 + random.below(far);
        if distance > left {
            break;
        }
        left -= distance;
        let value = 1 + random.below(most);
        let sign = random.below(2);
        let Table { end, pairs, .. } = &tables[table];
        let pair = (value as u8, distance as u8);
        match pairs.iter().position(|&other| other == pair) {
            Some(place) => {
                let code = 2 * place as u32 + sign;
                write_longer(bits, code + u32::from(code >= *end), tables[table].order);
            }
            None => {
                let known = pairs.iter().filter(|other| other.1 == pair.1);
                let known = known.map(|other| u32::from(other.0)).max().unwrap_or(0);
                if value <= known {
                    left += distance;
                    continue;
                }
                write_longer(bits, 59 + 2 * (distance - 1) + sign, tables[table].order);
                write_longer(bits, value - known - 1, order);
            }
        }
        while value as i32 > tables[table].limit && table + 1 < tables.len() {
            table += 1;
        }
    }
    write_longer(bits, tables[table].end, tables[table].order);
}

impl Writer {
    fn section(&mut self, code: u8, data: &[u8]) {
        self.stream.extend([0, 0, 1, code]);
        self.stream.extend(data);
    }

    fn sequence(&mut self) {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(0x20, 8);
        bits.put(0x42, 8);
        bits.flag(random.one_in(2));
        // The vectors are longer than small pictures.
        let size = [(); 2].map(|()| 1 + random.below(100));
        bits.put(size[0], 14);
        bits.put(size[1], 14);
        bits.put(u32::from(!self.is_old), 2);
        bits.put(1, 3);
        bits.put(1, 4);
        bits.put(3, 4);
        bits.put(0x15555, 18);
        bits.put(1, 1);
        bits.put(0x555, 12);
        bits.flag(self.low_delay);
        bits.put(1, 1);
        bits.put(0x15555, 18);
        bits.flag(true);
        self.section(SEQUENCE, &bits.bytes);
    }

    fn header(&mut self, kind: Kind, time: u32) -> BitWriter {
        let random = &mut self.random;
        let mut bits = BitWriter::default();
        bits.put(0x5555, 16);
        if kind == Kind::I {
            bits.flag(false);
            if !self.is_old {
                bits.put(1, 1);
            }
        } else {
            bits.put(if kind == Kind::P { 1 } else { 2 }, 2);
        }
        bits.put(time, 8);
        if self.low_delay {
            write_number(&mut bits, random.below(3));
        }
        if self.is_old {
            bits.put(4, 3);
        } else {
            let is_progressive = random.one_in(2);
            bits.flag(is_progressive);
            if !is_progressive {
                bits.flag(true);
            }
            bits.put(random.below(4), 2);
        }
        bits.flag(random.one_in(3)); // The same quantizer everywhere.
        bits.put(random.below(64), 6);
        if kind == Kind::P {
            bits.flag(self.count < 2 || random.one_in(3));
        }
        bits.put(random.below(16), 4);
        if kind != Kind::I {
            bits.flag(random.one_in(2));
        }
        let has_filter = !random.one_in(4);
        bits.flag(!has_filter);
        if has_filter {
            let has_offsets = random.one_in(2);
            bits.flag(has_offsets);
            if has_offsets {
                write_number(&mut bits, random.below(40));
                write_number(&mut bits, random.below(40));
            }
        }
        bits
    }

    fn picture(&mut self, kind: Kind, time: u32) {
        let code = match kind {
            Kind::I => INTRA_PICTURE,
            _ => INTER_PICTURE,
        };
        let sequence = self.decoder.sequence.clone().unwrap();
        loop {
            let bits = self.header(kind, time);
            let start = bits.len();
            let mut data = bits.bytes.clone();
            data.extend([0; 8]);
            let mut is_old = self.decoder.is_old;
            let mut reader = BitReader::new(&data);
            let header = Header::parse(&mut reader, code, &sequence, &mut is_old).unwrap();
            assert_eq!((reader.position(), is_old), (start, self.is_old));
            let references = self.decoder.references.clone();
            let Ok(distances) = Distances::new(&header, &references) else {
                continue;
            };
            let (columns, rows) = (sequence.width.div_ceil(16), sequence.height.div_ceil(16));
            let size = (16 * columns, 16 * rows);
            let mut picture = PictureDecoder {
                header: &header,
                distances,
                references: &references,
                is_old,
                picture: Picture::new(size.0, size.1, ChromaFormat::Yuv420, 3, 128).unwrap(),
                macroblocks: vec![MISSING; columns * rows],
                columns,
                rows,
            };
            // Without slices, the macroblocks come right after the header.
            let has_slices = !self.is_old && !self.random.one_in(6);
            let mut parts = Vec::new();
            let mut row = 0;
            while row < rows {
                let end = match has_slices {
                    true => row + 1 + self.random.below((rows - row) as u32) as usize,
                    false => rows,
                };
                let writer = loop {
                    let mut writer = BitWriter::default();
                    if !has_slices {
                        copy(&mut writer, &bits.bytes, bits.len());
                    }
                    if self.slice(&mut picture, &mut writer, row..end, has_slices) {
                        break writer;
                    }
                };
                parts.push((row as u8, writer.bytes));
                row = end;
            }
            if has_slices {
                let mut bits = bits;
                bits.flag(true);
                parts.insert(0, (code, bits.bytes));
            } else {
                parts[0].0 = code;
            }
            if parts
                .iter()
                .any(|part| count_zeros(&part.1, 8 * part.1.len(), 0).is_none())
            {
                continue;
            }
            let start = self.stream.len();
            for (code, data) in parts {
                self.section(code, &data);
            }
            let mut output = Output::default();
            let packet = self.stream[start..].to_vec();
            self.decoder.decode(&packet, None, &mut output).unwrap();
            return;
        }
    }

    /// Writes a slice. Gives `false` if FFmpeg would not read all of it: if few bits are left
    /// where a row starts, it already goes on with the next slice. Also if a skipped macroblock
    /// has sums that are too large for FFmpeg.
    fn slice(
        &mut self,
        picture: &mut PictureDecoder,
        bits: &mut BitWriter,
        rows: Range<usize>,
        has_header: bool,
    ) -> bool {
        let mut last_row = 0;
        let header = picture.header;
        let mut quantizer = header.quantizer;
        let mut has_fixed_quantizer = header.has_fixed_quantizer;
        if has_header {
            if !has_fixed_quantizer {
                has_fixed_quantizer = self.random.one_in(4);
                quantizer = self.random.below(64) as u8;
                bits.flag(has_fixed_quantizer);
                bits.put(quantizer.into(), 6);
            }
            if header.kind != Kind::I {
                bits.flag(false);
            }
        }
        let mut zeros = count_zeros(&bits.bytes, bits.len(), 0).unwrap_or(0);
        let mut skipped = None;
        for index in rows.start * picture.columns..rows.end * picture.columns {
            if index % picture.columns == 0 {
                last_row = bits.len();
            }
            loop {
                let random = &mut self.random;
                let mut part = BitWriter::default();
                let count = skipped.unwrap_or_else(|| random.below(3).pow(2));
                if header.has_skip_counts && skipped.is_none() {
                    write_number(&mut part, count);
                }
                if !header.has_skip_counts || count == 0 {
                    let first = u32::from(header.has_skip_counts);
                    let other = write_macroblock(random, header, has_fixed_quantizer, first);
                    copy(&mut part, &other.bytes, other.len());
                }
                let Some(new_zeros) = count_zeros(&part.bytes, part.len(), zeros) else {
                    continue;
                };
                let mut slice = Slice {
                    bits: BitReader::new(&part.bytes),
                    first_row: rows.start,
                    quantizer,
                    has_fixed_quantizer,
                };
                let mut now_skipped = skipped;
                HAS_LARGE_SUMS.set(false);
                if picture
                    .macroblock(&mut slice, index, &mut now_skipped)
                    .is_err()
                {
                    continue;
                }
                if HAS_LARGE_SUMS.get() {
                    match skipped {
                        Some(_) => return false,
                        None => continue,
                    }
                }
                assert_eq!(slice.bits.position(), part.len());
                copy(bits, &part.bytes, part.len());
                (zeros, quantizer, skipped) = (new_zeros, slice.quantizer, now_skipped);
                break;
            }
        }
        bits.flag(true);
        last_row.next_multiple_of(8) + 8 < 8 * bits.bytes.len()
    }
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let is_old = random.one_in(4);
    let mut writer = Writer {
        low_delay: !is_old && random.one_in(4),
        random,
        decoder: Decoder::new(),
        stream: Vec::new(),
        is_old,
        count: 0,
    };
    writer.sequence();
    let sequence = writer.stream.clone();
    writer.decoder.read_sequence(&sequence[4..]).unwrap();
    // An even time tells FFmpeg that the stream is not old.
    let mut time = 2 * writer.random.below(128);
    writer.picture(Kind::I, time);
    for _ in 0..4 {
        writer.count += 1;
        let others = match writer.low_delay {
            true => 0,
            false => writer.random.below(3),
        };
        let last = time;
        time = last + 1 + others + writer.random.below(3);
        let kind = if writer.random.one_in(5) {
            Kind::I
        } else {
            Kind::P
        };
        writer.picture(kind, time & 255);
        for i in 0..others {
            writer.picture(Kind::B, (last + 1 + i) & 255);
        }
    }
    writer.stream
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_avs_matches_ffmpeg() {
    // When it is done, FFmpeg reads the headers of the slices again, as if they belonged to another
    // picture, and can warn about them.
    let options = ["-v", "fatal", "-cpuflags", "0"];
    compare_with_ffmpeg(Codec::Avs1, "cavs", &options, write);
}
