//! Decodes the streams in `tests/data` and damaged versions of them.

mod common;

use common::{B_PICTURES_FIRST, STREAMS, Stream, decode};
use video_tracer::{
    ChromaFormat, Codec, Decoder, Error, FieldOrder, Frame, SensorColor, SensorPattern,
};

fn stream(name: &str) -> &'static Stream {
    STREAMS.iter().find(|stream| stream.name == name).unwrap()
}

fn decode_all(name: &str) -> (Vec<Frame>, Vec<Error>) {
    decode(stream(name), stream(name).packets(), 1)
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
        let (frames, errors) = decode(stream, stream.packets(), 1);
        assert_eq!(errors, [], "{}", stream.name);
        assert_checksums(stream, &frames);
    }
}

fn assert_checksums(stream: &Stream, frames: &[Frame]) {
    let actual = frames
        .iter()
        .map(|frame| format!("{:08x}", crc32(&raw(frame))));
    let expected: Vec<_> = stream.checksums.lines().collect();
    assert_eq!(actual.collect::<Vec<_>>(), expected, "{}", stream.name);
    assert!(frames.iter().all(|frame| !frame.is_damaged()));
}

#[test]
fn b_pictures_change_the_order() {
    for stream in B_PICTURES_FIRST {
        let (frames, errors) = decode(stream, stream.packets(), 2);
        assert!(matches!(errors[..], [Error::Missing(_)]), "{}", stream.name);
        assert_checksums(stream, &frames);
    }
}

/// Nothing is predicted from some pictures of Sorenson Spark. FFmpeg leaves out such a picture
/// if it is the second one.
#[test]
fn disposable_pictures() {
    let first = stream("frames.spark.avi");
    let packets = first.packets();
    let (expected, _) = decode(first, packets.iter().copied(), 1);
    // The kind of picture is in two bits after the size.
    let mut disposable = packets[1].to_vec();
    assert_eq!(disposable[6] & 0x60, 0x20);
    disposable[6] ^= 0x60;
    let changed = [packets[0], &disposable, packets[1], packets[2]];
    let (frames, errors) = decode(first, changed, 1);
    assert_eq!(errors, []);
    let shown = [0, 1, 1, 2].map(|number| raw(&expected[number]));
    assert!(frames.iter().map(raw).eq(shown));
}

/// These formats do not have their size in their own headers, and WMV2 needs some more.
#[test]
fn windows_formats_need_the_container() {
    let first = stream("frames.wmv2.avi");
    let packet = first.packets()[0];
    let mut decoder = Decoder::new(Codec::Wmv2);
    for _ in 0..2 {
        assert!(matches!(
            decoder.decode(packet, None),
            Err(Error::Missing(_))
        ));
        decoder.set_size(120, 72);
    }
    decoder.configure(first.config()).unwrap();
    decoder.decode(packet, None).unwrap();
    assert!(decoder.next_frame().unwrap().is_key());

    // Without the second half, the rest comes from the last frame.
    let packets = stream("frames.msmpeg4.avi").packets();
    let half = &packets[1][..packets[1].len() / 2];
    let (frames, errors) = decode(stream("frames.msmpeg4.avi"), [packets[0], half], 1);
    assert_eq!((frames.len(), errors.len()), (2, 1));
    assert!((1..40).contains(&frames[1].missing_macroblocks()));
    assert!(difference(&frames[0], &frames[1]) < 12.0);
}

/// Where the picture of an MPEG-4 packet starts, after all headers.
fn start_of_picture(packet: &[u8]) -> usize {
    let start = packet.windows(4).position(|code| code == [0, 0, 1, 0xb6]);
    start.unwrap()
}

#[test]
fn mpeg4_without_headers() {
    let first = stream("frames.m4v");
    let all = first.packets();
    let packets: Vec<_> = all
        .iter()
        .map(|packet| &packet[start_of_picture(packet)..])
        .collect();
    let mut decoder = Decoder::new(Codec::Mpeg4);
    assert!(matches!(
        decoder.decode(packets[0], None),
        Err(Error::Missing(_))
    ));
    decoder.set_size(120, 72);
    // Some encoders put something else in place of the start code.
    let other = [b"WV0\xf0", &packets[1][4..]].concat();
    let mut frames = Vec::new();
    for (number, &packet) in packets.iter().enumerate() {
        let packet = if number == 1 { &other } else { packet };
        decoder.decode(packet, Some(number as i64)).unwrap();
        frames.extend(std::iter::from_fn(|| decoder.next_frame()));
    }
    decoder.flush();
    frames.extend(std::iter::from_fn(|| decoder.next_frame()));
    // Nothing tells that there will be B pictures, so the second picture does not wait for
    // them.
    let times: Vec<_> = frames.iter().map(|frame| frame.timestamp()).collect();
    assert_eq!(times[..4], [0, 1, 2, 3].map(Some));
    frames[1..4].rotate_left(1);
    assert_checksums(first, &frames);
}

/// Microsoft's first encoder wrote a wrong size.
#[test]
fn mpeg4_with_the_size_of_the_container() {
    let packet = stream("frames.m4v").packets()[0];
    for (fourcc, size) in [(b"MP4S", (126, 78)), (b"XVID", (120, 72))] {
        let mut decoder = Decoder::new(Codec::Mpeg4);
        decoder.set_size(126, 78);
        decoder.set_fourcc(*fourcc);
        decoder.decode(packet, None).unwrap();
        decoder.flush();
        let frame = decoder.next_frame().unwrap();
        assert_eq!((frame.width(), frame.height()), size);
    }
}

/// Files from DivX have a B picture in the packet of the picture before, and then an empty
/// packet in its place. Some programs take the empty ones out.
#[test]
fn packed_b_pictures() {
    let first = stream("interlaced.m4v");
    let packets = first.packets();
    let start = start_of_picture(packets[0]);
    let note = b"\0\0\x01\xb2DivX503b1393p";
    let key = [&packets[0][..start], note, &packets[0][start..]].concat();
    // I and P pictures without anything that is coded are only for the time.
    let empty = &[0, 0, 1, 0xb6, 0x50, 0x40][..];
    let is_b = |packet: &[u8]| packet[start_of_picture(packet) + 4] >> 6 == 2;
    let mut packed = vec![key];
    let mut has_empty = vec![false];
    for &packet in &packets[1..] {
        if is_b(packet) {
            packed.last_mut().unwrap().extend(packet);
            packed.push(empty.to_vec());
            has_empty.push(true);
        } else {
            packed.push(packet.to_vec());
            has_empty.push(false);
        }
    }
    assert!(has_empty.contains(&true));
    let (expected, errors) = decode(first, packed.iter().map(|packet| &packet[..]), 1);
    assert_eq!(errors, []);
    assert_eq!(expected.len(), packets.len());
    let without = packed
        .iter()
        .zip(&has_empty)
        .filter(|(_, is_empty)| !**is_empty);
    let (frames, errors) = decode(first, without.map(|(packet, _)| &packet[..]), 1);
    assert_eq!(errors, []);
    assert!(frames.iter().map(raw).eq(expected.iter().map(raw)));
}

/// Avid's files have rows above the picture that the container does not count.
#[test]
fn motion_jpeg_with_hidden_rows() {
    let packet = stream("frames.mjpeg").packets()[0];
    let decode = |fourcc: &[u8; 4], height| {
        let mut decoder = Decoder::new(Codec::MotionJpeg);
        decoder.set_size(120, height);
        decoder.set_fourcc(*fourcc);
        decoder.decode(packet, None).unwrap();
        decoder.next_frame().unwrap()
    };
    let whole = decode(b"AVRN", 72);
    let part = decode(b"AVRN", 62);
    assert_eq!((whole.height(), part.height()), (72, 62));
    for (plane, hidden) in [(0, 10), (1, 5), (2, 5)] {
        let rows = whole.rows(plane).unwrap().skip(hidden);
        assert!(part.rows(plane).unwrap().eq(rows));
    }
    assert_eq!(decode(b"MJPG", 62).height(), 72);
    assert_eq!(decode(b"AVRN", 40).height(), 72);
}

/// An image with two pictures, one below the other.
#[test]
fn sigmatel_has_several_pictures_in_an_image() {
    let (images, _) = decode_all("frames.mjpeg");
    let mut decoder = Decoder::new(Codec::SigmatelJpeg);
    let packet = stream("frames.mjpeg").packets()[0];
    assert!(decoder.decode(packet, None).is_err());
    decoder.configure(&2u32.to_le_bytes()).unwrap();
    decoder.decode(packet, Some(7)).unwrap();
    let (first, second) = (decoder.next_frame().unwrap(), decoder.next_frame().unwrap());
    assert!(decoder.next_frame().is_none());
    assert_eq!((first.timestamp(), second.timestamp()), (Some(7), None));
    assert_eq!(first.height(), images[0].height() / 2);
    for plane in 0..3 {
        let rows =
            |frame: &Frame| -> Vec<_> { frame.rows(plane).unwrap().map(<[u8]>::to_vec).collect() };
        assert_eq!([rows(&first), rows(&second)].concat(), rows(&images[0]));
    }
}

#[test]
fn threads_change_nothing() {
    for stream in STREAMS {
        let (expected, _) = decode(stream, stream.packets(), 1);
        let (frames, _) = decode(stream, stream.packets(), 3);
        assert!(frames == expected, "{}", stream.name);
    }
}

/// Every packet has its own time, and frames come out in the order in which
/// they are shown.
#[test]
fn timestamps_go_with_their_frames() {
    let (frames, _) = decode_all("frames.m2v");
    let times: Vec<_> = frames
        .iter()
        .map(|frame| frame.timestamp().unwrap())
        .collect();
    // One I or P frame, and then the two B frames before it.
    assert_eq!(times[..7], [0, 2, 3, 1, 5, 6, 4]);
    assert!(frames[0].is_key() && !frames[1].is_key());
}

/// The times in an AVI file are those of the packets.
#[test]
fn decoding_times_go_on_with_b_frames() {
    let packets = stream("frames.m2v").packets();
    let mut decoder = stream("frames.m2v").decoder(1);
    decoder.set_decoding_times(true);
    // A jump does not change that.
    decoder.reset();
    let mut times = Vec::new();
    for (number, packet) in packets.iter().enumerate() {
        decoder.decode(packet, Some(number as i64)).unwrap();
        times.extend(std::iter::from_fn(|| decoder.next_frame()?.timestamp()));
    }
    decoder.flush();
    times.extend(std::iter::from_fn(|| decoder.next_frame()?.timestamp()));
    assert_eq!(times, Vec::from_iter(0..packets.len() as i64));
}

/// MKV files leave out the size and `icpf` at the start.
#[test]
fn prores_as_in_mkv_files() {
    let packets = stream("422.prores").packets();
    let packets = packets.iter().map(|packet| &packet[8..]);
    let (frames, errors) = decode(stream("422.prores"), packets, 1);
    assert_eq!(errors, []);
    assert_checksums(stream("422.prores"), &frames);
}

#[test]
fn facts_about_frames() {
    let (frames, _) = decode_all("422.m2v");
    let frame = &frames[0];
    assert_eq!((frame.width(), frame.height()), (118, 70));
    assert_eq!(frame.chroma_format(), ChromaFormat::Yuv422);
    assert_eq!(frame.plane_size(1), (59, 70));
    assert_eq!((frame.bit_depth(0), frame.plane_count()), (8, 3));
    assert_eq!(frame.rows(2).unwrap().len(), 70);
    assert!(frame.rows_16(0).is_none());
    assert_eq!(frame.interlaced(), None);
    // There are only three planes.
    assert!(frame.rows(3).is_none() && frame.rows_16(3).is_none());
    assert_eq!((frame.plane_size(3), frame.bit_depth(3)), ((0, 0), 0));

    let (frames, _) = decode_all("interlaced.m2v");
    assert_eq!(frames[0].interlaced(), Some(FieldOrder::TopFirst));
}

#[test]
fn more_than_8_bits() {
    let (frames, _) = decode_all("4444.prores");
    let frame = &frames[0];
    assert_eq!(frame.chroma_format(), ChromaFormat::Yuv444);
    assert_eq!(frame.plane_count(), 4);
    assert_eq!((frame.bit_depth(0), frame.bit_depth(3)), (12, 12));
    assert_eq!(frame.plane_size(3), (120, 72));
    assert!(frame.rows(0).is_none());
    // The picture is half transparent everywhere.
    let row = frame.rows_16(3).unwrap().last().unwrap();
    assert!(row.iter().all(|&sample| sample.abs_diff(2048) < 16));

    let (frames, _) = decode_all("interlaced.prores");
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
fn facts_from_editing_formats() {
    let (frames, _) = decode_all("625.dv");
    let frame = &frames[0];
    assert_eq!((frame.width(), frame.height()), (720, 576));
    assert_eq!(frame.pixel_aspect(), Some((16, 15)));
    assert_eq!(frame.interlaced(), Some(FieldOrder::BottomFirst));
    assert_eq!(
        decode_all("525.dv").0[0].chroma_format(),
        ChromaFormat::Yuv411
    );

    let (frames, _) = decode_all("random-4.dnxhr");
    assert_eq!(frames[0].chroma_format(), ChromaFormat::Yuv444);
    assert_eq!(frames[0].bit_depth(1), 10);
    // The same with 4:2:0, which is not supported.
    let mut packet = stream("random-4.dnxhr").packets()[0].to_vec();
    packet[0x2c] = packet[0x2c] & 0x9f | 1 << 5;
    let is_420 = Decoder::new(Codec::Dnxhd).decode(&packet, None);
    assert!(matches!(is_420, Err(Error::Unsupported(_))));
    // Green, blue and red.
    let (frames, _) = decode_all("random-12.mjpeg");
    assert_eq!(frames[0].color().matrix, 0);

    // Gray, with how opaque it is.
    let (frames, _) = decode_all("random-14.ffv1.avi");
    assert_eq!(frames[0].chroma_format(), ChromaFormat::Gray);
    assert_eq!((frames[0].plane_count(), frames[0].bit_depth(1)), (2, 8));

    let mut decoder = Decoder::new(Codec::Ffv1);
    let packet = stream("random-3.ffv1.avi").packets()[0];
    let without_size = decoder.decode(packet, None);
    assert!(matches!(without_size, Err(Error::Missing(_))));
}

#[test]
fn decoding_can_start_again() {
    for stream in STREAMS {
        let packets = stream.packets();
        let (expected, _) = decode(stream, packets.iter().copied(), 1);
        let mut decoder = stream.decoder(1);
        for (number, packet) in packets[..packets.len() / 2].iter().enumerate() {
            stream.tell_key_frame(number, &mut decoder);
            decoder.decode(packet, None).unwrap();
        }
        decoder.reset();
        assert!(decoder.next_frame().is_none());
        for (number, packet) in packets.iter().enumerate() {
            stream.tell_key_frame(number, &mut decoder);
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
    let (expected, _) = decode(stream("frames.m4v"), packets.iter().copied(), 1);
    let mut first = b"\0\0\x01\xb2DivX503b1393p".to_vec();
    first.extend(packets[0]);
    let mut packed = vec![first];
    for group in packets[1..].chunks(3) {
        packed.push([group[0], group[1]].concat());
        packed.push(group[2].to_vec());
        // A P picture without any contents.
        packed.push(b"\0\0\x01\xb6\x50\x9f".to_vec());
    }
    let (frames, errors) = decode(stream("frames.m4v"), packed.iter().map(Vec::as_slice), 1);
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
    let (frames, errors) = decode(stream("frames.m2v"), packets[1..4].iter().copied(), 1);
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

#[test]
fn huge_sizes_are_errors() {
    for stream in STREAMS {
        let mut decoder = stream.decoder(1);
        decoder.set_size(0x7fff_ffff, 0x7fff_ffff);
        for packet in stream.packets() {
            // Many formats have the size in the packets instead.
            let _ = decoder.decode(packet, None);
        }
    }
    let stream = stream("frames.wmv2.avi");
    let mut decoder = stream.decoder(1);
    decoder.set_size(0x7fff_ffff, 0x7fff_ffff);
    for packet in stream.packets() {
        assert!(matches!(
            decoder.decode(packet, None),
            Err(Error::Unsupported(_))
        ));
    }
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
    let (intact, _) = decode(stream("frames.m2v"), packets.iter().copied(), 1);
    // The first P frame ends early.
    let mut damaged = packets.clone();
    damaged[1] = &packets[1][..packets[1].len() / 2];
    let (frames, _) = decode(stream("frames.m2v"), damaged, 1);
    assert_eq!(frames.len(), intact.len());
    assert!(frames[3].missing_macroblocks() > 0 && frames[3].is_damaged());
    assert!(difference(&frames[3], &intact[3]) < 12.0);
    // The B frames before it depend on it, but not the first frame.
    assert!(frames[1].is_damaged() && frames[1].missing_macroblocks() == 0);
    assert!(frames[0] == intact[0]);
}

#[test]
fn lost_slices_keep_the_last_frame() {
    let packets = stream("frames.ffv1.avi").packets();
    let (intact, _) = decode(stream("frames.ffv1.avi"), packets.iter().copied(), 1);
    // The last of four slices of the third frame has a wrong bit.
    let mut changed = packets[2].to_vec();
    let place = changed.len() - 40;
    changed[place] ^= 1;
    let mut damaged = packets.clone();
    damaged[2] = &changed;
    let (frames, errors) = decode(stream("frames.ffv1.avi"), damaged, 1);
    // The following frames need it, up to the next one that is a key frame.
    assert_eq!(errors.len(), 4);
    assert_eq!(frames.len(), 7);
    let all = &intact;
    for (number, (frame, intact)) in frames.iter().zip(all).enumerate() {
        assert_eq!(frame.is_damaged(), (2..6).contains(&number));
        assert_eq!(frame == intact, !frame.is_damaged());
        let rows = frame.rows_16(0).unwrap().zip(intact.rows_16(0).unwrap());
        assert!(rows.take(36).all(|(a, b)| a == b));
        let old = all[1].rows_16(0).unwrap();
        let mut rows = frame.rows_16(0).unwrap().zip(old).skip(36);
        assert!(!frame.is_damaged() || rows.all(|(a, b)| a[60..] == b[60..]));
    }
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
            decode(stream, stream.split(&damaged), 1);
        }
    }
}

/// MKV and MP4 have the headers of Theora in one piece, and Ogg has them as packets.
#[test]
fn theora_headers_can_be_packets() {
    let stream = stream("frames.theora.avi");
    let (expected, _) = decode(stream, stream.packets(), 1);
    let config = stream.config();
    // This file has the size of each header before it.
    let mut headers = Vec::new();
    let mut rest = config;
    while let Some((size, others)) = rest.split_first_chunk() {
        let (header, others) = others.split_at(u16::from_be_bytes(*size).into());
        headers.push(header);
        rest = others;
    }
    assert_eq!(headers.len(), 3);
    let mut decoder = Decoder::new(Codec::Theora);
    let packets = stream.packets();
    let without_headers = decoder.decode(packets[0], None);
    assert!(matches!(without_headers, Err(Error::Missing(_))));
    for header in &headers {
        decoder.decode(header, None).unwrap();
        assert!(decoder.next_frame().is_none());
    }
    let without_key_frame = decoder.decode(packets[1], None);
    assert!(matches!(without_key_frame, Err(Error::Missing(_))));
    for (packet, expected) in packets.iter().zip(&expected) {
        decoder.decode(packet, None).unwrap();
        assert_eq!(raw(&decoder.next_frame().unwrap()), raw(expected));
    }
    // The last picture stays for longer.
    decoder.decode(&[], None).unwrap();
    assert!(decoder.next_frame().is_none());

    // The way of MKV: sizes as sums of bytes.
    let mut config = vec![2];
    for header in &headers[..2] {
        config.resize(config.len() + header.len() / 255, 255);
        config.push((header.len() % 255) as u8);
    }
    config.extend(headers.concat());
    let mut decoder = Decoder::new(Codec::Theora);
    decoder.configure(&config).unwrap();
    decoder.decode(packets[0], None).unwrap();
    assert_eq!(raw(&decoder.next_frame().unwrap()), raw(&expected[0]));
}

#[test]
fn cinepak_with_a_palette() {
    let stream = stream("random-41.cinepak.avi");
    let packet = stream.packets()[0];
    let (frames, _) = decode(stream, [packet], 1);
    let frame = &frames[0];
    // Green, blue and red.
    assert_eq!((frame.plane_count(), frame.color().matrix), (3, 0));
    assert_eq!(frame.chroma_format(), ChromaFormat::Yuv444);

    let mut decoder = Decoder::new(Codec::Cinepak);
    decoder.set_bits_per_pixel(8);
    let without_palette = decoder.decode(packet, None);
    assert!(matches!(without_palette, Err(Error::Missing(_))));
    // The palette can change at any time.
    for color in [[10, 20, 30, 0], [40, 50, 60, 0]] {
        decoder.configure(&color.repeat(256)).unwrap();
        decoder.decode(packet, None).unwrap();
        let frame = decoder.next_frame().unwrap();
        for (plane, place) in [(0, 1), (1, 0), (2, 2)] {
            let mut samples = frame.rows(plane).unwrap().flatten();
            assert!(samples.all(|&sample| sample == color[place]));
        }
    }
}

#[test]
fn facts_from_ut_video() {
    let (frames, _) = decode_all("random-14.utvideo.avi");
    let frame = &frames[0];
    // Green, blue, red and how opaque it is.
    assert_eq!((frame.plane_count(), frame.color().matrix), (4, 0));
    assert_eq!((frame.bit_depth(0), frame.bit_depth(3)), (10, 10));
    let (frames, _) = decode_all("random-31.utvideo.avi");
    assert!(frames[0].interlaced().is_some());

    let stream = stream("frames.utvideo.avi");
    let mut decoder = Decoder::new(Codec::UtVideo);
    decoder.configure(stream.config()).unwrap();
    decoder.set_size(120, 72);
    let without_variant = decoder.decode(stream.packets()[0], None);
    assert!(matches!(without_variant, Err(Error::Missing(_))));
    decoder.set_fourcc(*b"ULY0");
    decoder.decode(stream.packets()[0], None).unwrap();
    assert!(decoder.next_frame().is_some());
    decoder.set_fourcc(*b"ULX0");
    let unknown = decoder.decode(stream.packets()[0], None);
    assert!(matches!(unknown, Err(Error::Unsupported(_))));
}

#[test]
fn samples_of_a_sensor() {
    let first = |name| decode_all(name).0.swap_remove(0);
    for (name, pattern) in [
        ("random-1.raw.cineform.avi", SensorPattern::Rggb),
        ("random-4.prores-raw.avi", SensorPattern::Rggb),
        ("random-18.jxs", SensorPattern::Rggb),
        ("random-195.jxs", SensorPattern::Bggr),
        ("random-307.jxs", SensorPattern::Grbg),
        ("random-391.jxs", SensorPattern::Gbrg),
    ] {
        let frame = first(name);
        assert_eq!(frame.sensor(), Some(pattern), "{name}");
        assert_eq!(frame.plane_count(), 1);
        assert_eq!(frame.chroma_format(), ChromaFormat::Gray);
    }
    for name in ["random-1.cineform.avi", "random-360.jxs", "422.prores"] {
        assert_eq!(first(name).sensor(), None, "{name}");
    }
    let colors = |pattern: SensorPattern| {
        let places = [(0, 0), (1, 0), (0, 1), (1, 1), (2, 2), (5, 4)];
        places.map(|(x, y)| pattern.color_at(x, y))
    };
    use SensorColor::{Blue, Green, Red};
    assert_eq!(
        colors(SensorPattern::Rggb),
        [Red, Green, Green, Blue, Red, Green]
    );
    assert_eq!(
        colors(SensorPattern::Gbrg),
        [Green, Blue, Red, Green, Green, Blue]
    );
}

#[test]
fn pictures_and_colors_of_jpeg_xs() {
    let data = stream("random-360.jxs").data;
    let mut decoder = Decoder::new(Codec::JpegXs);
    decoder.decode(data, Some(7)).unwrap();
    let usual = decoder.next_frame().unwrap();
    assert_eq!((usual.plane_count(), usual.color().matrix), (4, 2));
    // What is in a file, and that with red, green and blue there.
    let box_with = |contents: &[u8]| [&[0, 0, 0, 19], &b"colr"[..], contents].concat();
    let bt709 = box_with(&[5, 0, 0, 0, 1, 0, 1, 0, 1, 0x80]);
    let rgb = box_with(&[1, 0, 0, 0, 0, 0, 16]);
    let all = [&bt709, data, &rgb, data].concat();
    decoder.decode(&all, Some(7)).unwrap();
    let frames = [(); 2].map(|()| decoder.next_frame().unwrap());
    assert!(decoder.next_frame().is_none());
    assert_eq!(raw(&frames[0]), raw(&usual));
    assert_eq!(frames[0].color().matrix, 1);
    assert_eq!(frames[0].color().full_range, Some(true));
    assert_eq!(frames[1].color().matrix, 0);
    let plane = |frame: &Frame, number| frame.rows(number).unwrap().collect::<Vec<_>>().concat();
    assert_eq!(plane(&frames[1], 0), plane(&usual, 1));
    assert_eq!(plane(&frames[1], 2), plane(&usual, 0));
    assert_eq!(frames.map(|frame| frame.timestamp()), [Some(7), None]);
    // From the container.
    decoder
        .configure(&box_with(b"nclx\0\x09\0\x10\0\x09\0"))
        .unwrap();
    decoder.decode(data, None).unwrap();
    let color = decoder.next_frame().unwrap().color();
    assert_eq!((color.primaries, color.transfer, color.matrix), (9, 16, 9));
    // Only the start is there.
    decoder.decode(&data[..2000], None).unwrap_err();
    assert!(decoder.next_frame().unwrap().is_damaged());
}

/// VP3 has no headers at all.
#[test]
fn facts_from_magicyuv_and_lagarith() {
    let (frames, _) = decode_all("random-7.magicyuv.avi");
    assert!(frames[0].interlaced().is_some());
    let (frames, _) = decode_all("random-30.magicyuv.avi");
    assert_eq!((frames[0].bit_depth(0), frames[0].color().matrix), (10, 1));
    let (frames, _) = decode_all("random-10.magicyuv.avi");
    assert_eq!((frames[0].plane_count(), frames[0].bit_depth(3)), (4, 8));
    assert_eq!(frames[0].color().matrix, 5);
    assert_eq!(frames[0].color().full_range, Some(true));
    // Green, blue, red and how opaque it is.
    let (frames, _) = decode_all("random-4.lagarith.avi");
    let frame = &frames[0];
    assert_eq!((frame.plane_count(), frame.color().matrix), (4, 0));
    // An odd size, where chroma has a sample for the last column and row.
    let (frames, _) = decode_all("random-27.lagarith.avi");
    assert_eq!(frames[0].plane_size(0), (25, 5));
    assert_eq!(frames[0].plane_size(1), (13, 3));
}

#[test]
fn facts_from_old_formats() {
    let (frames, _) = decode_all("random-14.qtrle.avi");
    assert_eq!((frames[0].plane_count(), frames[0].color().matrix), (4, 0));

    // Without a palette there are no colors, except in QuickTime.
    let mut decoder = Decoder::new(Codec::MicrosoftRle);
    decoder.set_size(5, 1);
    let packet = [5, 1, 0, 1];
    assert!(matches!(
        decoder.decode(&packet, None),
        Err(Error::Missing(_))
    ));
    decoder.configure(&[0, 0, 0, 0, 30, 20, 10, 0]).unwrap();
    decoder.decode(&packet, None).unwrap();
    let frame = decoder.next_frame().unwrap();
    let colors: Vec<_> = (0..3)
        .flat_map(|plane| frame.rows(plane).unwrap())
        .collect();
    assert_eq!(colors, [[20; 5], [30; 5], [10; 5]]);
    assert!(frame.is_key());

    // Rows 1 to 3 change. One encoder writes where they end instead of how many there are.
    let mut decoder = Decoder::new(Codec::QuickTimeAnimation);
    decoder.set_size(2, 4);
    decoder.set_bits_per_pixel(24);
    for [count, right] in [[2, 0], [3, 2]] {
        let mut packet = vec![0, 0, 0, 0, 0, 8, 0, 1, 0, 0, 0, count, 0, right];
        packet.extend([1, 0xfe, 9, 9, 9, 0xff].repeat(2));
        decoder.decode(&packet, None).unwrap();
        let frame = decoder.next_frame().unwrap();
        let rows: Vec<_> = frame.rows(0).unwrap().collect();
        assert_eq!(rows, [[0; 2], [9; 2], [9; 2], [0; 2]]);
        decoder.reset();
    }
}

#[test]
fn facts_from_apv() {
    let (frames, _) = decode_all("random-13.apv");
    let frame = &frames[0];
    assert_eq!((frame.plane_count(), frame.bit_depth(3)), (4, 10));
    assert!(frame.is_key());

    // MP4 files leave out the size of each packet.
    let stream = stream("random-10.apv");
    let packet = stream.packets()[0];
    let (frames, errors) = decode(stream, [&packet[4..]], 1);
    assert!(errors.is_empty());
    assert_checksums(stream, &frames);
    // Without the end, the other tiles are still there.
    let (frames, errors) = decode(stream, [&packet[..packet.len() * 3 / 4]], 2);
    assert_eq!(errors, [Error::UnexpectedEnd]);
    let all = frames[0].width().div_ceil(16) * frames[0].height().div_ceil(16);
    assert!(frames[0].is_damaged() && (1..all).contains(&frames[0].missing_macroblocks()));
}

#[test]
fn facts_from_cineform() {
    // Two frames share a packet, and the next one only says that it is time for the second.
    let (frames, _) = decode_all("random-14.cineform.avi");
    assert_eq!(frames.len(), 2);
    assert_eq!((frames[0].is_key(), frames[1].is_key()), (true, false));
    let times = [frames[0].timestamp(), frames[1].timestamp()];
    assert_eq!(times, [Some(0), Some(1)]);
    let stream = stream("random-14.cineform.avi");
    let (frames, errors) = decode(stream, stream.packets()[1..].iter().copied(), 1);
    assert!(frames.is_empty() && matches!(errors[..], [Error::Missing(_)]));

    let (frames, _) = decode_all("random-7.cineform.avi");
    assert!(frames[0].interlaced().is_some());
    let (frames, _) = decode_all("random-1.cineform.avi");
    let frame = &frames[0];
    assert_eq!((frame.plane_count(), frame.color().matrix), (4, 0));
    assert_eq!((frame.bit_depth(0), frame.bit_depth(3)), (12, 12));
}

#[test]
fn vp3_needs_the_size() {
    let stream = stream("random-154.vp3.avi");
    let packets = stream.packets();
    let mut decoder = Decoder::new(Codec::Vp3);
    let without_size = decoder.decode(packets[0], None);
    assert!(matches!(without_size, Err(Error::Missing(_))));
    decoder.set_size(50, 20);
    let without_key_frame = decoder.decode(packets[1], None);
    assert!(matches!(without_key_frame, Err(Error::Missing(_))));

    // VP4 starts in the same way but is another format here. The version is in the third byte.
    let mut packet = packets[0].to_vec();
    packet[2] = 3 << 3;
    let another_version = decoder.decode(&packet, None);
    assert!(matches!(another_version, Err(Error::Unsupported(_))));
    // This one came before, and works in another way.
    assert_eq!(Codec::from_fourcc(*b"VP30"), None);
}

/// AVI files have VP6 upside down, and Flash videos don't.
#[test]
fn vp6_starts_at_the_bottom_in_avi() {
    let stream = stream("random-107.vp6.avi");
    let (frames, _) = decode(stream, stream.packets(), 1);
    let mut decoder = Decoder::new(Codec::Vp6Flash);
    for (packet, expected) in stream.packets().iter().zip(&frames) {
        decoder.decode(packet, None).unwrap();
        let frame = decoder.next_frame().unwrap();
        for plane in 0..3 {
            let rows: Vec<_> = frame.rows(plane).unwrap().collect();
            let expected: Vec<_> = expected.rows(plane).unwrap().collect();
            assert!(rows.iter().eq(expected.iter().rev()));
        }
    }
}

/// Either the size in the container tells what to show or a byte in front of each packet.
#[test]
fn vp6_hides_columns_and_rows() {
    let stream = stream("random-296.vp6.avi");
    let (expected, _) = decode(stream, stream.packets(), 1);
    let (width, height) = (expected[0].width(), expected[0].height());
    let coded = [width, height].map(|size| size.next_multiple_of(16));
    assert_ne!(coded, [width, height]);

    let mut decoder = Decoder::new(Codec::Vp6Flash);
    decoder.decode(stream.packets()[0], None).unwrap();
    let frame = decoder.next_frame().unwrap();
    assert_eq!([frame.width(), frame.height()], coded);

    let hidden = (coded[0] - width) << 4 | (coded[1] - height);
    let mut decoder = Decoder::new(Codec::Vp6Flash);
    decoder.configure(&[hidden as u8]).unwrap();
    for (packet, expected) in stream.packets().iter().zip(&expected) {
        decoder.decode(packet, None).unwrap();
        assert_eq!(raw(&decoder.next_frame().unwrap()), raw(expected));
    }
}

#[test]
fn vp6_tells_about_transparency_and_fields() {
    let (frames, _) = decode_all("random-237.vp6.avi");
    assert_eq!(frames[0].plane_count(), 4);
    assert_eq!(frames[0].bit_depth(3), 8);
    assert_eq!(frames[0].interlaced(), None);
    assert!(frames[0].is_key());
    let (frames, _) = decode_all("random-62.interlaced.vp6.avi");
    assert_eq!(frames[0].plane_count(), 3);
    assert_eq!(frames[0].bit_depth(3), 0);
    assert_eq!(frames[0].interlaced(), Some(FieldOrder::TopFirst));
}

/// What is lost comes from the last frame.
#[test]
fn vp6_goes_on_after_a_short_packet() {
    for name in ["random-62.interlaced.vp6.avi", "random-156.vp6.avi"] {
        let stream = stream(name);
        let packets = stream.packets();
        let mut incomplete = 0;
        for size in 1..packets[1].len() {
            let mut decoder = stream.decoder(1);
            decoder.decode(packets[0], None).unwrap();
            assert!(!decoder.next_frame().unwrap().is_damaged());
            let result = decoder.decode(&packets[1][..size], None);
            // There is no frame if the start is not complete.
            if let Some(frame) = decoder.next_frame() {
                assert_eq!(frame.missing_macroblocks() > 0, result.is_err());
                assert_eq!(frame.is_damaged(), result.is_err());
                incomplete += usize::from(result.is_err());
            }
            decoder.decode(packets[0], None).unwrap();
            assert!(!decoder.next_frame().unwrap().is_damaged());
        }
        assert!(incomplete > 10, "{name}: {incomplete}");
    }
}

/// Nothing in the packets of some formats tells which frames need others.
#[test]
fn key_frames_from_the_container() {
    let names = [
        "random-38.amuse.avi",
        "random-57.zerocodec.avi",
        "random-3.pdv",
        "random-18.corepng.avi",
    ];
    for name in names {
        let stream = stream(name);
        let (packets, expected) = (stream.packets(), decode_all(name).0);
        let keys: Vec<_> = expected.iter().map(Frame::is_key).collect();
        assert!(keys[0] && !keys[1], "{name}");

        // Only the first one is surely a key frame.
        let mut decoder = stream.decoder(1);
        decoder.decode(packets[0], None).unwrap();
        assert_eq!(raw(&decoder.next_frame().unwrap()), raw(&expected[0]));
        let result = decoder.decode(packets[1], None);
        assert!(matches!(result, Err(Error::Missing(_))), "{name}");
        decoder.set_key_frame(false);
        decoder.decode(packets[1], None).unwrap();
        assert_eq!(raw(&decoder.next_frame().unwrap()), raw(&expected[1]));

        decoder.reset();
        let result = decoder.decode(packets[1], None);
        assert!(matches!(result, Err(Error::Missing(_))), "{name}");
    }
}
