//! Writes streams with random contents.
//!
//! All bits stand for something in this format. So the macroblocks are just random bits, and the
//! decoder tells where they end.

use super::*;
use crate::Codec;
use crate::random::{BitWriter, Random, avi, decode_avi, ffmpeg, for_each_seed, real_packet};

/// More than the longest macroblock has.
const ROOM: usize = 4000;

struct Writer {
    random: Random,
    version: Version,
    size: (usize, usize),
    /// How often a new slice starts.
    slices: u32,
    config: Config,
    size_number: u32,
}

impl Writer {
    fn picture(&mut self, kind: PictureKind, time: u32, is_first: bool) -> Vec<u8> {
        let (width, height) = (self.size.0.div_ceil(16), self.size.1.div_ceil(16));
        let count = width * height;
        let mut reading = Reading {
            version: self.version,
            kind,
            width,
            height,
            picture: Picture::new(16 * width, 16 * height, ChromaFormat::Yuv420, 3, 0).unwrap(),
            sources: [None, None],
            distances: [8192; 2],
            infos: vec![Info::default(); count],
            is_done: Vec::new(),
            vectors: [(); 2].map(|_| vec![[0; 2]; 4 * count]),
            modes_above: vec![-1; 4 * width],
            modes_left: [-1; 4],
            first: 0,
            skipped: 0,
            has_lone_mean: false,
        };
        let mut slices = Vec::new();
        let mut first = 0;
        while first < count {
            let (slice, next) = self.slice(&mut reading, first, time, is_first);
            slices.push(slice);
            first = next;
        }
        // The last slice can be divided for the network too, where the rest is no slice:
        // those start with a 0.
        let last = slices.last_mut().unwrap();
        let cut = self.random.below(last.len() as u32) as usize;
        if last[cut] >= 0x80 && cut > 0 {
            let rest = last.split_off(cut);
            slices.push(rest);
        }
        real_packet(&slices)
    }

    fn header(&mut self, bits: &mut BitWriter, slice: &Slice, is_first: bool) {
        let kind = match slice.kind {
            PictureKind::I => self.random.below(2),
            PictureKind::P => 2,
            PictureKind::B => 3,
        };
        let unknown = self.random.below(2);
        if self.version == Version::Three {
            bits.put(0, 3);
            bits.put(kind, 2);
            bits.put(0, 1);
            bits.put(slice.quant as u32, 5);
            bits.put(unknown, 1);
            bits.put(slice.time, 13);
            bits.put(self.size_number, self.config.size_bits.max(1));
        } else {
            bits.put(0, 1);
            bits.put(kind, 2);
            bits.put(slice.quant as u32, 5);
            bits.put(0, 2);
            bits.put(slice.code_set, 2);
            bits.put(unknown, 1);
            bits.put(slice.time, 13);
            let has_size = slice.kind == PictureKind::I || is_first || self.random.one_in(3);
            if slice.kind != PictureKind::I {
                bits.flag(!has_size);
            }
            if has_size {
                self.length(bits, slice.size.0, &[160, 172, 240, 320, 352, 640, 704]);
                self.length(bits, slice.size.1, &[120, 132, 144, 240, 288, 480]);
            }
        }
        let size = match macroblocks(slice.size) {
            0..=48 => 6,
            49..=99 => 7,
            _ => 9,
        };
        bits.put(slice.first as u32, size);
        if self.version == Version::Three {
            bits.put(unknown, 1);
        }
    }

    fn length(&mut self, bits: &mut BitWriter, length: usize, usual: &[usize]) {
        if let Some(code) = usual.iter().position(|&other| other == length) {
            return bits.put(code as u32, 3);
        }
        bits.put(7, 3);
        if usual.len() == 6 {
            bits.put(1, 1);
        }
        let mut rest = length / 4;
        while rest >= 255 {
            bits.put(255, 8);
            rest -= 255;
        }
        bits.put(rest as u32, 8);
    }

    /// Writes a slice. Returns the number of the macroblock after it too.
    fn slice(
        &mut self,
        reading: &mut Reading,
        first: usize,
        time: u32,
        is_first: bool,
    ) -> (Vec<u8>, usize) {
        let slice = Slice {
            kind: reading.kind,
            quant: self.random.below(32) as usize,
            code_set: match self.version {
                Version::Three => 0,
                Version::Four => self.random.below(4),
            },
            time,
            size: self.size,
            first,
            bits: BitReader::new(&[]),
        };
        let mut bits = BitWriter::default();
        self.header(&mut bits, &slice, is_first);
        let count = reading.infos.len();
        reading.first = first;
        reading.skipped = 0;
        reading.modes_above.fill(-1);
        reading.modes_left = [-1; 4];
        let mut position = bits.len();
        let mut data = bits.bytes;
        // Where macroblocks start that need some data.
        let mut starts = Vec::new();
        for index in first..count {
            let (x, y) = (index % reading.width, index / reading.width);
            if x == 0 {
                reading.modes_left = [-1; 4];
            }
            let skipped = reading.skipped;
            if skipped <= 1 {
                starts.push(position);
            }
            loop {
                // New bits from here on.
                let used = position.div_ceil(8);
                data.truncate(used);
                if !position.is_multiple_of(8) {
                    let free = 8 - position % 8;
                    let random = self.random.below(1 << free) as u8;
                    data[used - 1] = data[used - 1] >> free << free | random;
                }
                data.extend((0..ROOM).map(|_| self.random.below(256) as u8));
                let (above, left) = (reading.modes_above.clone(), reading.modes_left);
                let bits = BitReader::new(&data);
                let mut this = Slice { bits, ..slice };
                this.bits.back_to(position);
                let result = reading.read_macroblock(&mut this, x, y);
                let end = this.bits.position();
                let chroma = reading.infos[index].chroma;
                let is_odd = std::mem::take(&mut reading.has_lone_mean)
                    // FFmpeg takes this for an error.
                    || reading.skipped as usize >= count
                    // FFmpeg mixes up Cb and Cr in the filter of version 3.
                    || self.version == Version::Three && chroma >> 4 != chroma & 15;
                if result.is_ok() && !is_odd {
                    position = end;
                    break;
                }
                reading.skipped = skipped;
                reading.modes_above = above;
                reading.modes_left = left;
            }
            let is_last = index + 1 == count;
            if reading.skipped > 1 && !is_last || !is_last && !self.random.one_in(self.slices) {
                continue;
            }
            // It has to end with zeros, and the last macroblock cannot look like the end.
            let mut result = data[..position.div_ceil(8)].to_vec();
            if !position.is_multiple_of(8) {
                let free = 8 - position % 8;
                let last = result.last_mut().unwrap();
                *last = *last >> free << free;
            }
            let is_clear = starts.iter().all(|&start| {
                let bits = BitReader::new(&result);
                let mut this = Slice { bits, ..slice };
                this.bits.back_to(start);
                !this.is_over()
            });
            if is_clear {
                return (result, index + 1);
            }
            if is_last {
                break;
            }
        }
        // Try again.
        self.slice(reading, first, time, is_first)
    }
}

fn write(seed: u64, version: Version) -> Vec<u8> {
    let mut random = Random::new(seed);
    let mut size = [0; 2].map(|_| 1 + random.below(130) as usize);
    let mut config = vec![0; 8];
    config[4] = if version == Version::Three {
        0x30
    } else {
        0x40
    };
    let container = size;
    let mut size_number = 0;
    if version == Version::Four {
        size = size.map(|size| size.next_multiple_of(4));
    } else if random.one_in(3) {
        let most = 1 + random.below(3);
        config[1] = most as u8;
        size_number = random.below(most + 1);
        for number in 1..=most {
            let other = [0; 2].map(|_| 1 + random.below(32));
            config.extend(other.map(|size| size as u8));
            if number == size_number {
                size = other.map(|size| 4 * size as usize);
            }
        }
    }
    let mut writer = Writer {
        version,
        size: (size[0], size[1]),
        slices: [3, 20, 1000][random.below(3) as usize],
        config: Config::read(&config).unwrap().1,
        size_number,
        random,
    };
    let has_b_pictures = writer.random.one_in(2);
    let mut time = writer.random.below(0x2000);
    let mut packets = Vec::new();
    for number in 0..5 {
        let step = writer.random.below(9);
        let last = time;
        time = (time + step) & 0x1fff;
        let kind = match number == 0 || writer.random.one_in(5) {
            true => PictureKind::I,
            false => PictureKind::P,
        };
        packets.push(writer.picture(kind, time, number == 0));
        while has_b_pictures && number > 0 && writer.random.one_in(2) {
            let time = (last + writer.random.below(step + 1)) & 0x1fff;
            packets.push(writer.picture(PictureKind::B, time, false));
        }
    }
    let fourcc = if version == Version::Three {
        *b"RV30"
    } else {
        *b"RV40"
    };
    avi(fourcc, (container[0], container[1]), &config, &packets)
}

fn compare(extension: &str, version: Version) {
    let (codec, name) = match version {
        Version::Three => (Codec::RealVideo3, "rv30"),
        Version::Four => (Codec::RealVideo4, "rv40"),
    };
    for_each_seed(extension, |seed, path| {
        let file = write(seed, version);
        std::fs::write(path, &file).unwrap();
        let frames = decode_avi(codec, &file);
        // With vector instructions, FFmpeg rounds some vectors and weights in another way.
        let options = [
            "-cpuflags",
            "0",
            "-fflags",
            "+nofillin+noparse",
            "-c:v",
            name,
        ];
        (frames, ffmpeg(path, &options))
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_real3_matches_ffmpeg() {
    compare("real3.avi", Version::Three);
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_real4_matches_ffmpeg() {
    compare("real4.avi", Version::Four);
}
