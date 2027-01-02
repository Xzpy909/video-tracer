//! Writes videos with random contents.

use std::fs;

use super::ylc;
use crate::old::{SmallBits, bytes, contents, unpack, zlib};
use crate::random::{
    BitWriter, Random, add_index, avi, decode_avi, ffmpeg, ffmpeg_has, for_each_seed,
};
use crate::{Codec, Decoder};

/// Writes videos in one format. `write` gives what the container has about the video, the kind
/// of pixels that FFmpeg makes of it if these are mixed, and the packets.
fn compare(
    (codec, fourcc): (Codec, [u8; 4]),
    name: &str,
    write: impl Fn(&mut Random, (usize, usize)) -> (Vec<u8>, &'static str, Vec<Vec<u8>>) + Sync,
) {
    for_each_seed(&format!("{name}.avi"), |seed, path| {
        let mut random = Random::new(seed);
        let [width, height] = [(); 2].map(|()| 1 + random.below(40) as usize);
        // Chroma often needs a multiple of 2 or 4.
        let size = match random.one_in(4) {
            true => (width, height),
            false => (width.next_multiple_of(4), height.next_multiple_of(2)),
        };
        let (config, kind, packets) = write(&mut random, size);
        let file = avi(fourcc, size, &config, &packets);
        fs::write(path, &file).unwrap();
        let expected = ffmpeg(path, &[]);
        let expected = match kind {
            "" => expected,
            _ => unpack(&expected, size.0 * size.1, kind),
        };
        (decode_avi(codec, &file), expected)
    });
}

/// Does something once for each of a few pictures.
fn repeat(random: &mut Random, mut write: impl FnMut(&mut Random) -> Vec<u8>) -> Vec<Vec<u8>> {
    (0..1 + random.below(4)).map(|_| write(random)).collect()
}

/// Makes the size fit chroma that is half as wide, and half as high if `both` is true.
fn fits((width, height): (usize, usize), both: bool) -> bool {
    width.is_multiple_of(2) && (!both || height.is_multiple_of(2))
}

/// Chooses codes and writes them. Every bit sequence has a meaning.
fn write_codes(random: &mut Random, bits: &mut BitWriter) -> Vec<(u32, u8, u16)> {
    let longest = 1 + random.below(14);
    let mut lengths = vec![0; 1];
    for _ in 0..1 + random.below(400) {
        let place = random.below(lengths.len() as u32) as usize;
        if lengths[place] < longest && lengths.len() < 256 {
            lengths[place] += 1;
            lengths.push(lengths[place]);
        }
    }
    lengths.sort_unstable();
    bits.put(longest, 5);
    let (mut codes, mut next) = (Vec::new(), 0);
    let first = random.below(256) as u16;
    for length in 1..=longest {
        let count = lengths.iter().filter(|&&other| other == length).count();
        bits.put(count as u32, 9);
        for _ in 0..count {
            let value = (first + 77 * codes.len() as u16) % 256;
            bits.put(value.into(), 8);
            codes.push((next >> (14 - length), length as u8, value));
            next += 1 << (14 - length);
        }
    }
    codes
}

/// Writes one of the codes.
fn write_any(random: &mut Random, bits: &mut BitWriter, codes: &[(u32, u8, u16)]) -> u8 {
    let &(code, length, value) = &codes[random.below(codes.len() as u32) as usize];
    bits.put(code, length.into());
    value as u8
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_canopus_matches_ffmpeg() {
    let codec = (Codec::CanopusLossless, *b"CLLC");
    compare(codec, "canopus", |random, size| {
        let kind = match fits(size, false) {
            true => random.below(4),
            false => 1 + random.below(3),
        };
        let packets = repeat(random, |random| {
            let mut bits = BitWriter::default();
            bits.put(kind, 8);
            bits.put(0, 8);
            let tables = [2, 3, 3, 4][kind as usize];
            let codes: Vec<_> = (0..tables)
                .map(|_| write_codes(random, &mut bits))
                .collect();
            let bits = &mut bits;
            let (mut above, mut opacity) = (0u8, 0u8);
            for _ in 0..size.1 {
                match kind {
                    0 => {
                        (0..size.0).for_each(|_| _ = write_any(random, bits, &codes[0]));
                        (0..size.0).for_each(|_| _ = write_any(random, bits, &codes[1]));
                    }
                    3 => {
                        for x in 0..size.0 {
                            let last = if x == 0 { above } else { opacity };
                            opacity = last.wrapping_add(write_any(random, bits, &codes[0]));
                            above = if x == 0 { opacity } else { above };
                            if opacity > 0 {
                                for codes in &codes[1..] {
                                    write_any(random, bits, codes);
                                }
                            }
                        }
                    }
                    _ => {
                        for codes in &codes {
                            (0..size.0).for_each(|_| _ = write_any(random, bits, codes));
                        }
                    }
                }
            }
            let mut data = std::mem::take(&mut bits.bytes);
            data.resize(data.len().next_multiple_of(2).max(size.0 * size.1), 0);
            data.resize(data.len().next_multiple_of(2), 0);
            data.as_chunks_mut::<2>()
                .0
                .iter_mut()
                .for_each(|pair| pair.reverse());
            if random.one_in(2) {
                let mut info = b"INFO\x18\0\0\0".to_vec();
                info.extend(bytes(random, 8));
                info.extend([1 + random.below(50) as u8, 0, 0, 0]);
                info.extend([1 + random.below(50) as u8, 0, 0, 0]);
                info.extend(bytes(random, 8));
                data.splice(0..0, info);
            }
            data
        });
        let pixels = ["", "rgb24", "rgb24", "argb"][kind as usize];
        (Vec::new(), pixels, packets)
    });
}

/// Packs data as MSZH does. Its size is a multiple of 4.
fn mszh(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let place = packed.len();
        packed.push(0);
        for bit in (0..8).rev() {
            if at == data.len() {
                break;
            }
            let distance = 1 + random.below(at.min(2047) as u32 + 1) as usize;
            let distance = if random.one_in(2) { 4 } else { distance };
            let most = (data.len() - at).min(128);
            let same = match at.checked_sub(distance) {
                Some(from) => (data[at..at + most].iter().zip(&data[from..]))
                    .take_while(|(a, b)| a == b)
                    .count(),
                None => 0,
            };
            if same < 4 {
                packed.extend(&data[at..at + 4]);
                at += 4;
                continue;
            }
            packed[place] |= 1 << bit;
            let count = 1 + random.below(same as u32 / 4) as usize;
            packed.extend(((distance | (count - 1) << 11) as u16).to_le_bytes());
            at += 4 * count;
        }
    }
    packed
}

/// Writes a video in one of the two formats of LCL.
fn lcl(
    random: &mut Random,
    size: (usize, usize),
    is_zlib: bool,
) -> (Vec<u8>, &'static str, Vec<Vec<u8>>) {
    let (width, height) = size;
    let (kind, row) = loop {
        let kind = random.below(6);
        let (fits, row) = match kind {
            0 => (true, 3 * width),
            1 => (width.is_multiple_of(4), 2 * width),
            2 => (true, (3 * width).next_multiple_of(4)),
            3 => (width.is_multiple_of(4), width * 3 / 2),
            4 => (fits(size, false), 2 * width),
            _ => (fits(size, true), width * 3 / 2),
        };
        // MSZH always has four bytes at a time.
        if fits && (is_zlib || (row * height).is_multiple_of(4)) {
            break (kind, row);
        }
    };
    let whole = row * height;
    // Rows of pixels without gaps are only stored as they are, as FFmpeg warns about others.
    let narrow = 3 * width * height;
    // FFmpeg does not expect such gaps if there are differences.
    let has_differences = is_zlib && (kind != 2 || narrow == whole) && random.one_in(2);
    let has_halves = random.one_in(2) && whole.is_multiple_of(8);
    let is_stored = !is_zlib && random.one_in(4);
    let compression = match (is_zlib, is_stored) {
        (false, stored) => stored.into(),
        _ => [0xff, 1, 9][random.below(3) as usize],
    };
    let flags = u8::from(has_halves) | u8::from(has_differences) << 2;
    let config = [
        0,
        0,
        0,
        0,
        kind as u8,
        compression,
        flags,
        [1, 3][usize::from(is_zlib)],
    ];
    let packets = repeat(random, |random| {
        if is_stored || is_zlib && kind == 2 && compression == 0xff && random.one_in(4) {
            let size = if is_stored { whole } else { narrow };
            return contents(random, size);
        }
        let pack = match is_zlib {
            true => zlib,
            false => mszh,
        };
        let data = contents(random, whole);
        if has_halves {
            let (first, second) = data.split_at(whole / 2);
            let packed = [first, second].map(|half| pack(random, half));
            let sizes = [packed[0].len(), whole / 2].map(|size| (size as u32).to_le_bytes());
            return [&sizes.concat()[..], &packed.concat()].concat();
        }
        pack(random, &data)
    });
    (
        config.to_vec(),
        if kind == 2 { "bgr24" } else { "" },
        packets,
    )
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mszh_matches_ffmpeg() {
    let codec = (Codec::LclMszh, *b"MSZH");
    compare(codec, "mszh", |random, size| lcl(random, size, false));
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_lcl_zlib_matches_ffmpeg() {
    compare((Codec::LclZlib, *b"ZLIB"), "zlib", |random, size| {
        lcl(random, size, true)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_loco_matches_ffmpeg() {
    compare((Codec::Loco, *b"LOCO"), "loco", |random, size| {
        let (width, height) = size;
        let kind = loop {
            let kind = 1 + random.below(5);
            let fits = match kind {
                1 | 2 => fits(size, false),
                // FFmpeg only straightens the first rows of high pictures.
                3 => width.is_multiple_of(2) || height <= width + 1,
                5 => fits(size, true),
                _ => true,
            };
            if fits {
                break kind;
            }
        };
        let version = 1 + random.below(2);
        let signed = match random.one_in(2) {
            true => kind as i32,
            false => [-1, -1, -2, -3, -4][kind as usize - 1],
        };
        let loss = random.below(5);
        let config = [version, signed as u32, loss]
            .map(u32::to_le_bytes)
            .concat();
        let loss = if version == 1 { 0 } else { loss };
        let packets = repeat(random, |random| {
            let chroma = match kind {
                1 | 2 => width / 2 * height,
                5 => width * height / 4,
                _ => width * height,
            };
            let mut counts = vec![width * height, chroma, chroma];
            if kind == 4 {
                counts.push(chroma);
            }
            let planes = counts.into_iter().map(|count| {
                // Ones are short codes, and zeros make long ones.
                let bias = random.below(3);
                let data: Vec<u8> = (0..40 * count + 100)
                    .map(|_| {
                        let [a, b] = [(); 2].map(|()| random.below(256) as u8);
                        if bias == 0 { a } else { a | b }
                    })
                    .collect();
                let used = super::loco::measure(&data, count, loss);
                data[..used].to_vec()
            });
            planes.collect::<Vec<_>>().concat()
        });
        (config, "", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vble_matches_ffmpeg() {
    compare((Codec::Vble, *b"VBLE"), "vble", |random, size| {
        let (width, height) = size;
        if !fits(size, true) {
            return (Vec::new(), "", Vec::new());
        }
        let packets = repeat(random, |random| {
            let mut bits = SmallBits::default();
            bits.put(1, 32);
            let longest = 1 + random.below(9);
            let lengths: Vec<_> = (0..width * height * 3 / 2)
                .map(|_| random.below(longest))
                .collect();
            lengths
                .iter()
                .for_each(|&length| bits.put(1 << length, length + 1));
            for length in lengths {
                bits.put(random.below(1 << length), length);
            }
            bits.bytes
        });
        (Vec::new(), "", packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_ylc_matches_ffmpeg() {
    compare((Codec::Ylc, *b"YLC0"), "ylc", |random, size| {
        if !fits(size, false) {
            return (Vec::new(), "yuyv422", Vec::new());
        }
        let packets = repeat(random, |random| {
            let mut bits = BitWriter::default();
            let tables = [(); 4].map(|()| {
                let used = 1 + random.below(256);
                let most = random.below(12);
                let mut counts = [0; 256];
                for count in &mut counts {
                    if random.below(256) < used {
                        let length = random.below(most + 1);
                        *count = (1 << length) - 1 + random.below(1 << length);
                    }
                }
                for count in counts {
                    let length = (count + 1).ilog2();
                    bits.put(1, length + 1);
                    bits.put(count + 1 - (1 << length), length);
                }
                ylc::make_codes(&counts).unwrap()
            });
            let first = words(std::mem::take(&mut bits).bytes);
            let (mut at, count) = (0, size.0 / 2 * size.1);
            let bits = &mut bits;
            while at < count {
                let is_short = random.one_in(2);
                bits.flag(is_short);
                if is_short {
                    let number = write_any(random, bits, &tables[0]);
                    at += match number {
                        225.. => usize::from(number) - 223,
                        _ => 1,
                    };
                } else {
                    for table in [1, 2, 1, 3] {
                        write_any(random, bits, &tables[table]);
                    }
                    at += 1;
                }
            }
            let second = words(std::mem::take(bits).bytes);
            let places = [16, 16 + first.len()].map(|place| (place as u32).to_le_bytes());
            [b"YLC0\0\0\0\0", &places.concat()[..], &first, &second].concat()
        });
        (Vec::new(), "yuyv422", packets)
    });
}

/// Turns four bytes at a time around.
fn words(mut data: Vec<u8>) -> Vec<u8> {
    data.resize(data.len().next_multiple_of(4), 0);
    data.as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(|word| word.reverse());
    data
}

/// The bytes of a few pictures, packed as zlib does, and which ones are key frames.
fn changes(random: &mut Random, count: usize) -> (Vec<Vec<u8>>, Vec<bool>) {
    let packets = repeat(random, |random| {
        let more = random.below(2) as usize * random.below(50) as usize;
        let data = contents(random, count + more);
        zlib(random, &data)
    });
    let keys = (0..packets.len()).map(|number| number == 0 || random.one_in(5));
    let keys = keys.collect();
    (packets, keys)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_zero_codec_matches_ffmpeg() {
    for_each_seed("zerocodec.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let size = (
            2 + 2 * random.below(30) as usize,
            1 + random.below(50) as usize,
        );
        let (packets, keys) = changes(random, 2 * size.0 * size.1);
        let file = add_index(avi(*b"ZECO", size, &[], &packets), keys);
        fs::write(path, &file).unwrap();
        let expected = unpack(&ffmpeg(path, &[]), size.0 * size.1, "uyvy422");
        (decode_avi(Codec::ZeroCodec, &file), expected)
    });
}

/// These videos have a container of their own.
#[test]
#[ignore = "needs FFmpeg"]
fn random_playdate_matches_ffmpeg() {
    if !ffmpeg_has("pdv") {
        return;
    }
    for_each_seed("pdv", |seed, path| {
        let random = &mut Random::new(seed);
        let size = [(); 2].map(|()| 1 + random.below(70) as usize);
        let row = size[0].div_ceil(8);
        let (packets, keys) = changes(random, row * size[1]);
        let mut file = b"Playdate VID\0\0\0\0".to_vec();
        file.extend((packets.len() as u32).to_le_bytes());
        file.extend(30f32.to_le_bytes());
        file.extend(size.iter().flat_map(|&side| (side as u16).to_le_bytes()));
        let mut start = 0u32;
        for (packet, &is_key) in packets.iter().zip(&keys) {
            file.extend((start << 2 | if is_key { 1 } else { 2 }).to_le_bytes());
            start += packet.len() as u32;
        }
        file.extend((start << 2).to_le_bytes());
        file.extend(packets.concat());
        fs::write(path, &file).unwrap();

        let mut decoder = Decoder::new(Codec::PlaydateVideo);
        decoder.set_size(size[0], size[1]);
        let mut frames = Vec::new();
        for (packet, is_key) in packets.iter().zip(keys) {
            decoder.set_key_frame(is_key);
            decoder.decode(packet, None).unwrap();
            frames.extend(decoder.next_frame());
        }
        let expected = ffmpeg(path, &[]);
        let expected = expected.chunks_exact(row).flat_map(|row| {
            (0..size[0]).map(|x| {
                if row[x / 8] << (x % 8) & 0x80 != 0 {
                    255
                } else {
                    0
                }
            })
        });
        (frames, expected.collect())
    });
}
