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
};

/// Decodes packets as an application does. Returns the frames and the errors.
pub fn decode<'a>(
    codec: Codec,
    packets: impl IntoIterator<Item = &'a [u8]>,
    threads: usize,
) -> (Vec<Frame>, Vec<Error>) {
    let mut decoder = Decoder::with_threads(codec, threads);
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
        packets(self.codec, self.data).collect()
    }
}
