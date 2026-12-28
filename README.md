# video-tracer

A decoder for many older and professional video formats in safe Rust, with no
dependencies. All formats share one interface, so that a player needs only one piece of
code for them. There are no encoders.

## What works

| Format | Covers | Not supported |
|---|---|---|
| MPEG-2 and MPEG-1 | 4:2:0, 4:2:2 and 4:4:4, interlaced frames and fields, dual prime prediction | Scalable video, D pictures |
| MPEG-4 Part 2 (DivX, Xvid) | Simple and Advanced Simple profile: B frames, quarter samples, global motion compensation, interlaced frames, data partitioning, packed frames in AVI | Other profiles: shapes, static sprites, scalable video, more than 8 bits |
| VC-1 and WMV3 (Windows Media Video 9) | Simple, Main and Advanced profile, interlaced frames and fields, slices, changes of brightness, overlapped transform | WMV1 and WMV2, which are other formats, Windows Media Image, X8 intra pictures, pictures that change their size |
| ProRes | From Proxy to 4444 XQ, 10 and 12 bits, transparency, interlaced video | ProRes RAW, which is another format |
| Motion JPEG | Baseline and progressive JPEG with 8 bits, every common arrangement of colors, two fields in a packet | Lossless and hierarchical JPEG, arithmetic coding, 12 bits, JPEG-LS |
| DNxHD and DNxHR (VC-3) | All kinds from the standard, 8, 10 and 12 bits, 4:2:2 and 4:4:4, RGB, interlaced video | 4:4:4 with 8 bits; transparency is ignored |
| DV | DV, DVCAM, DVCPRO, DVCPRO50 and DVCPRO HD | Sound, which is ignored |
| FFV1 | Versions 0, 1 and 3, both ways to store numbers, 8 to 16 bits, gray, YCbCr and RGB, transparency | Versions 2 and 4, which were never finished or are still new, less than 8 bits |

What is not supported is reported as `Error::Unsupported`.

Damaged data gives an error for the packet concerned, and decoding goes on with the next
one. Macroblocks that are lost are filled in from another frame. The frame counts them, and
frames that were predicted from damaged ones say so too.

More formats can be added next to these. Each has a module of its own and implements the
`Format` trait in `src/decoder.rs`.

## Use

This library does not read containers such as MKV, MP4 or AVI. When another one does, give
the decoder what it finds:

```rust
use video_tracer::{Codec, Decoder};

// The four characters in MP4, MOV and AVI. For MKV there is `Codec::from_matroska`.
let codec = Codec::from_fourcc(fourcc).ok_or("another format")?;
let mut decoder = Decoder::with_threads(codec, 4);
decoder.set_fourcc(fourcc);
decoder.set_size(width, height);
// The headers that the container has apart from the packets, if there are any.
decoder.configure(&config)?;

// Then each packet in the order of the file, with its time.
if let Err(error) = decoder.decode(&packet, Some(time)) {
    eprintln!("{error}");
}
while let Some(frame) = decoder.next_frame() {
    // Rows of 8-bit samples. If there are more bits, `rows_16` has them.
    for row in frame.rows(0).into_iter().flatten() {
        // ...
    }
}

// At the end, before the last frames:
decoder.flush();
```

Frames come out in the order in which they are shown. After a jump to another place in the
file, call `Decoder::reset` and go on with a key frame.

`packets` splits raw streams (`.m2v`, `.m4v`, `.vc1`, `.dv` and others) into packets. From the
command line, to a raw file with the planes of each frame:

```sh
cargo run --release --example decode -- --threads 4 clip.m2v clip.yuv
```

## Tests

`cargo test` needs nothing but Rust. The streams in `tests/data` come from synthetic
pictures or random numbers, and the checksums are those of FFmpeg's decoder.

Larger tests run on request and need FFmpeg:

```sh
cargo test ffmpeg -- --ignored
```

They write streams with random contents, which reach what encoders hardly ever use, and
compare every sample of every frame. `VIDEO_TRACER_ROUNDS` and `VIDEO_TRACER_SEED` choose
how many and which ones. For FFV1, FFmpeg encodes random pictures instead, which have to
come back exactly.

FFmpeg up to version 8.0 has wrong tables for one kind of DNxHR, HQX. A newer one can be
compared with `VIDEO_TRACER_NEW_FFMPEG=1`.

`tests/fuzz.rs` decodes damaged streams with overflow checks on, and fails if any of them
causes a panic:

```sh
cargo test --profile fuzz --test fuzz -- --ignored
```

### What is not verified

VC-1 has only been compared on random streams, because there is no free encoder for it and
the official conformance streams have not been tried. In a few places FFmpeg does
not follow the standard or lacks something, or there was no other decoder to compare with.
These parts of VC-1 have been written with care, but not checked:

- the direct mode of B pictures between frames and fields, which is only approximate
- the range mapping of the Advanced profile, and P pictures with range reduction
- skipped frames
- another quantizer at all four edges of a picture at once (`DQUANT` 2)

The other formats have been compared on random streams and on some that FFmpeg encoded, but
hardly on files from cameras or other programs. A few things have no counterpart in
FFmpeg or differ there, and so they only follow the standards:

- DNxHD with red, green and blue
- which frames of DV and DNxHD are interlaced, and which field comes first
- tapes of DV with lost parts: these keep what the last frame had there

## Origin

The code was written for this project. The standards were not at hand for all of it, so
FFmpeg's source code served as a guide to how the formats behave, and for VC-1 also the
decoder in Intel's Media SDK. No code was copied. The constant tables, such as the codes
of VC-1, have the values that the standards define, but many of these values were taken
from the tables in FFmpeg. This is also true of DNxHD. The tables of Motion JPEG are in
ITU-T T.81, and were taken from libjpeg-turbo. Those of DV agree with ITU-R BT.1618 and
BT.1620.

## License

Either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at
your option.
