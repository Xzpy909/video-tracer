//! Writes pictures with random samples in all layouts.

use super::layout::{self, Values};
use crate::Codec;
use crate::picture::ChromaFormat;
use crate::random::{Random, avi_with_depth, decode_avi, ffmpeg_as, for_each_seed};

/// What FFmpeg has to do to give the same samples.
enum Output {
    /// Convert them to another format, without any loss.
    As(&'static str),
    /// Give numbers with 16 bits, which are shifted to the left by this many here.
    Shifted(u32),
    /// Give numbers with these masks for red, green and blue.
    Masks([u16; 3]),
}
use Output::{As, Masks, Shifted};

/// The name, the bits per pixel, the decoder and its output.
const LAYOUTS: &[(&[u8; 4], usize, &str, Output)] = &[
    (b"\0\0\0\0", 24, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 32, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 1, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 2, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 4, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 8, "rawvideo", As("gbrp")),
    (b"\0\0\0\0", 16, "rawvideo", Masks([0x7c00, 0x3e0, 0x1f])),
    (b"\x03\0\0\0", 16, "rawvideo", Masks([0xf800, 0x7e0, 0x1f])),
    (b"raw ", 24, "rawvideo", As("gbrp")),
    (b"raw ", 32, "rawvideo", As("gbrap")),
    (b"YUY2", 16, "rawvideo", As("yuv422p")),
    (b"yuv2", 16, "rawvideo", As("yuv422p")),
    (b"YVYU", 16, "rawvideo", As("yuv422p")),
    (b"UYVY", 16, "rawvideo", As("yuv422p")),
    (b"cyuv", 16, "rawvideo", As("yuv422p")),
    (b"AV1x", 16, "rawvideo", As("yuv422p")),
    (b"AVRn", 24, "avrn", As("yuv422p")),
    (b"AVUI", 24, "avui", As("yuv422p")),
    (b"AVUI", 32, "avui", As("yuva422p")),
    (b"FRWU", 24, "frwu", As("yuv422p")),
    (b"M101", 24, "m101", As("")),
    (b"v210", 20, "v210", As("yuv422p10le")),
    (b"bxy2", 20, "v210", As("yuv422p10le")),
    (b"C210", 20, "v210", As("yuv422p10le")),
    (b"012v", 20, "012v", Shifted(6)),
    (b"v21x", 20, "v210x", Shifted(6)),
    (b"Y216", 32, "targa_y216", Shifted(2)),
    (b"v308", 24, "v308", As("yuv444p")),
    (b"v408", 32, "v408", As("yuva444p")),
    (b"v410", 32, "v410", As("yuv444p10le")),
    (b"y408", 32, "rawvideo", As("yuva444p")),
    (b"AYUV", 32, "rawvideo", As("yuva444p")),
    (b"Y210", 32, "rawvideo", As("yuv422p10le")),
    (b"Y410", 32, "rawvideo", As("yuv444p10le")),
    (b"Y416", 64, "rawvideo", As("yuv444p16le")),
    (b"Y411", 12, "rawvideo", As("yuv411p")),
    (b"Y41P", 12, "y41p", As("yuv411p")),
    (b"yuv4", 12, "yuv4", As("yuv420p")),
    (b"I420", 12, "rawvideo", As("yuv420p")),
    (b"YV12", 12, "rawvideo", As("yuv420p")),
    (b"YVU9", 9, "rawvideo", As("yuv410p")),
    (b"YUV9", 9, "rawvideo", As("yuv410p")),
    (b"Y41B", 12, "rawvideo", As("yuv411p")),
    (b"YV16", 16, "rawvideo", As("yuv422p")),
    (b"Y42B", 16, "rawvideo", As("yuv422p")),
    (b"I440", 16, "rawvideo", As("yuv440p")),
    (b"YV24", 24, "rawvideo", As("yuv444p")),
    (b"I444", 24, "rawvideo", As("yuv444p")),
    (b"YUVA", 32, "rawvideo", As("yuva444p")),
    (b"I40A", 32, "rawvideo", As("yuva420p")),
    (b"I42A", 32, "rawvideo", As("yuva422p")),
    (b"I0AL", 32, "rawvideo", As("yuv420p10le")),
    (b"I29B", 32, "rawvideo", As("yuv422p9le")),
    (b"I4CB", 32, "rawvideo", As("yuv444p12le")),
    (b"I0FL", 32, "rawvideo", As("yuv420p16le")),
    (b"NV12", 12, "rawvideo", As("yuv420p")),
    (b"NV21", 12, "rawvideo", As("yuv420p")),
    (b"Y800", 8, "rawvideo", As("gray")),
    (b"b16g", 16, "rawvideo", As("gray16le")),
    (b"L555", 16, "rawvideo", Masks([0x7c00, 0x3e0, 0x1f])),
    (b"L565", 16, "rawvideo", Masks([0xf800, 0x7e0, 0x1f])),
    (b"B565", 16, "rawvideo", Masks([0xf800, 0x7e0, 0x1f])),
    (b"24BG", 24, "rawvideo", As("gbrp")),
    (b"bxrg", 24, "rawvideo", As("gbrp")),
    (b"RGBA", 32, "rawvideo", As("gbrap")),
    (b"BGRA", 32, "rawvideo", As("gbrap")),
    (b"ABGR", 32, "rawvideo", As("gbrap")),
    (b"RV32", 32, "rawvideo", As("gbrp")),
    (b"b48r", 48, "rawvideo", As("gbrp16le")),
    (b"b64a", 64, "rawvideo", As("gbrap16le")),
    (b"r210", 32, "r210", As("gbrp10le")),
    (b"R10k", 32, "r10k", As("gbrp10le")),
    (b"r10k", 32, "r10k", As("gbrp10le")),
    (b"AVrp", 32, "avrp", As("gbrp10le")),
    (b"Y3\x0b\x0c", 32, "rawvideo", As("yuv420p12le")),
    (b"\x0a\x0a3Y", 32, "rawvideo", As("yuv422p10le")),
    (b"Y4\0\x10", 32, "rawvideo", As("yuva444p16le")),
    (b"G3\0\x0e", 32, "rawvideo", As("gbrp14le")),
    (b"\x0c\x004G", 32, "rawvideo", As("gbrap12le")),
    (b"RGB\x0f", 32, "rawvideo", Masks([0x7c00, 0x3e0, 0x1f])),
    (b"BGR\x10", 32, "rawvideo", Masks([0x1f, 0x7e0, 0xf800])),
    (b"RGB\x0c", 32, "rawvideo", Masks([0xf00, 0xf0, 0xf])),
    (b"BGR\0", 32, "rawvideo", As("gbrp")),
    (b"\0RGB", 32, "rawvideo", As("gbrp")),
    (b"RGB0", 48, "rawvideo", As("gbrp16le")),
    (b"0BGR", 48, "rawvideo", As("gbrp16le")),
    (b"0RGB", 48, "rawvideo", As("gbrp16le")),
    (b"@BRA", 64, "rawvideo", As("gbrap16le")),
    (b"RBA@", 64, "rawvideo", As("gbrap16le")),
    (b"PAL\x08", 8, "rawvideo", As("gbrp")),
];

fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

/// The configuration, and how many bytes a packet has if it is special.
fn special(
    random: &mut Random,
    name: &[u8; 4],
    bits: usize,
    (width, height): (usize, usize),
) -> (Vec<u8>, Option<usize>) {
    let row = 2 * width;
    match name {
        b"\0\0\0\0" if bits <= 8 => {
            let config = bytes(random, 4 << bits);
            let stride = (width * bits).div_ceil(32) * 4;
            (config, Some(stride * height))
        }
        b"\0\0\0\0" | b"\x03\0\0\0" => {
            let stride = (width * bits).div_ceil(32) * 4;
            (Vec::new(), Some(stride * height))
        }
        b"PAL\x08" => (Vec::new(), Some(width * height + 1024)),
        b"AVRn" => {
            let mut config = bytes(random, 56);
            config[4] = 24;
            if random.one_in(2) {
                config[28..32].copy_from_slice(b"1:1(");
                config[52] = random.below(3) as u8;
            }
            (
                config,
                Some(row * (height + 2 * random.below(8) as usize) + 4),
            )
        }
        b"AVUI" => {
            let mut config = b"\0\0\0\x18APRGAPRG0001".to_vec();
            config.extend([0, 0, 0, 1 + random.below(2) as u8, 0, 0, 0, 0]);
            if random.one_in(3) {
                config.splice(0..0, b"\0\0\0\x0cACLRACLR".iter().copied());
            }
            let hidden = if height == 486 { 10 } else { 16 };
            (config, Some(2 * (row * (height + hidden) + 4) + 4))
        }
        b"M101" => {
            let depth = [8, 10][random.below(2) as usize];
            let least = if depth == 8 {
                row
            } else {
                width.div_ceil(16) * 40
            };
            let stride = least + random.below(20) as usize;
            let numbers = [0, 0, depth, random.below(4), 0, stride as u32];
            let config = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
            (config, Some(stride * height))
        }
        b"v210" | b"bxy2" | b"C210" => {
            let count = [48, 24, 12, 6][random.below(4) as usize];
            let mut size = width.next_multiple_of(count) * 8 / 3 * height;
            if name == b"bxy2" && random.one_in(2) {
                size = (width * height).next_multiple_of(6) * 8 / 3;
            }
            (Vec::new(), Some(size))
        }
        b"012v" => {
            let gap = [0, 4, 12][random.below(3) as usize];
            (Vec::new(), Some((width * 8 / 3 + gap) * height))
        }
        b"v21x" => (Vec::new(), Some(width * height * 8 / 3 + 4)),
        b"Y216" => (Vec::new(), Some(4 * width.next_multiple_of(4) * height)),
        b"r210" | b"AVrp" => (Vec::new(), Some(4 * width.next_multiple_of(64) * height)),
        b"R10k" if random.one_in(2) => {
            let mut config = b"\0\0\0\x0cDpxE\0\0\0\0".to_vec();
            config[11] = random.below(2) as u8;
            (config, None)
        }
        b"FRWU" => (Vec::new(), Some(4 + 16 + row * height)),
        _ => (Vec::new(), None),
    }
}

/// The number of bytes of the usual layouts.
fn usual_size(name: &[u8; 4], bits: usize, (width, height): (usize, usize)) -> usize {
    use layout::Kind;
    let layout = layout::find(*name, bits as u16, &[]).unwrap();
    let values = match layout.kind {
        Kind::Groups(groups, _) => {
            let row = layout
                .values
                .bytes(width.div_ceil(groups.pixels()) * groups.size);
            return row * height;
        }
        Kind::PairsOfRows => 6 * width.div_ceil(2) * height.div_ceil(2),
        Kind::Numbers(_) => unreachable!("this is special"),
        Kind::Planes { chroma, .. } | Kind::TwoPlanes { chroma, .. } => {
            let (x, y) = chroma.shifts(1);
            let others = match layout.kind {
                Kind::Planes { count, .. } => count,
                _ => 3,
            };
            let chroma = match chroma {
                ChromaFormat::Gray => 0,
                _ => 2 * width.div_ceil(1 << x) * height.div_ceil(1 << y),
            };
            width * height * if others == 4 { 2 } else { 1 } + chroma
        }
    };
    layout.values.bytes(values)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_uncompressed_matches_ffmpeg() {
    for_each_seed("uncompressed.avi", |seed, path| {
        let (name, bits, decoder, output) = &LAYOUTS[seed as usize % LAYOUTS.len()];
        let random = &mut Random::new(seed);
        let [mut width, mut height] = [(); 2].map(|()| 2 * (4 + random.below(30) as usize));
        match *name {
            b"AVUI" if random.one_in(3) => height = 486,
            b"Y41P" => width = width.next_multiple_of(8),
            // FFmpeg takes this many pixels from each packet.
            b"v21x" => width = width.next_multiple_of(6),
            // The last Cr of an odd width stays as it is in FFmpeg.
            b"yuv2" => {}
            b"AVUI" | b"FRWU" | b"AVRn" | b"Y216" | b"M101" | b"yuv4" | b"bxy2" => {}
            _ if random.one_in(2) => {
                width += random.below(2) as usize;
                height += random.below(2) as usize;
            }
            _ => {}
        }
        let size = (width, height);
        let (config, packet_size) = special(random, name, *bits, size);
        let packet_size = packet_size.unwrap_or_else(|| {
            let extra = if random.one_in(3) {
                random.below(99)
            } else {
                0
            };
            usual_size(name, *bits, size) + extra as usize
        });
        let packet = |_| {
            let mut data = bytes(random, packet_size);
            match *name {
                b"FRWU" => {
                    let field = (width * height) as u32;
                    data[..4].copy_from_slice(b"FRW1");
                    data[8..12].copy_from_slice(&field.to_le_bytes());
                    let at = 12 + field as usize;
                    data[at + 4..at + 8].copy_from_slice(&field.to_le_bytes());
                }
                // Only 14 bits are used.
                b"Y216" => data
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .for_each(|pair| pair[1] &= 0x3f),
                _ => {
                    let layout = layout::find(**name, *bits as u16, &config).unwrap();
                    if let Values::Words {
                        is_big,
                        drop: 0,
                        bits: depth,
                    } = layout.values
                    {
                        // FFmpeg does not look at the bits above.
                        let mask = (0xffff_u16 >> (16 - depth) >> 8) as u8;
                        let pairs = data.as_chunks_mut::<2>().0.iter_mut();
                        pairs.for_each(|pair| pair[usize::from(!is_big)] &= mask);
                    }
                }
            }
            data
        };
        let packets: Vec<_> = (0..2).map(packet).collect();
        let file = avi_with_depth(**name, *bits, size, &config, &packets);
        std::fs::write(path, &file).unwrap();
        let codec = match *name {
            b"Y216" => Codec::CineWave,
            _ => Codec::Uncompressed,
        };
        let frames = decode_avi(codec, &file);
        let mut options = vec!["-c:v", *decoder];
        if *name == b"bxy2" {
            // FFmpeg's AVX code writes past the end of the planes here.
            options.extend(["-cpuflags", "0"]);
        }
        let mut output_options = vec!["-sws_flags", "bitexact+accurate_rnd"];
        match output {
            As("") if config[8] == 8 => output_options.extend(["-pix_fmt", "yuv422p"]),
            As("") => {}
            As(format) => output_options.extend(["-pix_fmt", format]),
            _ => {}
        }
        let mut expected = ffmpeg_as(path, &options, &output_options);
        match output {
            As(_) => {}
            Shifted(count) => {
                for pair in expected.as_chunks_mut().0 {
                    *pair = (u16::from_le_bytes(*pair) >> count).to_le_bytes();
                }
            }
            Masks(masks) => {
                let is_big = **name == *b"B565";
                let pixels = expected.chunks_exact(2 * width * height);
                let planes = pixels.flat_map(|frame| {
                    [masks[1], masks[2], masks[0]]
                        .into_iter()
                        .flat_map(move |mask| {
                            frame.as_chunks().0.iter().map(move |&pair| {
                                let pixel = match is_big {
                                    true => u16::from_be_bytes(pair),
                                    false => u16::from_le_bytes(pair),
                                };
                                let value = u32::from((pixel & mask) >> mask.trailing_zeros());
                                let bits = mask.count_ones();
                                ((value << 8 | value << 8 >> bits) >> bits) as u8
                            })
                        })
                });
                expected = planes.collect();
            }
        }
        (frames, expected)
    });
}
