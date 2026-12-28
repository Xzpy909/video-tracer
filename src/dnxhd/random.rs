//! Writes frames of VC-3 with random contents.

use super::tables::{Bytes, HAS_RUN, IS_LARGE, KINDS, Kind};
use super::{Header, Scale};
use crate::Codec;
use crate::random::{BitWriter, Random, compare_with_ffmpeg, decode};

type Codes = Vec<(u32, u8, u16)>;

struct Writer {
    random: Random,
    kind: &'static Kind,
    header: Header,
    scale: Scale,
    dc_codes: Codes,
    ac_codes: Codes,
    run_codes: Codes,
    /// Whether macroblocks of video with red, green and blue have luma instead.
    has_luma: bool,
    /// The first coefficients of the last blocks.
    dc: [i32; 3],
}

fn number(value: usize) -> [u8; 2] {
    u16::try_from(value).unwrap().to_be_bytes()
}

/// Makes the first part of a frame or field, but without the places of the rows.
fn head(random: &mut Random, kind: &Kind, field: Option<u8>, is_rgb: bool) -> Vec<u8> {
    let (width, height) = kind.size.unwrap_or_else(|| {
        // More rows need a longer list.
        let most = if random.one_in(8) { 1300 } else { 100 };
        (
            1 + random.below(150) as usize,
            1 + random.below(most) as usize,
        )
    });
    let count = height.div_ceil(if field.is_some() { 32 } else { 16 });
    let bit_depth = match kind.bit_depth {
        Some(bits) => bits,
        None => [10, 12][random.below(2) as usize],
    };
    let is_444 = matches!(kind.number, 1256 | 1270);
    let mut out = vec![0; 0x280.max(0x170 + 4 * count)];
    match kind.size {
        Some(_) => out[2..5].copy_from_slice(&[2, 0x80, if is_444 { 2 } else { 1 }]),
        None => {
            let size = number(out.len());
            out[2..5].copy_from_slice(&[size[0], size[1], 3]);
        }
    }
    out[5] = 1 | field.map_or(0, |field| 2 | field);
    if field == Some(0) {
        out[5] = 2;
    }
    out[6] = if kind.number == 1260 { 0xa0 } else { 0x80 };
    out[0x18..0x1a].copy_from_slice(&number(match field {
        Some(_) if random.one_in(2) => height / 2,
        _ => height,
    }));
    out[0x1a..0x1c].copy_from_slice(&number(width));
    out[0x21] = (bit_depth / 2 - 3) << 5 | 0x18;
    out[0x28..0x2c].copy_from_slice(&kind.number.to_be_bytes());
    out[0x22] = 0x88 | u8::from(field.is_some() || kind.number == 1260) << 2;
    out[0x2c] = u8::from(is_444) << 6 | (random.below(4) << 1) as u8 | u8::from(is_rgb);
    out[0x16c..0x16e].copy_from_slice(&number(count));
    out
}

fn part(
    mut random: Random,
    kind: &'static Kind,
    has_luma: bool,
    mut out: Vec<u8>,
) -> (Vec<u8>, Random) {
    let header = Header::parse(&out).unwrap();
    let bytes = match kind.bytes {
        Bytes::Fixed(bytes) => bytes,
        Bytes::PerMacroblock(_) => header.bytes(),
    };
    let rows = header.rows.len();
    let is_dense = random.one_in(4);
    let mut writer = Writer {
        random,
        kind,
        scale: Scale::new(&header),
        header,
        dc_codes: kind.dc.list(),
        ac_codes: kind.ac.list(),
        run_codes: kind.runs.list(),
        has_luma,
        dc: [0; 3],
    };
    let start = out.len();
    for row in 0..rows {
        let at = (out.len() - start) as u32;
        out[0x170 + 4 * row..][..4].copy_from_slice(&at.to_be_bytes());
        out.extend(writer.row(is_dense));
    }
    if out.len() < bytes {
        out.resize(bytes, 0);
    }
    (out, writer.random)
}

impl Writer {
    fn row(&mut self, is_dense: bool) -> Vec<u8> {
        let mut bits = BitWriter::default();
        self.dc = [1 << (self.header.bit_depth + 2); 3];
        let mut quantizer = 1 + self.random.below(40);
        for _ in 0..self.header.columns() {
            if self.random.one_in(3) {
                quantizer = match self.random.one_in(4) {
                    true => 1 + self.random.below(1023),
                    false => 1 + self.random.below(60),
                };
            }
            if self.header.has_line_orders {
                bits.flag(self.random.one_in(2));
                bits.put(quantizer, 10);
            } else {
                bits.put(quantizer, 11);
            }
            bits.flag(self.has_luma);
            let places = match self.header.is_444 {
                true => &super::BLOCKS_444[..],
                false => &super::BLOCKS_422,
            };
            for &(plane, ..) in places {
                self.block(&mut bits, plane, quantizer, is_dense);
            }
        }
        // Rows start at multiples of 4.
        while bits.bytes.len() % 4 > 0 || !bits.is_aligned() {
            bits.flag(false);
        }
        bits.bytes
    }

    fn block(&mut self, bits: &mut BitWriter, plane: usize, quantizer: u32, is_dense: bool) {
        let gray = 1 << (self.header.bit_depth + 2);
        let change = self.random.signed(gray / 2) >> self.scale.dc_shift;
        let next = self.dc[plane] + (change << self.scale.dc_shift);
        let change = if (gray / 2..gray * 3 / 2).contains(&next) {
            change
        } else {
            0
        };
        self.dc[plane] += change << self.scale.dc_shift;
        let size = 32 - change.unsigned_abs().leading_zeros();
        bits.code(&self.dc_codes, size as u16);
        let value = if change < 0 { change - 1 } else { change };
        bits.put(value as u32 & ((1 << size) - 1), size);

        // So that the values stay in the range of the transform.
        let mut room = gray / 4;
        let count = match is_dense {
            true => self.random.below(64),
            false => self.random.below(6),
        };
        let weights = self.kind.weights[usize::from(plane > 0)];
        let mut at = 0;
        for _ in 0..count {
            let most = [257, 30, 8][self.random.below(3) as usize];
            let (code, length, value) = self.ac_codes[self.random.below(most) as usize];
            let (run_code, run_length, mut run) = self.run_codes[self.random.below(62) as usize];
            let is_large = value & IS_LARGE != 0;
            let large = match is_large {
                true => self.random.below(1 << self.scale.large_bits),
                false => 0,
            };
            let large = if self.random.one_in(2) { 0 } else { large };
            if value & HAS_RUN == 0 {
                run = 0;
            }
            let next = at + 1 + usize::from(run);
            if value == 0 || next > 63 {
                continue;
            }
            let level = i32::from(value & 0xff) + (large << 7) as i32;
            let size = i64::from(level) * i64::from(quantizer) * i64::from(weights[next]);
            let size = size >> self.scale.shift;
            if size > i64::from(room) {
                continue;
            }
            room -= size as i32;
            at = next;
            bits.put(code, length.into());
            bits.flag(self.random.one_in(2));
            if is_large {
                bits.put(large, self.scale.large_bits);
            }
            if value & HAS_RUN != 0 {
                bits.put(run_code, run_length.into());
            }
        }
        bits.code(&self.ac_codes, 0);
    }
}

/// `is_rgb` is for the kinds that can have red, green and blue. They can still have
/// luma then.
fn write(seed: u64, kinds: &[&'static Kind], is_rgb: bool, has_luma: bool) -> Vec<u8> {
    let mut random = Random::new(seed);
    let kind = kinds[seed as usize % kinds.len()];
    let is_rgb = is_rgb && matches!(kind.number, 1256 | 1270);
    let has_luma = is_rgb && has_luma;
    if !kind.has_fields {
        let out = head(&mut random, kind, None, is_rgb);
        return part(random, kind, has_luma, out).0;
    }
    let first = random.below(2) as u8;
    let head_1 = head(&mut random, kind, Some(first), is_rgb);
    let head_2 = head(&mut random, kind, Some(1 - first), is_rgb);
    let (mut out, random) = part(random, kind, has_luma, head_1);
    out.extend(part(random, kind, has_luma, head_2).0);
    out
}

const OPTIONS: [&str; 8] = [
    "-idct",
    "simple",
    "-f",
    "image2",
    "-pattern_type",
    "none",
    "-c:v",
    "dnxhd",
];

/// DNxHR HQX. FFmpeg had the wrong weights for it for a long time.
const HQX: u32 = 1271;

#[test]
#[ignore = "needs FFmpeg"]
fn random_dnxhr_matches_ffmpeg() {
    let is_known = |kind: &&Kind| kind.size.is_none() && kind.number != HQX;
    let kinds: Vec<_> = KINDS.iter().filter(is_known).collect();
    compare_with_ffmpeg(Codec::Dnxhd, "dnxhr", &OPTIONS, |seed| {
        write(seed, &kinds, seed % 8 < 4, true)
    });
}

/// These have only a few sizes, and all of them are large.
#[test]
#[ignore = "needs FFmpeg"]
fn random_dnxhd_matches_ffmpeg() {
    let kinds: Vec<_> = KINDS.iter().filter(|kind| kind.size.is_some()).collect();
    compare_with_ffmpeg(Codec::Dnxhd, "dnxhd", &OPTIONS, |seed| {
        write(seed, &kinds, seed % 2 == 0, true)
    });
}

/// For a version of FFmpeg that has the right weights. The streams in `tests/data` have
/// some of this too.
#[test]
#[ignore = "needs FFmpeg"]
fn random_dnxhr_hqx_matches_new_ffmpeg() {
    if std::env::var_os("VIDEO_TRACER_NEW_FFMPEG").is_none() {
        eprintln!("not compared without VIDEO_TRACER_NEW_FFMPEG");
        return;
    }
    let kinds: Vec<_> = KINDS.iter().filter(|kind| kind.number == HQX).collect();
    compare_with_ffmpeg(Codec::Dnxhd, "hqx.dnxhr", &OPTIONS, |seed| {
        write(seed, &kinds, false, false)
    });
}

/// FFmpeg 8.0 and older versions do not put these in the right order.
#[test]
fn red_green_and_blue() {
    let kinds: Vec<_> = KINDS.iter().filter(|kind| kind.number == 1270).collect();
    let [luma, rgb] = [false, true].map(|is_rgb| {
        let stream = write(1, &kinds, is_rgb, false);
        decode(Codec::Dnxhd, &stream).remove(0)
    });
    assert_eq!((luma.color().full_range, rgb.color().matrix), (false, 0));
    // The stream has red first, and the frame has green first.
    for (stored, plane) in [(0, 2), (1, 0), (2, 1)] {
        let [a, b] = [(&luma, stored), (&rgb, plane)].map(|(frame, plane)| frame.rows_16(plane));
        assert!(a.unwrap().eq(b.unwrap()));
    }
}
