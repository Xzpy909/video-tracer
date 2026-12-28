//! Decodes the streams in `tests/data` and damaged versions of them.

mod common;

use common::{STREAMS, Stream, decode};
use video_tracer::{ChromaFormat, Codec, Decoder, Error, FieldOrder, Frame};

fn stream(name: &str) -> &'static Stream {
    STREAMS.iter().find(|stream| stream.name == name).unwrap()
}

/// The samples of a frame, with two bytes each if they have more than 8 bits.
fn raw(frame: &Frame) -> Vec<u8> {
    let mut bytes = Vec::new();
    for plane in 0..frame.plane_count() {
        bytes.extend(frame.rows(plane).into_iter().flatten().flatten());
        let rows = frame.rows_16(plane).into_iter().flatten().flatten();
        bytes.extend(rows.flat_map(|sample| sample.to_le_bytes()));
    }
    bytes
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
    for stream in STREAMS {
        let (frames, errors) = decode(stream.codec, stream.packets(), 1);
        assert_eq!(errors, [], "{}", stream.name);
        let actual = frames
            .iter()
            .map(|frame| format!("{:08x}", crc32(&raw(frame))));
        let expected: Vec<_> = stream.checksums.lines().collect();
        assert_eq!(actual.collect::<Vec<_>>(), expected, "{}", stream.name);
        assert!(frames.iter().all(|frame| !frame.is_damaged()));
    }
}

#[test]
fn threads_change_nothing() {
    for stream in STREAMS {
        let (expected, _) = decode(stream.codec, stream.packets(), 1);
        let (frames, _) = decode(stream.codec, stream.packets(), 3);
        assert!(frames == expected, "{}", stream.name);
    }
}

/// Every packet has its own time, and frames come out in the order in which
/// they are shown.
#[test]
fn timestamps_go_with_their_frames() {
    let (frames, _) = decode(Codec::Mpeg2, stream("frames.m2v").packets(), 1);
    let times: Vec<_> = frames
        .iter()
        .map(|frame| frame.timestamp().unwrap())
        .collect();
    // One I or P frame, and then the two B frames before it.
    assert_eq!(times[..7], [0, 2, 3, 1, 5, 6, 4]);
    assert!(frames[0].is_key() && !frames[1].is_key());
}

#[test]
fn facts_about_frames() {
    let (frames, _) = decode(Codec::Mpeg2, stream("422.m2v").packets(), 1);
    let frame = &frames[0];
    assert_eq!((frame.width(), frame.height()), (118, 70));
    assert_eq!(frame.chroma_format(), ChromaFormat::Yuv422);
    assert_eq!(frame.plane_size(1), (59, 70));
    assert_eq!((frame.bit_depth(0), frame.plane_count()), (8, 3));
    assert_eq!(frame.rows(2).unwrap().len(), 70);
    assert!(frame.rows_16(0).is_none());
    assert_eq!(frame.interlaced(), None);

    let (frames, _) = decode(Codec::Mpeg2, stream("interlaced.m2v").packets(), 1);
    assert_eq!(frames[0].interlaced(), Some(FieldOrder::TopFirst));
}

#[test]
fn more_than_8_bits() {
    let (frames, _) = decode(Codec::ProRes, stream("4444.prores").packets(), 1);
    let frame = &frames[0];
    assert_eq!(frame.chroma_format(), ChromaFormat::Yuv444);
    assert_eq!(frame.plane_count(), 4);
    assert_eq!((frame.bit_depth(0), frame.bit_depth(3)), (12, 12));
    assert_eq!(frame.plane_size(3), (120, 72));
    assert!(frame.rows(0).is_none());
    // The picture is half transparent everywhere.
    let row = frame.rows_16(3).unwrap().last().unwrap();
    assert!(row.iter().all(|&sample| sample.abs_diff(2048) < 16));

    let (frames, _) = decode(Codec::ProRes, stream("interlaced.prores").packets(), 1);
    assert_eq!(frames[0].interlaced(), Some(FieldOrder::BottomFirst));
    assert_eq!((frames[0].bit_depth(0), frames[0].bit_depth(3)), (10, 0));
    // The container can say that it is another kind.
    let mut decoder = Decoder::new(Codec::ProRes);
    decoder.set_fourcc(*b"ap4h");
    decoder
        .decode(stream("422.prores").packets()[0], None)
        .unwrap();
    assert_eq!(decoder.next_frame().unwrap().bit_depth(0), 12);
}

#[test]
fn decoding_can_start_again() {
    for stream in STREAMS {
        let packets = stream.packets();
        let (expected, _) = decode(stream.codec, packets.iter().copied(), 1);
        let mut decoder = Decoder::new(stream.codec);
        for packet in &packets[..packets.len() / 2] {
            decoder.decode(packet, None).unwrap();
        }
        decoder.reset();
        assert!(decoder.next_frame().is_none());
        for (number, packet) in packets.iter().enumerate() {
            decoder.decode(packet, Some(number as i64)).unwrap();
        }
        decoder.flush();
        let frames: Vec<_> = std::iter::from_fn(|| decoder.next_frame()).collect();
        assert!(frames == expected, "{}", stream.name);
    }
}

/// DivX puts a B frame together with the frame after it, and fills the gap with an
/// empty packet.
#[test]
fn packed_frames() {
    let packets = stream("frames.m4v").packets();
    let (expected, _) = decode(Codec::Mpeg4, packets.iter().copied(), 1);
    let mut first = b"\0\0\x01\xb2DivX503b1393p".to_vec();
    first.extend(packets[0]);
    let mut packed = vec![first];
    for group in packets[1..].chunks(3) {
        packed.push([group[0], group[1]].concat());
        packed.push(group[2].to_vec());
        // A P picture without any contents.
        packed.push(b"\0\0\x01\xb6\x50\x9f".to_vec());
    }
    let (frames, errors) = decode(Codec::Mpeg4, packed.iter().map(Vec::as_slice), 1);
    assert_eq!(errors, []);
    assert_eq!(frames.len(), expected.len());
    let pairs = frames.iter().zip(&expected);
    assert!(pairs.clone().all(|(a, b)| raw(a) == raw(b)));
    // Each frame has the time of the packet in which it was due.
    let times = frames.iter().map(|frame| frame.timestamp().unwrap());
    assert_eq!(times.take(4).collect::<Vec<_>>(), [0, 2, 3, 1]);
}

#[test]
fn missing_things_are_errors() {
    let packets = stream("frames.m2v").packets();
    // Without the sequence header, and then without an I frame.
    let (frames, errors) = decode(Codec::Mpeg2, packets[1..4].iter().copied(), 1);
    assert_eq!(frames.len(), 0);
    assert!(
        errors
            .iter()
            .all(|error| matches!(error, Error::Missing(_)))
    );
    let mut decoder = Decoder::new(Codec::Mpeg2);
    decoder.decode(packets[0], None).unwrap();
    decoder.reset();
    assert!(matches!(
        decoder.decode(packets[1], None),
        Err(Error::Missing(_))
    ));
}

/// Mean difference between the luma samples of two frames.
fn difference(a: &Frame, b: &Frame) -> f64 {
    let pairs = a
        .rows(0)
        .unwrap()
        .flatten()
        .zip(b.rows(0).unwrap().flatten());
    let sum: u64 = pairs.map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    sum as f64 / (a.width() * a.height()) as f64
}

#[test]
fn lost_macroblocks_are_filled_in() {
    let packets = stream("frames.m2v").packets();
    let (intact, _) = decode(Codec::Mpeg2, packets.iter().copied(), 1);
    // The first P frame ends early.
    let mut damaged = packets.clone();
    damaged[1] = &packets[1][..packets[1].len() / 2];
    let (frames, _) = decode(Codec::Mpeg2, damaged, 1);
    assert_eq!(frames.len(), intact.len());
    assert!(frames[3].missing_macroblocks() > 0 && frames[3].is_damaged());
    assert!(difference(&frames[3], &intact[3]) < 12.0);
    // The B frames before it depend on it, but not the first frame.
    assert!(frames[1].is_damaged() && frames[1].missing_macroblocks() == 0);
    assert!(frames[0] == intact[0]);
}

#[test]
fn damaged_streams_do_not_panic() {
    let mut state = 1u32;
    let mut random = |below: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % below
    };
    for stream in STREAMS {
        for round in 0..30 {
            let mut damaged = stream.data.to_vec();
            if round % 5 == 0 {
                damaged.truncate(random(stream.data.len()));
            }
            for _ in 0..round % 12 {
                // Every third round hits the headers at the start.
                let range = if round % 3 == 0 { 60 } else { damaged.len() };
                if let Some(byte) = damaged.get_mut(random(range.max(1))) {
                    *byte ^= 1 << random(8);
                }
            }
            decode(
                stream.codec,
                video_tracer::packets(stream.codec, &damaged),
                1,
            );
        }
    }
}
