//! Writes JPEG images with random contents.

use super::{huffman::Codes, tables};
use crate::Codec;
use crate::random::{BitWriter, Random, avi, compare, compare_with_ffmpeg, decode_avi};

/// The coefficients of a block in the order in which they are stored.
type Block = [i32; 64];

struct Component {
    name: u8,
    across: usize,
    down: usize,
    /// The number of blocks in each row, with those outside of the picture.
    columns: usize,
    visible_columns: usize,
    visible_rows: usize,
    blocks: Vec<Block>,
}

/// What a scan has.
#[derive(Clone)]
struct Scan {
    components: Vec<usize>,
    first: usize,
    last: usize,
    shift: u32,
    is_refinement: bool,
    is_progressive: bool,
}

/// The codes of a table, and a copy as the file has it.
struct Table {
    codes: Vec<(u32, u8, u16)>,
    bytes: Vec<u8>,
}

/// Blocks without any more coefficients, which are written together.
#[derive(Default)]
struct Empty {
    count: u32,
    /// One more bit of coefficients that are known already.
    bits: Vec<bool>,
}

struct Writer {
    random: Random,
    width: usize,
    height: usize,
    components: Vec<Component>,
    columns: usize,
    rows: usize,
    restart_interval: usize,
    tables: [Table; 2],
    out: Vec<u8>,
}

/// The sampling of luma and of the other components. A list with one is for gray
/// images.
const SAMPLING: [&[(usize, usize)]; 9] = [
    &[(1, 1)],
    &[(2, 2)],
    &[(1, 1), (1, 1)],
    &[(2, 1), (1, 1)],
    &[(2, 2), (1, 1)],
    &[(1, 2), (1, 1)],
    &[(4, 1), (1, 1)],
    &[(2, 2), (2, 2)],
    &[(2, 2), (1, 2)],
];

fn number(value: usize) -> [u8; 2] {
    u16::try_from(value).unwrap().to_be_bytes()
}

/// How many bits a number needs.
fn size(value: i32) -> u32 {
    32 - value.unsigned_abs().leading_zeros()
}

/// Makes codes for all these values.
fn table(random: &mut Random, name: u8, mut values: Vec<u8>) -> Table {
    for i in (1..values.len()).rev() {
        values.swap(i, random.below(i as u32 + 1) as usize);
    }
    let mut counts = [0; 16];
    let mut left = values.len() as u32;
    let mut free = 1;
    for (length, count) in (1..=16).zip(&mut counts) {
        free *= 2;
        // One must stay free, and there has to be enough space for the others.
        let most = (0..=left.min(free - 1).min(255))
            .rev()
            .find(|count| (free - count) << (16 - length) > left - count);
        *count = match length {
            16 => left as u8,
            _ => random.below(most.unwrap().min(free / 2) + 1) as u8,
        };
        left -= u32::from(*count);
        free -= u32::from(*count);
    }
    let codes = Codes {
        counts,
        values: &values,
    };
    let codes = codes.list().unwrap();
    let bytes = [&[name][..], &counts, &values].concat();
    Table { codes, bytes }
}

impl Writer {
    fn segment(&mut self, marker: u8, contents: &[u8]) {
        self.out.extend([0xff, marker]);
        self.out.extend(number(contents.len() + 2));
        self.out.extend(contents);
    }

    fn block(random: &mut Random, weights: &[u16; 64]) -> Block {
        let limit = |range: i32, weight: u16| range / i32::from(weight);
        let mut block = [0; 64];
        block[0] = random.signed(limit(1000, weights[0]));
        let count = match random.below(4) {
            0 => 0,
            1 => random.below(64),
            _ => random.below(8),
        };
        for _ in 0..count {
            let at = 1 + random.below(63) as usize;
            block[at] = random.signed(limit(500, weights[at]).max(1));
        }
        block
    }

    fn scan(&mut self, scan: &Scan) {
        self.make_tables();
        let mut head = vec![scan.components.len() as u8];
        for &index in &scan.components {
            // Table 1 for DC, and table 0 for AC.
            head.extend([self.components[index].name, 0x10]);
        }
        let last = if scan.is_progressive { scan.last } else { 63 };
        let before = if scan.is_refinement {
            scan.shift + 1
        } else {
            0
        };
        head.extend([
            scan.first as u8,
            last as u8,
            (before << 4 | scan.shift) as u8,
        ]);
        self.segment(0xda, &head);

        let (columns, rows) = match scan.components[..] {
            [index] => {
                let component = &self.components[index];
                (component.visible_columns, component.visible_rows)
            }
            _ => (self.columns, self.rows),
        };
        let mut bits = BitWriter::default();
        let mut before = [0; 3];
        let mut empty = Empty::default();
        for unit in 0..columns * rows {
            if self.restart_interval > 0 && unit > 0 && unit % self.restart_interval == 0 {
                self.end_blocks(&mut bits, &mut empty);
                self.put(bits);
                let marker = 0xd0 + (unit / self.restart_interval - 1) % 8;
                self.out.extend([0xff, marker as u8]);
                bits = BitWriter::default();
                before = [0; 3];
            }
            for &index in &scan.components {
                let component = &self.components[index];
                let (across, down) = match scan.components.len() {
                    1 => (1, 1),
                    _ => (component.across, component.down),
                };
                for number in 0..across * down {
                    let component = &self.components[index];
                    let x = unit % columns * across + number % across;
                    let y = unit / columns * down + number / across;
                    let block = component.blocks[y * component.columns + x];
                    self.write_block(scan, &block, &mut before[index], &mut bits, &mut empty);
                }
            }
        }
        self.end_blocks(&mut bits, &mut empty);
        self.put(bits);
    }

    /// Adds data, so that it has no markers.
    fn put(&mut self, mut bits: BitWriter) {
        while !bits.is_aligned() {
            bits.flag(true);
        }
        for byte in bits.bytes {
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
    }

    fn write_block(
        &mut self,
        scan: &Scan,
        block: &Block,
        before: &mut i32,
        bits: &mut BitWriter,
        empty: &mut Empty,
    ) {
        let [dc, ac] = &self.tables;
        let put = |bits: &mut BitWriter, value: i32| {
            let size = size(value);
            let value = if value < 0 { value - 1 } else { value };
            bits.put(value as u32 & ((1 << size) - 1), size);
        };
        if scan.first == 0 {
            let value = block[0] >> scan.shift;
            if scan.is_refinement {
                bits.put(value as u32 & 1, 1);
                return;
            }
            let change = value - *before;
            *before = value;
            bits.code(&dc.codes, size(change) as u16);
            put(bits, change);
            if scan.is_progressive {
                return;
            }
        }
        let range = scan.first.max(1)..=scan.last;
        let values = block.map(|value| value.signum() * (value.abs() >> scan.shift));
        // Those that were not 0 before get only one more bit.
        let is_new = |value: i32| value != 0 && (!scan.is_refinement || value.abs() == 1);
        let last_new = range.clone().rev().find(|&at| is_new(values[at]));
        let last_new = last_new.unwrap_or(0);
        if last_new > 0 {
            Self::end(ac, bits, empty);
        }
        let mut zeros = 0;
        let mut more = Vec::new();
        for at in range.clone() {
            let value = values[at];
            if value == 0 {
                zeros += 1;
            }
            if value != 0 && !is_new(value) {
                more.push(value & 1 != 0);
            }
            if at > last_new {
                continue;
            }
            // Only one that is new or a zero can end a group of 16.
            if value == 0 && zeros == 16 {
                bits.code(&ac.codes, 0xf0);
                more.drain(..).for_each(|bit| bits.flag(bit));
                zeros = 0;
            }
            if is_new(value) {
                bits.code(&ac.codes, zeros << 4 | size(value) as u16);
                put(bits, value);
                more.drain(..).for_each(|bit| bits.flag(bit));
                zeros = 0;
            }
        }
        if last_new == *range.end() {
            return;
        }
        if !scan.is_progressive {
            bits.code(&ac.codes, 0);
            return;
        }
        empty.count += 1;
        empty.bits.extend(more);
        if empty.count == 0x7fff || self.random.one_in(20) {
            Self::end(ac, bits, empty);
        }
    }

    fn end_blocks(&self, bits: &mut BitWriter, empty: &mut Empty) {
        Self::end(&self.tables[1], bits, empty);
    }

    fn end(ac: &Table, bits: &mut BitWriter, empty: &mut Empty) {
        if empty.count == 0 {
            return;
        }
        let size = 31 - empty.count.leading_zeros();
        bits.code(&ac.codes, (size << 4) as u16);
        bits.put(empty.count - (1 << size), size);
        empty.bits.drain(..).for_each(|bit| bits.flag(bit));
        empty.count = 0;
    }

    fn make_tables(&mut self) {
        let all = (0..=255u8).filter(|value| value & 15 <= 11);
        self.tables = [
            table(&mut self.random, 0x01, (0..=11).collect()),
            table(&mut self.random, 0x10, all.collect()),
        ];
        let bytes = [&self.tables[0].bytes[..], &self.tables[1].bytes].concat();
        self.segment(0xc4, &bytes);
    }

    /// Divides the coefficients into scans.
    fn scans(&mut self, is_progressive: bool) -> Vec<Scan> {
        let all: Vec<_> = (0..self.components.len()).collect();
        let is_split = self.random.one_in(2);
        let groups: Vec<Vec<usize>> = match is_split {
            true => all.iter().map(|&index| vec![index]).collect(),
            false => vec![all.clone()],
        };
        let mut scans = Vec::new();
        let mut add = |components: &[usize], first, last, shift, is_refinement| {
            scans.push(Scan {
                components: components.to_vec(),
                first,
                last,
                shift,
                is_refinement,
                is_progressive,
            });
        };
        if !is_progressive {
            groups.iter().for_each(|group| add(group, 0, 63, 0, false));
            return scans;
        }
        let shift = self.random.below(3);
        groups
            .iter()
            .for_each(|group| add(group, 0, 0, shift, false));
        for &index in &all {
            let middle = 1 + self.random.below(62) as usize;
            for (first, last) in [(1, middle), (middle + 1, 63)] {
                let shift = self.random.below(4);
                add(&[index], first, last, shift, false);
                (0..shift)
                    .rev()
                    .for_each(|shift| add(&[index], first, last, shift, true));
            }
        }
        (0..shift)
            .rev()
            .for_each(|shift| add(&all, 0, 0, shift, true));
        scans
    }
}

/// How the image is.
struct Kind {
    sampling: &'static [(usize, usize)],
    size: (usize, usize),
    is_progressive: bool,
    note: &'static [u8],
}

fn kind(random: &mut Random, can_be_progressive: bool) -> Kind {
    let notes: [&[u8]; 5] = [
        b"\xfeCS=ITU601",
        b"\xeeAdobe\0\x64\0\0\0\0\0",
        b"\xeeAdobe\0\x64\0\0\0\0\x01",
        b"\xe0JFIF\0\x01\x02\0\0\x04\0\x03\0\0",
        b"\xfeMade for a test",
    ];
    Kind {
        sampling: SAMPLING[random.below(9) as usize],
        size: (1 + random.below(90) as usize, 1 + random.below(60) as usize),
        is_progressive: can_be_progressive && random.one_in(2),
        note: notes[random.below(5) as usize],
    }
}

fn image(random: Random, kind: &Kind) -> (Vec<u8>, Random) {
    let (width, height) = kind.size;
    let empty = || Table {
        codes: Vec::new(),
        bytes: Vec::new(),
    };
    let mut writer = Writer {
        random,
        width,
        height,
        components: Vec::new(),
        columns: 0,
        rows: 0,
        restart_interval: 0,
        tables: [empty(), empty()],
        out: vec![0xff, 0xd8],
    };
    writer.segment(kind.note[0], &kind.note[1..]);
    let random = &mut writer.random;
    let weights = [0; 2].map(|_| {
        let most = [4, 60][random.below(2) as usize];
        std::array::from_fn(|_| 1 + random.below(most) as u16)
    });
    let is_large = random.one_in(4);
    let mut bytes = Vec::new();
    for (index, weights) in weights.iter().enumerate() {
        bytes.push(index as u8 | u8::from(is_large) << 4);
        for weight in weights {
            let weight = weight.to_be_bytes();
            bytes.extend(&weight[usize::from(!is_large)..]);
        }
    }
    writer.segment(0xdb, &bytes);

    // A single component has no use for its size.
    let all = match kind.sampling {
        [_] => (1, 1),
        sizes => sizes[0],
    };
    writer.columns = width.div_ceil(8 * all.0);
    writer.rows = height.div_ceil(8 * all.1);
    let count = if kind.sampling.len() == 1 { 1 } else { 3 };
    let mut head = vec![8];
    head.extend(number(writer.height));
    head.extend(number(writer.width));
    head.push(count as u8);
    for index in 0..count {
        let stored = kind.sampling[index.min(1)];
        let (across, down) = if count == 1 { (1, 1) } else { stored };
        let columns = writer.columns * across;
        let table = writer.random.below(2) as usize;
        let block = |_| Writer::block(&mut writer.random, &weights[table]);
        let blocks = (0..columns * writer.rows * down).map(block).collect();
        let name = 1 + index as u8;
        head.extend([name, (stored.0 << 4 | stored.1) as u8, table as u8]);
        writer.components.push(Component {
            name,
            across,
            down,
            columns,
            visible_columns: (width * across).div_ceil(8 * all.0),
            visible_rows: (height * down).div_ceil(8 * all.1),
            blocks,
        });
    }
    let marker = match kind.is_progressive {
        true => 0xc2,
        false => 0xc0 + writer.random.below(2) as u8,
    };
    writer.segment(marker, &head);
    if writer.random.one_in(2) {
        writer.restart_interval = 1 + writer.random.below(20) as usize;
        writer.segment(0xdd, &number(writer.restart_interval));
    }
    for scan in writer.scans(kind.is_progressive) {
        writer.scan(&scan);
    }
    writer.out.extend([0xff, 0xd9]);
    (writer.out, writer.random)
}

fn write(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let kind = kind(&mut random, true);
    let mut out = Vec::new();
    for _ in 0..1 + seed % 3 {
        let (image, next) = image(random, &kind);
        out.extend(image);
        random = next;
    }
    out
}

/// An AVI file with two images in each packet. Sometimes they are upside down.
fn write_fields(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let mut kind = kind(&mut random, false);
    let is_turned = random.one_in(3);
    if is_turned {
        kind.note = b"\xfeIntel(R) JPEG Library, version 1,5,4,36";
    }
    let is_interlaced = !is_turned || random.one_in(2);
    let mut packets = Vec::new();
    for _ in 0..2 {
        let mut packet = Vec::new();
        for _ in 0..1 + u8::from(is_interlaced) {
            let (image, next) = image(random, &kind);
            packet.extend(image);
            random = next;
        }
        packets.push(packet);
    }
    let (width, height) = kind.size;
    let height = if is_interlaced { 2 * height } else { height };
    let fourcc = [*b"MJPG", *b"dmb1"][random.below(2) as usize];
    avi(fourcc, (width, height), &[], &packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_images_match_ffmpeg() {
    let options = ["-f", "mjpeg", "-idct", "simple"];
    compare_with_ffmpeg(Codec::MotionJpeg, "mjpeg", &options, write);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_fields_match_ffmpeg() {
    let decode = |file: &[u8]| decode_avi(Codec::MotionJpeg, file);
    // A first look at the file could fail, because it leaves out most of the work.
    let options = ["-idct", "simple", "-nofind_stream_info"];
    compare("mjpeg.avi", &options, write_fields, decode);
}

/// Writes a field as Media 100 does, with codes that are always the same.
fn write_media100(random: &mut Random, (width, height): (usize, usize)) -> Vec<u8> {
    let most = [4, 30, 120][random.below(3) as usize];
    let weights = [(); 2].map(|()| [(); 64].map(|()| 1 + random.below(most) as u16));
    let codes = [
        (tables::DC_LUMA, tables::AC_LUMA),
        (tables::DC_CHROMA, tables::AC_CHROMA),
    ]
    .map(|(dc, ac)| (dc.list().unwrap(), ac.list().unwrap()));
    let mut bits = BitWriter::default();
    let mut before = [0; 3];
    for _ in 0..width.div_ceil(16) * (height / 2).div_ceil(8) {
        for plane in [0, 0, 1, 2] {
            let kind = plane.min(1);
            let (dc, ac) = &codes[kind];
            let block = Writer::block(random, &weights[kind]);
            let mut put = |codes: &[_], zeros: u16, value: i32| {
                let size = size(value);
                bits.code(codes, zeros << 4 | size as u16);
                let value = if value < 0 { value - 1 } else { value };
                bits.put(value as u32 & ((1 << size) - 1), size);
            };
            put(dc, 0, block[0] - before[plane]);
            before[plane] = block[0];
            let last = block.iter().rposition(|&value| value != 0).unwrap_or(0);
            let mut zeros = 0;
            for &value in block.get(1..=last).unwrap_or_default() {
                if value == 0 && zeros < 15 {
                    zeros += 1;
                    continue;
                }
                put(ac, zeros, value);
                zeros = 0;
            }
            if last < 63 {
                put(ac, 0, 0);
            }
        }
    }
    bits.align();
    let size = bits.bytes.len().next_multiple_of(4) + 4;
    bits.bytes.resize(size, 0xff);
    // FFmpeg looks for this at the start of the second field.
    let mut field = vec![0, 0, 0, 1];
    let weights = weights.iter().flatten();
    field.extend(weights.flat_map(|&weight| u32::from(weight).to_be_bytes()));
    field.extend([0, 0, 0, 1, 5, random.below(256) as u8]);
    field.extend(number(size / 4));
    field.extend(bits.bytes);
    field
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_media100_matches_ffmpeg() {
    let write = |seed: u64| {
        let random = &mut Random::new(seed);
        let size = (
            1 + random.below(100) as usize,
            2 * (4 + random.below(50) as usize),
        );
        let packets: Vec<_> = (0..1 + random.below(3))
            .map(|_| {
                let first = write_media100(random, size);
                [first, write_media100(random, size)].concat()
            })
            .collect();
        avi(*b"dtPA", size, &[], &packets)
    };
    let options = ["-c:v", "media100", "-idct", "simple"];
    let decode = |file: &[u8]| decode_avi(Codec::Media100, file);
    compare("dtpa.avi", &options, write, decode);
}
