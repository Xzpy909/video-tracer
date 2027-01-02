//! Writes images with random samples in many layouts, as the frames of AVI files.

use crate::old::random_screen::zlib;
use crate::random::{
    BitWriter, Random, add_index, avi, decode_avi, ffmpeg_as, for_each_seed, split_colors,
};
use crate::{ChromaFormat, Codec};

type Size = (usize, usize);

fn bytes(random: &mut Random, count: usize) -> Vec<u8> {
    (0..count).map(|_| random.below(256) as u8).collect()
}

fn size(random: &mut Random) -> Size {
    let mut side = || 1 + random.below(40) as usize;
    (side(), side())
}

/// Puts packets into files, and compares the frames with those of FFmpeg. `write` chooses one
/// of the layouts, and gets a function that writes one frame.
fn compare<W: FnMut(&mut Random) -> Vec<u8>>(
    extension: &str,
    (codec, name, decoder): (Codec, [u8; 4], &str),
    write: impl Fn(&mut Random) -> (Size, [u16; 3], W) + Sync,
) {
    for_each_seed(extension, |seed, path| {
        let random = &mut Random::new(seed);
        let (size, masks, mut write) = write(random);
        let packets = [write(random), write(random), write(random)];
        let mut file = avi(name, size, &[], &packets);
        if &name == b"PNG1" {
            file = add_index(file, [true, random.one_in(4), random.one_in(4)]);
        }
        std::fs::write(path, &file).unwrap();
        let frames = decode_avi(codec, &file);
        let has_masks = masks != [0; 3];
        let frame = &frames[0];
        let planes = frame.plane_count();
        let is_gray = frame.chroma_format() == ChromaFormat::Gray;
        let depth = frame.bit_depth(0);
        let name = match frame.chroma_format() {
            _ if is_gray && planes == 1 => "gray",
            _ if is_gray => "ya",
            _ if frame.color().matrix == 0 => ["gbrp", "gbrap"][planes - 3],
            ChromaFormat::Yuv444 => ["yuv444p", "yuva444p"][planes - 3],
            ChromaFormat::Yuv440 => "yuv440p",
            ChromaFormat::Yuv422 => "yuv422p",
            ChromaFormat::Yuv420 => "yuv420p",
            ChromaFormat::Yuv411 => "yuv411p",
            _ => "yuv410p",
        };
        let name = match depth {
            8 if name == "ya" => "ya8".to_string(),
            8 => name.to_string(),
            _ => format!("{name}{depth}le"),
        };
        let mut options = vec!["-sws_flags", "bitexact+accurate_rnd"];
        if !has_masks {
            options.extend(["-pix_fmt", &name]);
        }
        // FFmpeg's AVX code for some conversions writes past the end of small planes.
        let input = ["-cpuflags", "0", "-c:v", decoder];
        let mut expected = ffmpeg_as(path, &input, &options);
        let pixels = size.0 * size.1;
        if has_masks {
            expected = split_colors(&expected, pixels, false, masks);
        } else if name.starts_with("ya") {
            // FFmpeg has both samples of a pixel next to each other.
            let bytes = if depth == 8 { 1 } else { 2 };
            let frames = expected.chunks(2 * bytes * pixels);
            let planes = frames.flat_map(|frame| {
                [0, 1].into_iter().flat_map(move |plane| {
                    frame
                        .chunks(bytes)
                        .skip(plane)
                        .step_by(2)
                        .flatten()
                        .copied()
                })
            });
            expected = planes.collect();
        }
        (frames, expected)
    });
}

fn png_chunk(name: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let size = (contents.len() as u32).to_be_bytes();
    // The checksum is not looked at.
    [&size, &name[..], contents, &[0; 4]].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_png_matches_ffmpeg() {
    compare_png("png.avi", *b"MPNG");
}

/// Here an image can be the difference from the last one.
#[test]
#[ignore = "needs FFmpeg"]
fn random_core_png_matches_ffmpeg() {
    compare_png("corepng.avi", *b"PNG1");
}

fn compare_png(extension: &str, name: [u8; 4]) {
    compare(extension, (Codec::Png, name, "png"), |random| {
        const KINDS: [(u8, u8, usize); 15] = [
            (0, 1, 1),
            (0, 2, 1),
            (0, 4, 1),
            (0, 8, 1),
            (0, 16, 1),
            (2, 8, 3),
            (2, 16, 3),
            (3, 1, 1),
            (3, 2, 1),
            (3, 4, 1),
            (3, 8, 1),
            (4, 8, 2),
            (4, 16, 2),
            (6, 8, 4),
            (6, 16, 4),
        ];
        let size = size(random);
        let (kind, bits, channels) = loop {
            let kind = KINDS[random.below(15) as usize];
            // FFmpeg adds numbers with fewer bits in a way of its own.
            if kind.1 >= 8 || &name == b"MPNG" {
                break kind;
            }
        };
        let is_interlaced = random.one_in(2);
        // FFmpeg adds numbers with 16 bits in the wrong order of bytes, and nothing if the
        // image is interlaced.
        let has_difference =
            matches!(kind, 2 | 6) && bits == 8 && !is_interlaced && random.one_in(3);
        let has_opacity = match kind {
            0 | 2 => bits >= 8 && random.one_in(2),
            3 => random.one_in(2),
            _ => false,
        };
        let write = move |random: &mut Random| {
            let mut rows = Vec::new();
            let passes: &[[usize; 4]] = match is_interlaced {
                true => &super::png::PASSES,
                false => &[[0, 0, 1, 1]],
            };
            let is_flat = random.one_in(2);
            for &[left, top, right, down] in passes {
                let width = size.0.saturating_sub(left).div_ceil(right);
                for _ in (top..size.1).step_by(down).filter(|_| width > 0) {
                    let row = (width * channels * usize::from(bits)).div_ceil(8);
                    rows.push(random.below(5) as u8);
                    match is_flat {
                        // So that there is something to hide.
                        true => rows.extend((0..row).map(|_| random.below(2) as u8)),
                        false => rows.extend(bytes(random, row)),
                    }
                }
            }
            let [width, height] = [size.0, size.1].map(|side| (side as u32).to_be_bytes());
            let filter = if has_difference { 64 } else { 0 };
            let facts = [bits, kind, 0, filter, is_interlaced.into()];
            let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
            file.extend(png_chunk(b"IHDR", &[&width, &height, &facts[..]].concat()));
            if kind == 3 {
                file.extend(png_chunk(b"PLTE", &bytes(random, 3 << bits)));
            }
            if has_opacity {
                let contents = match kind {
                    3 => bytes(random, 1 << bits),
                    _ if random.one_in(2) => vec![0; 2 * channels],
                    _ => (0..channels).flat_map(|_| [0, 1]).collect(),
                };
                file.extend(png_chunk(b"tRNS", &contents));
            }
            let packed = zlib(random, &rows);
            let at = random.below(packed.len() as u32) as usize;
            file.extend(png_chunk(b"IDAT", &packed[..at]));
            file.extend(png_chunk(b"IDAT", &packed[at..]));
            file.extend(png_chunk(b"IEND", &[]));
            file
        };
        (size, [0; 3], write)
    });
}

/// Packs bytes with PackBits, in a random way.
fn pack_bits(random: &mut Random, mut data: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    while !data.is_empty() {
        let same = data.iter().take_while(|&&byte| byte == data[0]).count();
        if same > 1 && random.one_in(2) {
            let count = same.min(2 + random.below(127) as usize);
            output.extend([(257 - count) as u8, data[0]]);
            data = &data[count..];
        } else {
            let count = data.len().min(1 + random.below(128) as usize);
            output.push(count as u8 - 1);
            output.extend(&data[..count]);
            data = &data[count..];
        }
        if random.one_in(20) {
            output.push(128);
        }
    }
    output
}

/// Packs bytes with LZW. Strings are not always as long as they could be.
fn lzw(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut output = BitWriter::default();
    output.put(256, 9);
    let mut known: Vec<Vec<u8>> = Vec::new();
    let mut bits = 9;
    let mut at = 0;
    while at < data.len() {
        let rest = &data[at..];
        let found = known
            .iter()
            .enumerate()
            .filter(|(_, text)| rest.starts_with(text));
        let longest = found.max_by_key(|(_, text)| text.len());
        let (code, count) = match longest {
            Some((index, text)) if !random.one_in(5) => (index + 258, text.len()),
            _ => (rest[0].into(), 1),
        };
        output.put(code as u32, bits);
        at += count;
        if at < data.len() {
            known.push(rest[..=count].to_vec());
        }
        // The decoder is one behind, and the size changes one code early.
        bits = match known.len() + 257 {
            0..511 => 9,
            511..1023 => 10,
            1023..2047 => 11,
            _ => 12,
        };
        if known.len() == 4093 - 257 || random.one_in(3000) {
            output.put(256, bits);
            known.clear();
            bits = 9;
        }
    }
    output.put(257, bits);
    output.bytes
}

/// Puts an image together. Facts are their name, the size of a number and the numbers.
fn tiff(is_big: bool, facts: &[(u16, u16, Vec<u32>)], strips: &[Vec<u8>]) -> Vec<u8> {
    let short = |n: u32| match is_big {
        true => (n as u16).to_be_bytes(),
        false => (n as u16).to_le_bytes(),
    };
    let long = |n: u32| {
        if is_big {
            n.to_be_bytes()
        } else {
            n.to_le_bytes()
        }
    };
    let mut file = if is_big { b"MM\0\x2a" } else { b"II\x2a\0" }.to_vec();
    file.extend([0; 4]);
    let mut starts = Vec::new();
    for strip in strips {
        starts.push(file.len() as u32);
        file.extend(strip);
    }
    let sizes = strips.iter().map(|strip| strip.len() as u32).collect();
    let mut facts = facts.to_vec();
    facts.extend([(273, 4, starts), (279, 4, sizes)]);
    facts.sort_by_key(|fact| fact.0);
    let mut list = short(facts.len() as u32).to_vec();
    for (name, kind, values) in &facts {
        let data: Vec<u8> = match kind {
            3 => values.iter().flat_map(|&value| short(value)).collect(),
            _ => values.iter().flat_map(|&value| long(value)).collect(),
        };
        list.extend(short(u32::from(*name)));
        list.extend(short(u32::from(*kind)));
        list.extend(long(values.len() as u32));
        if data.len() <= 4 {
            list.extend(&data);
            list.resize(2 + (list.len() - 2).next_multiple_of(12), 0);
        } else {
            list.extend(long(file.len() as u32));
            file.extend(&data);
        }
    }
    list.extend([0; 4]);
    let start = file.len() as u32;
    file[4..8].copy_from_slice(&long(start));
    file.extend(list);
    file
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tiff_matches_ffmpeg() {
    compare("tiff.avi", (Codec::Tiff, *b"tiff", "tiff"), |random| {
        // What a pixel is, and the number of bits and samples.
        const KINDS: [(u32, u32, usize); 21] = [
            (0, 1, 1),
            (1, 1, 1),
            (0, 2, 1),
            (1, 4, 1),
            (0, 8, 1),
            (1, 8, 1),
            (1, 12, 1),
            (0, 16, 1),
            (1, 16, 1),
            (1, 8, 2),
            (1, 16, 2),
            (2, 8, 3),
            (2, 16, 3),
            (2, 8, 4),
            (2, 16, 4),
            (3, 1, 1),
            (3, 2, 1),
            (3, 4, 1),
            (3, 8, 1),
            (5, 8, 4),
            (6, 8, 3),
        ];
        let mut size = size(random);
        let (meaning, depth, channels) = KINDS[random.below(21) as usize];
        let is_big = random.one_in(2);
        let is_planar = meaning == 2 && random.one_in(2);
        let (across, down) = match meaning {
            6 => [(1, 1), (2, 1), (1, 2), (2, 2), (4, 1), (4, 4)][random.below(6) as usize],
            _ => (1, 1),
        };
        // FFmpeg takes samples from the wrong places at the edge otherwise.
        size = (
            size.0.next_multiple_of(across),
            size.1.next_multiple_of(down),
        );
        let compression = match depth {
            // FFmpeg shows nothing for Deflate here.
            12 => [1, 5, 32773][random.below(3) as usize],
            _ => [1, 5, 8, 32773, 32946][random.below(5) as usize],
        };
        // FFmpeg unpacks some of these into places that it turns around afterwards.
        let is_reversed = depth >= 8 && random.one_in(3);
        let has_difference = matches!(depth, 8 | 16) && meaning != 6 && random.one_in(2);
        let per_strip = (1 + random.below(size.1 as u32) as usize).next_multiple_of(down);
        let write = move |random: &mut Random| {
            let (width, height) = size;
            let row = match meaning {
                6 => width.div_ceil(across) * (across * down + 2),
                _ if is_planar => width * depth as usize / 8,
                _ => (width * channels * depth as usize).div_ceil(8),
            };
            let planes = if is_planar { channels } else { 1 };
            let range = [2, 256][random.below(2) as usize];
            let mut strips = Vec::new();
            for _ in 0..planes {
                for first in (0..height).step_by(per_strip) {
                    let rows = per_strip.min(height - first).div_ceil(down);
                    let data: Vec<u8> =
                        (0..rows * row).map(|_| random.below(range) as u8).collect();
                    let mut strip = match compression {
                        1 => data,
                        5 => lzw(random, &data),
                        // Runs end with the row.
                        32773 => data
                            .chunks(row)
                            .flat_map(|row| pack_bits(random, row))
                            .collect(),
                        _ => zlib(random, &data),
                    };
                    if is_reversed {
                        strip
                            .iter_mut()
                            .for_each(|byte| *byte = byte.reverse_bits());
                    }
                    strips.push(strip);
                }
            }
            let mut facts = vec![
                (256, 3, vec![width as u32]),
                (257, 4, vec![height as u32]),
                (258, 3, vec![depth; channels]),
                (259, 3, vec![compression]),
                (262, 3, vec![meaning]),
                (266, 3, vec![if is_reversed { 2 } else { 1 }]),
                (277, 3, vec![channels as u32]),
                (278, 3, vec![per_strip as u32]),
                (284, 3, vec![if is_planar { 2 } else { 1 }]),
                (317, 3, vec![if has_difference { 2 } else { 1 }]),
            ];
            if meaning == 3 {
                let colors = (0..3 << depth).map(|_| random.below(0x10000)).collect();
                facts.push((320, 3, colors));
            }
            if meaning == 6 {
                facts.push((530, 3, vec![across as u32, down as u32]));
            }
            tiff(is_big, &facts, &strips)
        };
        (size, [0; 3], write)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_targa_matches_ffmpeg() {
    compare("targa.avi", (Codec::Targa, *b"tga ", "targa"), |random| {
        let size = size(random);
        let (kind, bits) =
            [(1, 8), (3, 8), (2, 15), (2, 16), (2, 24), (2, 32)][random.below(6) as usize];
        let has_runs = random.one_in(2);
        let mut flags = (random.below(16) << 4) as u8;
        if flags >> 6 == 3 {
            // FFmpeg takes both bits for two rows.
            flags &= 0xbf;
        }
        if bits == 15 {
            // FFmpeg does not mirror these.
            flags &= 0xef;
        }
        let color_bits = [15, 16, 24, 32][random.below(4) as usize];
        let masks = match bits {
            15 | 16 => [0x7c00, 0x3e0, 0x1f],
            _ => [0; 3],
        };
        let write = move |random: &mut Random| {
            let first = random.below(200) as u8;
            let colors = match kind {
                1 => 1 + random.below(256 - u32::from(first)) as usize,
                _ => 0,
            };
            let name = random.below(20) as usize;
            let mut file = vec![0; 18];
            file[0] = name as u8;
            file[2] = kind + if has_runs { 8 } else { 0 };
            if kind == 1 {
                file[1] = 1;
                file[3] = first;
                file[5..7].copy_from_slice(&(colors as u16).to_le_bytes());
                file[7] = color_bits;
            }
            file[12] = size.0 as u8;
            file[14] = size.1 as u8;
            file[16] = bits;
            file[17] = flags;
            file.extend(bytes(random, name));
            file.extend(bytes(random, colors * usize::from(color_bits).div_ceil(8)));
            let pixel = usize::from(bits).div_ceil(8);
            let mut left = size.0 * size.1;
            let mut index = || {
                let mut data = bytes(random, pixel);
                if kind == 1 {
                    // The other numbers have no color.
                    data[0] = first + (usize::from(data[0]) % colors) as u8;
                }
                data
            };
            if !has_runs {
                file.extend((0..left).flat_map(|_| index()));
                return file;
            }
            while left > 0 {
                let code = index()[0];
                let count = left.min(usize::from(code & 127) + 1);
                let is_same = count.is_multiple_of(2);
                file.push(count as u8 - 1 + if is_same { 128 } else { 0 });
                for _ in 0..if is_same { 1 } else { count } {
                    file.extend(index());
                }
                left -= count;
            }
            file
        };
        (size, masks, write)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_bmp_matches_ffmpeg() {
    compare("bmp.avi", (Codec::Bmp, *b"BMP ", "bmp"), |random| {
        let size = size(random);
        let layouts: [(u16, [u32; 4]); 11] = [
            (1, [0; 4]),
            (4, [0; 4]),
            (8, [0; 4]),
            (16, [0; 4]),
            (16, [0xf800, 0x7e0, 0x1f, 0]),
            (16, [0xf00, 0xf0, 0xf, 0]),
            (24, [0; 4]),
            (32, [0; 4]),
            (32, [0xff00_0000, 0xff_0000, 0xff00, 0xff]),
            (32, [0xff_0000, 0xff00, 0xff, 0]),
            (32, [0xff, 0xff00, 0xff_0000, 0xff00_0000]),
        ];
        let (bits, masks) = layouts[random.below(11) as usize];
        let is_old = bits <= 24 && masks == [0; 4] && random.one_in(3);
        let is_first_row_first = !is_old && random.one_in(3);
        let colors = match (bits, masks[0]) {
            (16, 0) => [0x7c00, 0x3e0, 0x1f],
            (16, _) => [0, 1, 2].map(|index| masks[index] as u16),
            _ => [0; 3],
        };
        let write = move |random: &mut Random| {
            let (width, height) = (size.0 as i32, size.1 as i32);
            let stride = (size.0 * usize::from(bits)).div_ceil(32) * 4;
            let palette = match bits {
                1..=8 => bytes(random, if is_old { 3 } else { 4 } << bits),
                _ => vec![],
            };
            let mut header = match is_old {
                true => vec![
                    12,
                    0,
                    0,
                    0,
                    width as u8,
                    0,
                    height as u8,
                    0,
                    1,
                    0,
                    bits as u8,
                    0,
                ],
                false => {
                    let height = if is_first_row_first { -height } else { height };
                    let compression = if masks == [0; 4] { 0 } else { 3 };
                    let plane = i32::from(bits) << 16 | 1;
                    let numbers = [108, width, height, plane, compression, 0, 0, 0, 0, 0];
                    let numbers = numbers.iter().flat_map(|n| n.to_le_bytes());
                    let masks = masks.iter().flat_map(|mask| mask.to_le_bytes());
                    numbers.chain(masks).collect()
                }
            };
            if !is_old {
                header.resize(108, 0);
            }
            header.extend(&palette);
            let start = 14 + header.len();
            let pixels = bytes(random, stride * size.1);
            let total = (start + pixels.len()) as u32;
            let first = [&b"BM"[..], &total.to_le_bytes(), &[0; 4], &[start as u8]].concat();
            let first = [&first, &[(start >> 8) as u8, 0, 0][..]].concat();
            [first, header, pixels].concat()
        };
        (size, colors, write)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_dpx_matches_ffmpeg() {
    compare("dpx.avi", (Codec::Dpx, *b"dpx ", "dpx"), |random| {
        // What a pixel is, the number of bits and samples, and how words are filled.
        const KINDS: [(u8, u8, usize, u8); 23] = [
            (6, 8, 1, 0),
            (4, 8, 1, 1),
            (50, 8, 3, 0),
            (51, 8, 4, 0),
            (52, 8, 4, 1),
            (100, 8, 2, 0),
            (102, 8, 3, 0),
            (103, 8, 4, 0),
            (6, 10, 1, 1),
            (6, 10, 1, 2),
            (50, 10, 3, 1),
            (50, 10, 3, 2),
            (51, 10, 4, 1),
            (51, 10, 4, 2),
            (6, 12, 1, 0),
            (6, 12, 1, 1),
            (50, 12, 3, 0),
            (50, 12, 3, 1),
            (50, 12, 3, 2),
            (51, 12, 4, 0),
            (51, 12, 4, 1),
            (50, 16, 3, 0),
            (51, 16, 4, 1),
        ];
        let mut size = size(random);
        let (kind, bits, channels, packing) = KINDS[random.below(23) as usize];
        let is_big = kind >= 100 || random.one_in(2);
        match kind {
            100 => size.0 = size.0.next_multiple_of(2),
            // FFmpeg does not skip what fills the last word of a row here.
            102 => size.0 = size.0.next_multiple_of(4),
            _ => {}
        }
        let samples = size.0 * channels;
        let row = match (bits, packing) {
            (8, _) => samples,
            (10, _) => samples.div_ceil(3) * 4,
            (12, 0) => (samples * 12).div_ceil(32) * 4,
            _ => 2 * samples,
        };
        let row = match random.one_in(3) {
            true => row,
            false => row.next_multiple_of(4),
        };
        let is_dense = bits == 10 && random.one_in(3);
        let write = move |random: &mut Random| {
            let start = 2048 + random.below(100) as usize;
            let size_of_pixels = match is_dense {
                true => (samples * size.1).div_ceil(3) * 4,
                false => row * size.1,
            };
            let mut file = vec![0; start];
            let order = |bytes: [u8; 4]| match is_big {
                true => bytes,
                false => [bytes[3], bytes[2], bytes[1], bytes[0]],
            };
            let mut long = |at: usize, value: u32| {
                file[at..at + 4].copy_from_slice(&order(value.to_be_bytes()));
            };
            long(0, u32::from_be_bytes(*b"SDPX"));
            long(4, start as u32);
            // FFmpeg looks for the end of the image with the size of the file.
            long(16, (start + size_of_pixels) as u32);
            long(660, u32::MAX);
            long(772, size.0 as u32);
            long(776, size.1 as u32);
            long(804, u32::from(packing) << if is_big { 16 } else { 0 });
            long(1920, u32::MAX);
            long(1952, u32::MAX);
            file[8..12].copy_from_slice(b"V2.0");
            file[800] = kind;
            file[803] = bits;
            if is_dense {
                match random.one_in(2) {
                    true => file[160..178].copy_from_slice(b"Lasergraphics Inc."),
                    false => file[1556..1563].copy_from_slice(b"Scanity"),
                }
            }
            file.extend(bytes(random, size_of_pixels));
            if (bits, packing) == (10, 2) {
                // FFmpeg mixes the two bits that are not used into the last color.
                let first = if is_big { 0 } else { 3 };
                let words = file[start..].as_chunks_mut::<4>().0.iter_mut();
                words.for_each(|word| word[first] &= 0x3f);
            }
            file
        };
        (size, [0; 3], write)
    });
}
