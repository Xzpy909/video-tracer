//! Adds the details of LCEVC to frames that are stored without them.
//!
//! The files are random ones from `src/lcevc/random.rs`, and the checksums are those of the
//! frames that lcevcdec makes of them.

use std::{env, fs};

use video_tracer::{ChromaFormat, Enhancer, Error, Frame};

const FILES: [&str; 6] = [
    "random-500533.lcevc",
    "random-500550.lcevc",
    "random-500788.lcevc",
    "random-500796.lcevc",
    "random-500829.lcevc",
    "random-501141.lcevc",
];

/// The frames of a file, each with its details.
fn read(file: &[u8]) -> Vec<(Frame, Vec<u8>)> {
    let (header, mut rest) = file.split_at(20);
    let number = |place: usize| {
        let bytes = header[4 * place..][..4].try_into().unwrap();
        u32::from_le_bytes(bytes) as usize
    };
    let size = (number(1), number(2));
    let (chroma, small) = match number(3) {
        0 => (ChromaFormat::Gray, (0, 0)),
        1 => (
            ChromaFormat::Yuv420,
            (size.0.div_ceil(2), size.1.div_ceil(2)),
        ),
        2 => (ChromaFormat::Yuv422, (size.0.div_ceil(2), size.1)),
        _ => (ChromaFormat::Yuv444, size),
    };
    let depth = number(4) as u8;
    let bytes = if depth == 8 { 1 } else { 2 };
    let sizes = [size.0 * size.1, small.0 * small.1, small.0 * small.1].map(|size| bytes * size);
    let mut frames = Vec::new();
    while !rest.is_empty() {
        let (length, after) = rest.split_first_chunk().unwrap();
        let (data, after) = after.split_at(u32::from_le_bytes(*length) as usize);
        rest = after;
        let mut planes = Vec::new();
        for size in sizes.into_iter().filter(|size| *size > 0) {
            let (plane, after) = rest.split_at(size);
            planes.push(plane);
            rest = after;
        }
        let time = Some(frames.len() as i64);
        let frame = if depth == 8 {
            Frame::from_planes(size, chroma, &planes, time)
        } else {
            let words = |plane: &&[u8]| -> Vec<u16> {
                let words = plane.as_chunks().0.iter();
                words.map(|word| u16::from_le_bytes(*word)).collect()
            };
            let planes: Vec<_> = planes.iter().map(words).collect();
            let planes: Vec<&[u16]> = planes.iter().map(|plane| &plane[..]).collect();
            Frame::from_planes_16(size, chroma, depth, &planes, time)
        };
        frames.push((frame.unwrap(), data.to_vec()));
    }
    frames
}

fn load(name: &str) -> Vec<u8> {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    fs::read(format!("{folder}/{name}")).unwrap()
}

fn raw(frame: &Frame) -> Vec<u8> {
    let mut raw = Vec::new();
    for plane in 0..frame.plane_count() {
        if let Some(rows) = frame.rows(plane) {
            rows.for_each(|row| raw.extend_from_slice(row));
        }
        if let Some(rows) = frame.rows_16(plane) {
            rows.for_each(|row| raw.extend(row.iter().flat_map(|sample| sample.to_le_bytes())));
        }
    }
    raw
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

#[test]
fn frames_match_the_reference() {
    for name in FILES {
        let mut enhancer = Enhancer::new();
        let mut checksums = String::new();
        for (base, data) in read(&load(name)) {
            let frame = enhancer.enhance(&base, &data).unwrap();
            assert!(!frame.is_damaged(), "{name}");
            assert_eq!(frame.timestamp(), base.timestamp());
            checksums += &format!("{:08x}\n", crc32(&raw(&frame)));
        }
        let expected = load(&format!("{name}.crc32"));
        assert_eq!(checksums.as_bytes(), expected, "{name}");
    }
}

/// The unit can also be without its start code, or be user data of the other format.
#[test]
fn kinds_of_units() {
    for name in FILES {
        let (base, data) = read(&load(name)).remove(0);
        let frame = |data: &[u8]| raw(&Enhancer::new().enhance(&base, data).unwrap());
        let expected = frame(&data);
        assert_eq!(frame(&data[3..]), expected);
        assert_eq!(frame(&[&[0], &data[..]].concat()), expected);
        let user_data = [&[0xb4, 0x00, 0x50, 0x00], &data[..]].concat();
        assert_eq!(frame(&user_data), expected);
    }
}

#[test]
fn what_does_not_fit_is_an_error() {
    let frames = read(&load(FILES[0]));
    let (base, data) = &frames[0];
    let mut enhancer = Enhancer::new();
    let other = Frame::from_planes((64, 48), ChromaFormat::Gray, &[&[0; 64 * 48]], None).unwrap();
    assert!(matches!(
        enhancer.enhance(&other, data),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        enhancer.enhance(base, &[]),
        Err(Error::Invalid(_))
    ));
    // The settings are in the first unit.
    let result = Enhancer::new().enhance(&frames[1].0, &frames[1].1);
    assert!(matches!(result, Err(Error::Missing(_))));
    // It goes on after these.
    assert!(!enhancer.enhance(base, data).unwrap().is_damaged());
}

#[test]
fn frames_from_planes_are_checked() {
    let gray = |size, planes: &[&[u8]]| Frame::from_planes(size, ChromaFormat::Gray, planes, None);
    assert!(gray((4, 2), &[&[0; 8]]).is_ok());
    assert!(gray((4, 2), &[&[0; 7]]).is_err());
    assert!(gray((4, 2), &[&[0; 8], &[0; 8]]).is_err());
    assert!(gray((0, 0), &[&[]]).is_err());
    assert!(gray((usize::MAX, 2), &[&[]]).is_err());
    let color = |planes: &[&[u16]]| {
        Frame::from_planes_16((3, 3), ChromaFormat::Yuv420, 10, planes, Some(5))
    };
    let frame = color(&[&[1023; 9], &[1; 4], &[2; 4]]).unwrap();
    assert_eq!((frame.bit_depth(0), frame.timestamp()), (10, Some(5)));
    assert!(color(&[&[1024; 9], &[1; 4], &[2; 4]]).is_err());
}

/// `VIDEO_TRACER_SEED` and `VIDEO_TRACER_ROUNDS` choose what is tried, as in `fuzz.rs`.
#[test]
fn damaged_data_does_not_panic() {
    let number = |name: &str, default: u64| {
        env::var(name).map_or(default, |value| value.parse().expect("a number"))
    };
    let first = number("VIDEO_TRACER_SEED", 0);
    let rounds = number("VIDEO_TRACER_ROUNDS", 20);
    for name in FILES {
        let frames = read(&load(name));
        for seed in first..first + rounds {
            let mut state = (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut random = |end: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize % end
            };
            let mut enhancer = Enhancer::with_version(random(4) as u8);
            for (base, data) in &frames {
                let mut data = data.clone();
                for _ in 0..random(4) {
                    // Half of the time near the start, where the headers are.
                    let end = [data.len(), data.len().min(60)][random(2)];
                    data[random(end)] = [1 << random(8), random(256)][random(2)] as u8;
                }
                if random(10) == 0 {
                    data.truncate(random(data.len()));
                }
                let _ = enhancer.enhance(base, &data);
            }
        }
    }
}
