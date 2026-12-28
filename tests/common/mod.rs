//! What several tests need.

use video_tracer::{Codec, Decoder, Error, Frame, packets};

/// A stream in `tests/data`.
pub struct Stream {
    pub name: &'static str,
    pub codec: Codec,
    pub data: &'static [u8],
    /// The CRC-32 of each frame, as FFmpeg decodes it.
    #[allow(dead_code)]
    pub checksums: &'static str,
}

macro_rules! streams {
    ($($codec:ident $name:literal)*) => {
        &[$(Stream {
            name: $name,
            codec: Codec::$codec,
            data: include_bytes!(concat!("../data/", $name)),
            checksums: include_str!(concat!("../data/", $name, ".crc32")),
        }),*]
    };
}

pub const STREAMS: &[Stream] = streams! {
    Mpeg2 "frames.m2v"
    Mpeg2 "interlaced.m2v"
    Mpeg2 "422.m2v"
    Mpeg2 "mpeg1.m1v"
    // Fields, dual prime prediction and everything else that encoders rarely
    // use.
    Mpeg2 "random-0.m2v"
    Mpeg2 "random-1.m2v"
    Mpeg2 "random-2.m2v"
    Mpeg2 "random-3.m2v"
    Mpeg2 "random-4.m2v"
    Mpeg2 "random-5.m2v"
    Mpeg2 "random-6.m2v"
    Mpeg2 "random-7.m2v"
    Mpeg4 "frames.m4v"
    Mpeg4 "interlaced.m4v"
    Mpeg4 "parts.m4v"
    Mpeg4 "gmc.m4v"
    Mpeg4 "random-0.m4v"
    Mpeg4 "random-1.m4v"
    Mpeg4 "random-2.m4v"
    Mpeg4 "random-3.m4v"
    Mpeg4 "random-4.m4v"
    Mpeg4 "random-5.m4v"
    Mpeg4 "random-6.m4v"
    Mpeg4 "random-7.m4v"
    ProRes "422.prores"
    ProRes "interlaced.prores"
    ProRes "4444.prores"
    ProRes "random-0.422.prores"
    ProRes "random-1.422.prores"
    ProRes "random-2.422.prores"
    ProRes "random-0.4444.prores"
    ProRes "random-1.4444.prores"
    ProRes "random-2.4444.prores"
    Vc1 "random-0.vc1"
    Vc1 "random-1.vc1"
    Vc1 "random-2.vc1"
    Vc1 "random-4.vc1"
    Vc1 "random-8.vc1"
    Vc1 "random-12.vc1"
    Vc1 "random-13.vc1"
    Vc1 "random-15.vc1"
    Vc1 "random-0.rcv"
    Vc1 "random-1.rcv"
    Vc1 "random-2.rcv"
    Vc1 "random-3.rcv"
    Vc1 "random-4.rcv"
    Vc1 "random-5.rcv"
};

/// Decodes packets as an application does. Returns the frames and the errors.
#[allow(dead_code)]
pub fn decode<'a>(
    stream: &Stream,
    packets: impl IntoIterator<Item = &'a [u8]>,
    threads: usize,
) -> (Vec<Frame>, Vec<Error>) {
    let mut decoder = stream.decoder(threads);
    let mut frames = Vec::new();
    let mut errors = Vec::new();
    for (number, packet) in packets.into_iter().enumerate() {
        errors.extend(decoder.decode(packet, Some(number as i64)).err());
        frames.extend(std::iter::from_fn(|| decoder.next_frame()));
    }
    decoder.flush();
    frames.extend(std::iter::from_fn(|| decoder.next_frame()));
    (frames, errors)
}

impl Stream {
    pub fn packets(&self) -> Vec<&'static [u8]> {
        self.split(self.data)
    }

    /// WMV3 has no raw streams, so it is in a simple container: a header of 36 bytes, and
    /// 8 bytes before each frame.
    fn is_rcv(&self) -> bool {
        self.name.ends_with(".rcv")
    }

    /// The packets of this stream or of a damaged version.
    pub fn split<'a>(&self, data: &'a [u8]) -> Vec<&'a [u8]> {
        if !self.is_rcv() {
            return packets(self.codec, data).collect();
        }
        let mut packets = Vec::new();
        let mut rest = data.get(36..).unwrap_or_default();
        while let Some((header, frames)) = rest.split_at_checked(8) {
            let size = u32::from_le_bytes([header[0], header[1], header[2], 0]);
            let (frame, others) = frames.split_at(frames.len().min(size as usize));
            packets.push(frame);
            rest = others;
        }
        packets
    }

    /// A decoder that knows what the container tells.
    pub fn decoder(&self, threads: usize) -> Decoder {
        let mut decoder = Decoder::with_threads(self.codec, threads);
        if self.is_rcv() {
            let number = |at: usize| u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap());
            decoder.set_size(number(16) as usize, number(12) as usize);
            decoder.configure(&self.data[8..12]).unwrap();
        }
        decoder
    }
}
