//! Writes videos with random contents.

use super::super::rare::random::{Size, Video, compare, size, some, word};
use super::super::{bytes, contents, lzo, zlib};
use super::fm::split;
use crate::Codec;
use crate::mjpeg::random::write_image;
use crate::random::{BitWriter, Random, crc32};

/// A number of bits per pixel, and what FFmpeg calls the pixels then.
type Kind = (usize, &'static str);

const USUAL: [Kind; 4] = [(8, "pal8"), (16, "rgb555"), (24, "bgr24"), (32, "bgr0")];
const WITH_ALPHA: [Kind; 4] = [(8, "pal8"), (16, "rgb555"), (24, "bgr24"), (32, "bgra")];

fn one_of<T: Copy>(random: &mut Random, values: &[T]) -> T {
    values[random.below(values.len() as u32) as usize]
}

/// A video with a palette if it needs one.
fn video(
    random: &mut Random,
    fourcc: &[u8; 4],
    size: Size,
    (bits, kind): Kind,
    packets: Vec<Vec<u8>>,
) -> Video {
    Video {
        fourcc: *fourcc,
        bits,
        config: bytes(random, if bits == 8 { 1024 } else { 0 }),
        ..Video::new(size, packets, kind)
    }
}

/// The place and the size of a rectangle. All of the picture is there first.
fn rectangle(random: &mut Random, size: Size, is_whole: bool) -> (Size, Size) {
    if is_whole {
        return ((0, 0), size);
    }
    let [(x, width), (y, height)] = [size.0, size.1].map(|side| {
        let start = random.below(side as u32) as usize;
        (start, some(random, side - start))
    });
    ((x, y), (width, height))
}

fn long(value: usize) -> [u8; 4] {
    (value as u32).to_le_bytes()
}

/// How many rectangles there are. From some numbers on they are packed.
fn rectangles(random: &mut Random) -> usize {
    let most = one_of(random, &[5, 5, 20, 50]);
    some(random, most)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_match_ware_matches_ffmpeg() {
    compare(Codec::MatchWare, "mwsc", |random| {
        let size = size(random, 1);
        let all = size.0 * size.1;
        let packets = (0..some(random, 4)).map(|number| {
            let (mut data, mut at) = (Vec::new(), 0);
            while at < all {
                let most = one_of(random, &[3, 254, 2000]);
                let count = some(random, (all - at).min(most));
                let color = bytes(random, 3);
                match random.below(3) {
                    0 if number > 0 => data.extend([&long(count)[..3], &[255]].concat()),
                    1 | 2 if count < 255 => data.extend([&color[..], &[count as u8]].concat()),
                    _ => data.extend([&color[..], &[0], &long(count)].concat()),
                }
                at += count;
            }
            zlib(random, &data)
        });
        Video::new(size, packets.collect(), "bgr24")
    });
}

/// Runs of pixels that can go on in the next row.
fn runs(random: &mut Random, (width, height): Size, pixel: usize, can_skip: bool) -> Vec<u8> {
    let (mut data, mut x, mut y) = (Vec::new(), 0, 0);
    while y * width + x < width * height {
        let count = some(random, (width * height - y * width - x).min(255));
        match random.below(if can_skip { 5 } else { 3 }) {
            0 if count > 2 => {
                data.extend([0, count as u8]);
                data.extend(bytes(random, count * pixel));
                if pixel == 1 {
                    data.resize(data.len() + count % 2, 0);
                }
            }
            0..=2 => {
                data.push(count as u8);
                data.extend(bytes(random, pixel));
            }
            3 => {
                let up = random.below(3) as usize;
                data.extend([0, 2, count as u8, up as u8]);
                y += up;
            }
            _ => {
                data.extend([0, 0]);
                (x, y) = (0, y + 1);
                continue;
            }
        }
        x += count;
    }
    data.extend([0, 1]);
    data
}

fn runs_video(random: &mut Random, fourcc: &[u8; 4]) -> Video {
    let size = size(random, 1);
    // The memory of FFmpeg has room for twice the pixels.
    let size = (size.0.next_multiple_of(4), size.1);
    let kind = one_of(random, &WITH_ALPHA);
    let packets = (0..some(random, 4)).map(|number| {
        let most = 2 * size.0 * size.1 * kind.0 / 8;
        let data = loop {
            let data = runs(random, size, kind.0 / 8, number > 0);
            if data.len() <= most {
                break data;
            }
        };
        zlib(random, &data)
    });
    let packets = packets.collect();
    video(random, fourcc, size, kind, packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mandsoft_matches_ffmpeg() {
    compare(Codec::Mandsoft, "mscc", |random| {
        let mut video = runs_video(random, b"MSCC");
        for packet in &mut video.packets {
            let start = bytes(random, 2);
            packet[0] ^= start[0];
            packet.splice(0..0, start);
        }
        video
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_screen_recorder_gold_matches_ffmpeg() {
    compare(Codec::ScreenRecorderGold, "srgc", |random| {
        runs_video(random, b"SRGC")
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_screenpresso_matches_ffmpeg() {
    compare(Codec::Screenpresso, "screenpresso", |random| {
        let size = size(random, 1);
        let kind = one_of(random, &USUAL[1..]);
        let pixel = kind.0 / 8;
        let packets = (0..some(random, 4)).map(|number| {
            let is_key = number == 0 || random.one_in(4);
            let header = [0x70 | u8::from(is_key), (pixel as u8 - 1) << 2 | 0x50];
            let data = contents(random, (size.0 * pixel).next_multiple_of(4) * size.1);
            [&header[..], &zlib(random, &data)].concat()
        });
        let packets = packets.collect();
        video(random, b"SPV1", size, kind, packets)
    });
}

/// Packs data if that is less than `most` bytes. Without a difference in size, nobody could tell.
fn pack(random: &mut Random, data: Vec<u8>, most: usize) -> Vec<u8> {
    let packed = zlib(random, &data);
    match packed.len() < most && packed.len() != data.len() && random.one_in(2) {
        true => packed,
        false => data,
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_rsupport_matches_ffmpeg() {
    compare(Codec::Rsupport, "rscc", |random| {
        let size = size(random, 1);
        let is_innoheim = random.one_in(3);
        let kind = match is_innoheim {
            true => one_of(random, &WITH_ALPHA[2..]),
            false => one_of(random, &USUAL),
        };
        let pixel = kind.0 / 8;
        let packets = (0..some(random, 4)).map(|number| {
            if number > 0 && random.one_in(9) {
                return vec![0; 12];
            }
            let is_whole = number == 0 || random.one_in(4);
            let count = if is_whole { 1 } else { rectangles(random) };
            let (mut places, mut area) = (Vec::new(), 0);
            for _ in 0..count {
                let ((x, y), (width, height)) = loop {
                    let place = rectangle(random, size, is_whole);
                    // All of them together fit into the picture.
                    if is_whole || area + place.1.0 * place.1.1 <= size.0 * size.1 {
                        break place;
                    }
                    if area == size.0 * size.1 {
                        break ((0, 0), (0, 0));
                    }
                };
                if width > 0 {
                    places.extend([x, width, y, height].map(word).concat());
                    area += width * height;
                }
            }
            let count = places.len() / 8;
            let mut data = word(count).to_vec();
            let most = [0, 256, 0x1_0000][usize::from(count > 5) + usize::from(count > 31)];
            let places = pack(random, places, most);
            match count {
                ..6 => data.extend(places),
                6..32 => data.extend([&[places.len() as u8], &places[..]].concat()),
                _ => data.extend([&word(places.len()), &places[..]].concat()),
            }
            let pixels = contents(random, area * pixel);
            let bytes = match pixels.len() {
                ..0x100 => 1,
                0x100..0x1_0000 => 2,
                _ => 3,
            };
            let pixels = pack(random, pixels, 1 << (8 * bytes));
            data.extend(&long(pixels.len())[..bytes]);
            data.extend(pixels);
            data.resize(data.len().max(12), 0);
            data
        });
        let packets: Vec<_> = packets.collect();
        let mut video = video(random, b"RSCC", size, kind, packets);
        if is_innoheim {
            video.fourcc = *b"ISCC";
            video.config = match kind.0 {
                24 => vec![0, 0, 0, 0],
                _ => vec![2, 0, 0, 0],
            };
        }
        video
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_win_cam_matches_ffmpeg() {
    compare(Codec::WinCam, "wcmv", |random| {
        let size = size(random, 1);
        let kind = one_of(random, &[(16, "rgb565"), (24, "bgr24"), (32, "bgra")]);
        let pixel = kind.0 / 8;
        let packets = (0..some(random, 4)).map(|number| {
            let is_whole = number == 0 || random.one_in(4);
            let count = match is_whole {
                true => 1,
                false => rectangles(random) - usize::from(random.one_in(9)),
            };
            let mut data = word(count).to_vec();
            let number = |data: &mut Vec<u8>, value: usize, largest: usize| {
                let bytes = [1, 2, 3][match largest {
                    ..0xff => 0,
                    0xff..0xffff => 1,
                    _ => 2,
                }];
                assert!(value >> (8 * bytes) == 0 || largest != 8 * count);
                data.extend(&long(value)[..bytes]);
            };
            let (mut places, mut area) = (Vec::new(), 0);
            for _ in 0..count {
                let ((x, y), (width, height)) = rectangle(random, size, is_whole);
                places.extend([x, y, width, height].map(word).concat());
                area += width * height;
            }
            if count > 5 {
                let packed = loop {
                    let packed = zlib(random, &places);
                    if 8 * count >= 0xff || packed.len() < 256 {
                        break packed;
                    }
                    // This takes less bytes.
                    places.fill(0);
                    places
                        .iter_mut()
                        .skip(4)
                        .step_by(2)
                        .for_each(|low| *low = 1);
                    places.as_chunks_mut::<8>().0.iter_mut().for_each(|place| {
                        *place = [0, 0, 0, 0, 1, 0, 1, 0];
                    });
                    area = count;
                };
                number(&mut data, packed.len(), 8 * count);
                data.extend(packed);
            } else {
                data.extend(places);
            }
            if count > 0 {
                number(&mut data, 0, area * pixel);
                let pixels = contents(random, area * pixel);
                data.extend(zlib(random, &pixels));
            }
            data
        });
        let packets = packets.collect();
        video(random, b"WCMV", size, kind, packets)
    });
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_lead_screen_matches_ffmpeg() {
    compare(Codec::LeadScreen, "lscr", |random| {
        let size = size(random, 1);
        let packets = (0..some(random, 4)).map(|number| {
            let is_whole = number == 0 || random.one_in(4);
            let count = if is_whole { 1 } else { some(random, 5) };
            let (mut places, mut data) = (Vec::new(), Vec::new());
            for _ in 0..count {
                let ((x, y), (width, height)) = rectangle(random, size, is_whole);
                let rows = (0..height).flat_map(|y| {
                    // FFmpeg has no zeros above the first row.
                    let kind = random.below(if y > 0 { 5 } else { 2 }) as u8;
                    [vec![kind], contents(random, 3 * width)].concat()
                });
                let rows: Vec<u8> = rows.collect();
                let packed = zlib(random, &rows);
                let start = data.len();
                let mut packed = &packed[..];
                while !packed.is_empty() {
                    // FFmpeg could miss a small chunk at the end.
                    let count = match packed.len() {
                        200.. => 100 + random.below(packed.len() as u32 - 199) as usize,
                        count => count,
                    };
                    let (chunk, rest) = packed.split_at(count);
                    data.extend((count as u32).to_be_bytes());
                    data.extend(b"IDAT");
                    data.extend(chunk);
                    data.extend(crc32(chunk).to_be_bytes());
                    packed = rest;
                }
                data.extend([0, 0, 0, 0]);
                data.extend(b"IEND\xae\x42\x60\x82");
                places.extend([x, y, x + width, y + height].map(word).concat());
                places.extend(long(data.len() - start));
            }
            [&word(count)[..], &places, &data].concat()
        });
        Video::new(size, packets.collect(), "bgr24")
    });
}

/// Writes LZO1A that unpacks to this many bytes.
fn lzo1a(random: &mut Random, size: usize) -> Vec<u8> {
    let (mut data, mut done) = (Vec::new(), 0);
    // After new bytes, small codes have another meaning.
    let mut is_after_bytes = false;
    while done < size {
        let left = size - done;
        let most = done.min(1 << 13) as u32;
        let code = random.below(most.max(1)) as usize;
        let near = [code % 32, code / 32].map(|byte| byte as u8);
        let count = match random.below(4) {
            0 if done > 0 && left > 2 => {
                let count = 3 + random.below((left - 2).min(6) as u32) as usize;
                data.extend([(count as u8 - 1) << 5 | near[0], near[1]]);
                is_after_bytes = false;
                count
            }
            1 if done > 0 && left > 3 => {
                let most = one_of(random, &[30, 1000]);
                let length = some(random, (left - 3).min(most));
                match length {
                    ..32 => data.push(0x20 | length as u8),
                    _ => {
                        data.push(0x20);
                        data.extend(vec![0; (length - 32) / 255]);
                        data.push(((length - 32) % 255 + 1) as u8);
                    }
                }
                data.extend(word(some(random, done.min(0xffff))));
                is_after_bytes = false;
                3 + length
            }
            // What is left after this must be possible too.
            2 if is_after_bytes && left >= 4 && ![5, 6].contains(&left) => {
                data.extend(near);
                data.push(random.below(256) as u8);
                4
            }
            3 if !is_after_bytes && left >= 280 => {
                let kind = random.below(3) as usize;
                let count = [280, 512, 1024][kind];
                if count > left {
                    continue;
                }
                data.extend([0, 0xf8 + kind as u8]);
                data.extend(bytes(random, count));
                count
            }
            3 if !is_after_bytes => {
                let count = some(random, left.min(279));
                if (1..3).contains(&(left - count)) {
                    continue;
                }
                match count {
                    ..32 => data.push(count as u8),
                    _ => data.extend([0, (count - 32) as u8]),
                }
                data.extend(bytes(random, count));
                is_after_bytes = true;
                count
            }
            _ => continue,
        };
        done += count;
    }
    data.extend([0x21, 0, 0]);
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_fm_screen_matches_ffmpeg() {
    compare(Codec::FmScreen, "fmvc", |random| {
        let size = (150 + some(random, 250), 49 + some(random, 250));
        let kind = one_of(random, &WITH_ALPHA[1..]);
        let stride = (size.0 * kind.0).div_ceil(32) * 4;
        let pack = |random: &mut Random, kind: usize, count: usize| match kind {
            1 => lzo1a(random, count),
            _ => lzo(random, count),
        };
        let columns = split(stride / 4, 84, 37);
        let rows = split(size.1, 112, 49);
        let packets = (0..some(random, 3)).map(|number| {
            let way = some(random, 2);
            if number == 0 || random.one_in(4) {
                let data = pack(random, way, stride * size.1);
                // FFmpeg only looks at the size to see whether it is too large.
                let size = (data.len() % 0x1_0000).min(data.len());
                return [&[0, 0, 1, 0][..], &word(way), &word(size), &data].concat();
            }
            // FFmpeg needs them in this order, and each one only once.
            let count = rows.len() * columns.len();
            let numbers: Vec<_> = (0..count).filter(|_| random.one_in(3)).collect();
            let mut data = [[0, 0], [0, 0], word(numbers.len()), word(way)].concat();
            for number in numbers {
                let (row, column) = (&rows[number / columns.len()], number % columns.len());
                let size = 4 * columns[column].len() * row.len();
                data.extend(word(number));
                let packed = pack(random, way, size);
                data.extend(word(packed.len() % 0x1_0000));
                data.extend(packed);
            }
            data
        });
        let packets = packets.collect();
        video(random, b"FMVC", size, kind, packets)
    });
}

fn pixels(random: &mut Random, count: usize, pixel: usize) -> Vec<u8> {
    bytes(random, count * pixel)
}

/// Writes blocks of 16x16 pixels for VMware.
fn blocks(random: &mut Random, (width, height): Size, pixel: usize) -> Vec<u8> {
    let mut data = Vec::new();
    for y in (0..height).step_by(16) {
        for x in (0..width).step_by(16) {
            let (wide, high) = (16.min(width - x), 16.min(height - y));
            let flags = random.below(32) as u8;
            data.push(flags);
            if flags & 1 != 0 {
                data.extend(pixels(random, wide * high, pixel));
                continue;
            }
            for flag in [2, 4] {
                if flags & flag != 0 {
                    data.extend(pixels(random, 1, pixel));
                }
            }
            if flags & 8 != 0 {
                let count = random.below(6) as u8;
                data.push(count);
                for _ in 0..count {
                    if flags & 16 != 0 {
                        data.extend(pixels(random, 1, pixel));
                    }
                    let [(left, across), (top, down)] = [width - x, height - y].map(|most| {
                        let start = random.below(most.min(16) as u32) as usize;
                        (start, random.below((most - start).min(16) as u32) as usize)
                    });
                    data.push((left << 4 | top) as u8);
                    data.push((across << 4 | down) as u8);
                }
            }
        }
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_vmware_matches_ffmpeg() {
    compare(Codec::VMware, "vmnc", |random| {
        let size = size(random, 1);
        // FFmpeg does not use a palette.
        let kind = one_of(random, &USUAL[1..]);
        let pixel = if kind.0 == 16 { 2 } else { 4 };
        // With 24 bits there is a fourth byte too.
        let kind = (kind.0, if pixel == 4 { "bgr0" } else { kind.1 });
        let is_big = random.below(2) as u8;
        let mut point = (0, 0);
        let packets = (0..some(random, 6)).map(|number| {
            let mut parts = Vec::new();
            let mut part = |place: [usize; 4], kind: &[u8], data: &[u8]| {
                let place = place.map(|value| (value as u16).to_be_bytes());
                parts.push([&place.concat(), kind, data].concat());
            };
            if number == 0 {
                let mut data = [0; 16];
                data[0] = 8 * pixel as u8;
                data[2] = is_big;
                part([0; 4], b"WMVi", &data);
            }
            for at in 0..some(random, 5) {
                let kind = if number == 0 && at == 0 {
                    0
                } else {
                    random.below(5)
                };
                match kind {
                    0..=2 => {
                        let ((x, y), size) = rectangle(random, size, number == 0 && at == 0);
                        let (kind, data) = match random.one_in(2) {
                            true => (0, pixels(random, size.0 * size.1, pixel)),
                            false => (5, blocks(random, size, pixel)),
                        };
                        part([x, y, size.0, size.1], &[0, 0, 0, kind], &data);
                    }
                    3 => {
                        let shape = (some(random, size.0.min(20)), some(random, size.1.min(20)));
                        // FFmpeg wants even this place in the picture.
                        let most = |shape: usize, size| shape.min(size - shape + 1) as u32;
                        point = (
                            random.below(most(shape.0, size.0)),
                            random.below(most(shape.1, size.1)),
                        );
                        let data = pixels(random, 2 * shape.0 * shape.1, pixel);
                        let place = [point.0 as usize, point.1 as usize, shape.0, shape.1];
                        part(place, b"WMVd", &[&[0, 0], &data[..]].concat());
                        // FFmpeg draws the wrong part of it if the left or the top is cut off.
                        let place = [point.0 as usize, point.1 as usize, 0, 0];
                        part(place, b"WMVf", &[]);
                    }
                    _ => {
                        let x = point.0 + random.below(size.0 as u32 - point.0);
                        let y = point.1 + random.below(size.1 as u32 - point.1);
                        part([x as usize, y as usize, 0, 0], b"WMVf", &[]);
                        part([0; 4], b"WMVe", &[0; 2]);
                        part([0; 4], b"WMVg", &[0; 10]);
                        part([0; 4], b"WMVh", &[0; 4]);
                        part([0; 4], b"WMVj", &[0; 2]);
                    }
                }
            }
            let count = (parts.len() as u16).to_be_bytes();
            [&[0, 0], &count[..], &parts.concat()].concat()
        });
        let packets = packets.collect();
        video(random, b"VMnc", size, kind, packets)
    });
}

/// Writes the changes of a rectangle with this many bytes. Some kinds change groups of four.
fn changes(random: &mut Random, size: usize, has_groups: bool) -> Vec<u8> {
    let (mut data, mut at) = (Vec::new(), 0);
    while at < size {
        // FFmpeg changes too much with kind 4, so this is not here.
        let (kind, wide) = match has_groups {
            true => (one_of(random, &[7, 10, 12, 13]), 4),
            false => (one_of(random, &[1, 2, 3]), 1),
        };
        let count = some(random, ((size - at) / wide).min(255));
        data.extend([kind, count as u8]);
        data.extend(match kind {
            3 | 13 => bytes(random, wide * count),
            7 => bytes(random, 4),
            _ => Vec::new(),
        });
        at += wide * count;
    }
    data
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_remotely_anywhere_matches_ffmpeg() {
    compare(Codec::RemotelyAnywhere, "rasc", |random| {
        let size = size(random, 1);
        let kind = one_of(random, &[USUAL[0], USUAL[1], USUAL[3]]);
        let pixel = kind.0 / 8;
        let size = (size.0.next_multiple_of(4), size.1);
        let whole = size.0 * size.1 * pixel;
        let mut info = [long(0x65), [0; 4], long(size.0), long(size.1)].concat();
        info.extend([0; 30]);
        info.extend(word(kind.0));
        info.extend([0; 24]);
        info.extend(bytes(random, if kind.0 == 8 { 1024 } else { 0 }));
        let packets = (0..some(random, 5)).map(|number| {
            let mut data = Vec::new();
            let mut part = |name: &[u8], contents: &[u8]| {
                data.extend([name, &long(contents.len()), contents].concat());
            };
            if number == 0 || random.one_in(5) {
                let pixels = contents(random, 2 * whole);
                let packed = zlib(random, &pixels);
                if random.one_in(2) {
                    part(b"KBNDKFRM", &[&info[..], &packed].concat());
                } else {
                    part(b"KBNDFINT", &info);
                    part(b"KFRM", &packed);
                }
            } else if random.one_in(8) {
                return b"EMPT\0\0\0\0".to_vec();
            }
            for _ in 0..random.below(4) {
                match random.below(4) {
                    0 => {
                        let ((x, y), (width, height)) = rectangle(random, size, false);
                        let count = width * height * pixel;
                        // The groups end with the rows.
                        let is_even = (width * pixel).is_multiple_of(4);
                        let has_groups = is_even && random.one_in(2);
                        let changes = changes(random, count, has_groups);
                        let is_packed = random.one_in(2) && changes.len() <= 3 * count;
                        let packed = match is_packed {
                            true => zlib(random, &changes),
                            false => changes.clone(),
                        };
                        let head = [changes.len(), x, y, width, height, 0, is_packed.into()];
                        let head = head.map(long).concat();
                        part(b"DLTA", &[&[0; 12], &head[..], &packed].concat());
                    }
                    1 => {
                        let count = some(random, 5);
                        let (mut moves, does_copy) = (Vec::new(), random.one_in(2));
                        for _ in 0..count {
                            let ((x, y), (width, height)) = rectangle(random, size, false);
                            let from = (
                                random.below((size.0 - width + 1) as u32) as usize,
                                random.below((size.1 - height + 1) as u32) as usize,
                            );
                            let kind = if does_copy { 0 } else { some(random, 2) };
                            let ends = [x + width, y + height, from.0, from.1, 0];
                            moves.extend([kind, x, y].map(word).concat());
                            moves.extend(ends.map(word).concat());
                        }
                        // FFmpeg writes over packed ones when it copies.
                        let is_packed = !does_copy && random.one_in(2);
                        let moves = match is_packed {
                            true => zlib(random, &moves),
                            false => moves,
                        };
                        let head = [0, 0, count, 0, 0, is_packed.into()].map(long).concat();
                        part(b"MOVE", &[&head[..], &moves].concat());
                    }
                    2 => {
                        let wide = some(random, size.0.min(20));
                        let high = some(random, size.1.min(20));
                        let colors = contents(random, 3 * wide * high);
                        let head = [0, 0, wide, high, 0, 0, 0, colors.len()].map(long).concat();
                        part(b"MOUS", &[&head, &zlib(random, &colors)[..]].concat());
                    }
                    _ => {
                        let x = random.below(size.0 as u32) as usize;
                        let y = random.below(size.1 as u32) as usize;
                        part(b"MPOS", &[0, 0, x, y].map(long).concat());
                    }
                }
            }
            data
        });
        let mut packets: Vec<_> = packets.collect();
        packets.retain(|packet| !packet.is_empty());
        video(random, b"RASC", size, (24, kind.1), packets)
    });
}

/// A block: whether it is there at all, and its coefficients.
fn write_mirillis_block(random: &mut Random, bits: &mut BitWriter, can_skip: bool) {
    let is_same = can_skip && random.one_in(3);
    bits.flag(is_same);
    if is_same {
        return;
    }
    let most = one_of(random, &[1, 3, 12, 65]);
    let count = random.below(most);
    bits.put(count, 7);
    let range = one_of(random, &[2, 20, 300]);
    for index in 0..count {
        let value = random.signed(if index == 0 { 500 } else { range });
        let code = match value {
            0 => 1,
            _ => value.unsigned_abs() << 1 | u32::from(value < 0),
        };
        bits.put(code, 63 - 2 * code.leading_zeros());
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_mirillis_matches_ffmpeg() {
    compare(Codec::Mirillis, "fic", |random| {
        let size = size(random, 1);
        let (columns, rows) = (size.0.div_ceil(16), size.1.div_ceil(16));
        let packets = (0..some(random, 5)).map(|number| {
            let count = some(random, rows);
            let mut head = vec![0; 27];
            head[..7].copy_from_slice(b"\0\0\x01FICV");
            head[13] = count as u8;
            head[17] = (number > 0 && random.one_in(6)).into();
            head[23] = random.below(2) as u8;
            if random.one_in(2) {
                let place = [size.0, size.1].map(|side| random.below(side as u32 + 1) as usize);
                let cursor = [vec![0; 6], [place[0], place[1], 32, 32].map(word).concat()];
                head.extend(cursor.concat());
                head.resize(59, 0);
                head.extend(bytes(random, 4096));
                head[25..27].copy_from_slice(&[16, 32]);
            }
            let (mut places, mut slices) = (Vec::new(), Vec::new());
            for slice in 0..count {
                let own = match slice + 1 == count {
                    true => rows - rows / count * slice,
                    false => rows / count,
                };
                let mut bits = BitWriter::default();
                for _ in 0..6 * own * columns {
                    write_mirillis_block(random, &mut bits, number > 0);
                }
                places.extend((slices.len() as u32).to_be_bytes());
                slices.extend(bits.bytes);
                // FFmpeg wants more data than there are blocks.
                slices.push(0);
            }
            slices.resize(slices.len() + 2 * rows * columns, 0);
            [head, places, slices].concat()
        });
        Video::new(size, packets.collect(), "yuv420p")
    });
}

fn write_tdsc_cursor(random: &mut Random, size: Size) -> Vec<u8> {
    let place = [random.below(size.0 as u32), random.below(size.1 as u32)];
    let is_new = random.one_in(2);
    let mut data = [2 + u32::from(is_new), 0, place[0], place[1]]
        .map(u32::to_le_bytes)
        .concat();
    if is_new {
        let kind = one_of(random, &[[4, 0, 1, 1], [4, 0, 1, 32], [8, 0, 1, 32]]);
        let mut width = some(random, 40);
        if kind[3] == 1 {
            // FFmpeg draws the rows of others in wrong places.
            width = width.next_multiple_of(32);
        }
        let height = some(random, 15);
        let center = [width, height].map(|side| random.below(side as u32 + 3) as usize);
        data.extend([center[0], center[1], width, height].map(word).concat());
        data.extend(kind);
        let mask = width.div_ceil(32) * 4 * height;
        let count = if kind[3] == 1 {
            mask
        } else {
            4 * width * height
        };
        data.extend(bytes(random, mask + count));
    }
    [&b"DTSM"[..], &long(data.len()), &data].concat()
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_tdsc_matches_ffmpeg() {
    compare(Codec::Tdsc, "tdsc", |random| {
        let size = (
            60 + random.below(40) as usize,
            60 + random.below(40) as usize,
        );
        let packets = (0..some(random, 5)).map(|number| {
            let mut data = Vec::new();
            if number == 0 || !random.one_in(4) {
                let count = some(random, 4);
                data = [&b"TDSF"[..], &long(count), &[0; 4], &long(0x30), &long(40)].concat();
                data.extend(long(size.0));
                data.extend((-(size.1 as i32)).to_le_bytes());
                data.extend([1, 0, 24, 0]);
                data.extend([0; 24]);
                // FFmpeg does not have room for more.
                let most = 4 * size.0 * size.1 - 3500;
                for tile in 0..count {
                    let ((x, y), part) = rectangle(random, size, number + tile == 0);
                    let (kind, pixels) = match random.one_in(2) {
                        true => (b" WAR", contents(random, 3 * part.0 * part.1)),
                        false => (b"GEPJ", write_image(random, part, false)),
                    };
                    let (kind, pixels) = match data.len() + pixels.len() > most {
                        true if tile == 0 => (b" WAR", contents(random, 3 * part.0 * part.1)),
                        true => (b"GEPJ", Vec::new()),
                        false => (kind, pixels),
                    };
                    if pixels.is_empty() {
                        data[4..8].copy_from_slice(&long(tile));
                        break;
                    }
                    data.extend(b"TDSB");
                    data.extend(long(pixels.len()));
                    data.extend(kind);
                    data.extend([0; 4]);
                    data.extend([x, y, x + part.0, y + part.1].map(long).concat());
                    data.extend(pixels);
                }
            }
            if data.is_empty() || random.one_in(2) {
                data.extend(write_tdsc_cursor(random, size));
            }
            zlib(random, &data)
        });
        Video::new(size, packets.collect(), "bgr24")
    });
}
