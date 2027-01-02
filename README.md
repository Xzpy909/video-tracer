# video-tracer

A decoder for many older and professional video formats in safe Rust, with no
dependencies. All formats share one interface, so that a player needs only one piece of
code for them. There are no encoders.

## What works

| Format | Covers | Not supported |
|---|---|---|
| MPEG-2 and MPEG-1 | 4:2:0, 4:2:2 and 4:4:4, interlaced frames and fields, dual prime prediction | Scalable video, D pictures |
| AVS1 (Chinese television) | Jizhun profile with 4:2:0: I, P and B pictures of whole frames, slices, deblocking, streams from before the standard was final | Separate fields, changes of brightness, 4:2:2, the Guangdian profile (AVS+) |
| AVS2 (Chinese television, 4K) | Main and Main 10 profile with 4:2:0: I, P, F and B pictures, all shapes of blocks and transforms, skip modes, deblocking, sample adaptive offsets, adaptive loop filter, 8 and 10 bits | Separate fields, background pictures, matrices for the quantizer, more than 10 bits |
| AVS3 (Chinese television, 8K) | Baseline profiles with 8 and 10 bits and 4:2:0: I, P and B pictures, all ways to split blocks, separate blocks for luma and chroma, affine motion, history of vectors, chroma from luma, samples without compression, matrices for the quantizer, patches, all three filters | The High profiles, separate fields, library pictures, more than 10 bits |
| EVC (MPEG-5 Part 1) | Baseline and Main profiles with 8 to 10 bits, 4:2:0 and gray: I, P and B pictures, all tools of the Main profile with tiles, adaptive filters and a changed range of samples | Pictures with several slices, long-term references, the 4:4:4 profiles |
| LCEVC (MPEG-5 Part 2) | Details for the video of another decoder, see [below](#details-from-lcevc): all chroma formats, 8 to 14 bits, one or two steps to a larger size, both sizes of blocks, tiles, sharpening | Noise, which the format leaves to decoders |
| MPEG-4 Part 2 (DivX, Xvid) | Simple and Advanced Simple profile: B frames, quarter samples, global motion compensation, interlaced frames, data partitioning, packed frames in AVI; Simple Studio profile with 10 bits, 4:2:2, 4:4:4 and RGB | Other profiles: shapes, static sprites, scalable video; predicted pictures and 12 bits in the studio profiles |
| Microsoft MPEG-4 (v1 to v3, DivX 3) | All three versions | |
| WMV1 and WMV2 (Windows Media Video 7 and 8) | All that FFmpeg can decode, with both kinds of I pictures in WMV2 | |
| H.261 | Everything but still images | Still images, which are sent as four small pictures |
| H.263 | The first version, and most of what later ones added: vectors of any size, overlapped blocks, predicted intra blocks, deblocking, slices, other codes and quantisers, B pictures, any size | Arithmetic coding, other reference pictures, layers, resampling, slices in any order; the second picture of PB frames is left out |
| Intel H.263 (`I263`) | Overlapped blocks, long vectors, deblocking, any size | Arithmetic coding; the second picture of PB frames is left out |
| Sorenson Spark (FLV1, old Flash videos) | Both versions, any size, pictures that no other one is predicted from | The deblocking that a player may do before it shows a picture |
| VC-1 and WMV3 (Windows Media Video 9) | Simple, Main and Advanced profile, interlaced frames and fields, slices, changes of brightness, overlapped transform, both kinds of I pictures, Windows Media Image | Pictures that change their size, the old interlaced mode |
| ProRes | From Proxy to 4444 XQ, 10 and 12 bits, transparency, interlaced video | |
| ProRes RAW | Both kinds (`aprn` and `aprh`), with the [samples of the sensor](#samples-of-a-sensor) | Other patterns than red first, which FFmpeg does not know either |
| Motion JPEG | Baseline and progressive JPEG with 8 or 12 bits, lossless JPEG with 2 to 16 bits, arithmetic coding, every common arrangement of colors, transparency, CMYK (turned into RGB), two fields in a packet | Hierarchical JPEG, lossless JPEG with arithmetic coding, two components |
| Motion JPEG B, SP5X, AMV, Sigmatel Motion Video, MxPEG | Everything that FFmpeg knows of them | The sound in MxPEG |
| ASUS V1 and V2, ATI VCR1, Auravision Aura 1 and 2, Brooktree ProSumer, Cirrus Logic AccuPak, Creative YUV, Miro VideoXL, Winnov WNV1 | Everything that is known of them | |
| CPiA | 4:2:0 | 4:2:2, smaller pictures |
| Infinity IMM4 (video surveillance) | Key frames, and others with two kinds of blocks | The other kinds of blocks, which no known file has |
| Mimic | Everything that is known of it | |
| NuppelVideo | RTJPEG, LZO and plain pictures, with and without a second header | |
| Autodesk RLE, ARBC, ClearVideo, Deluxe Paint ANM, Escape 124 and 130, IBM UltiMotion, KMVC, LEAD MCMP, MidiVid VQ, 3.0 and Archive, Motion Pixels, QPEG, RivaTuner Video, ViewQuest VQC | Everything that is known of them | |
| FM, LEAD, Mandsoft, MatchWare, RemotelyAnywhere and Rsupport Screen Capture, Go2Meeting, Mirillis FIC, Screen Recorder Gold, ScreenPressor, Screenpresso, TDSC, VMware, WinCAM | Everything that is known of them | |
| JPEG-LS | 2 to 16 bits, gray, RGB and palettes, lossless and nearly lossless, every order of the colors | Two or four components, color planes with less samples |
| JPEG 2000 and HTJ2K | 1 to 16 bits, gray, RGB, YCbCr, XYZ and palettes, transparency, tiles, lossless and lossy, every order of the packets, files `.jp2` too | More than four components, and four of which only the last two are smaller |
| JPEG XS | 8 to 16 bits, gray, RGB and YCbCr with all chroma formats, transparency, lossless and lossy, all profiles for these, [samples of a sensor](#samples-of-a-sensor), files `.jxs` too | More than four components |
| Dirac and VC-2 | Both ways to store the coefficients, slices of both kinds, all seven filters, prediction from other pictures with overlapping blocks, weights and movement of the whole picture, 8, 10 and 12 bits, 4:2:0, 4:2:2 and 4:4:4, fields | Different filters or depths for rows and columns (version 3 of VC-2), prediction with more than 8 bits, blocks of more than 32 samples |
| DNxHD and DNxHR (VC-3) | All kinds from the 2016 edition of the standard, 8, 10 and 12 bits, 4:2:2 and 4:4:4, RGB, interlaced video | 4:2:0; kinds 1300 and 1301, and version 4 of the header, for transparency in the older kinds, which came later; 4:4:4 that switches between RGB and YCbCr within a frame, as both real files with 4:4:4 that were found do; 4:4:4 with 8 bits; transparency is ignored |
| DV | DV, DVCAM, DVCPRO, DVCPRO50 and DVCPRO HD | Sound, which is ignored |
| FFV1 | Versions 0 to 3, both ways to store numbers, 8 to 16 bits, gray, YCbCr and RGB, transparency | Version 4, which is still new, less than 8 bits |
| HuffYUV and FFVHUFF | All versions, also with codes for each frame, 8 to 16 bits, gray, YCbCr and RGB, transparency, interlaced video | |
| HuffYUV MT (HYMT) | The same as HuffYUV, and pictures that are divided into slices | Codes for each frame together with slices |
| Snow | Everything that FFmpeg knows of it | Files from the first years, whose headers were different and which FFmpeg cannot decode either |
| Uncompressed video | About a hundred layouts with 8 to 16 bits: bitmaps, `YUY2`, `UYVY`, `NV12`, `I420`, `P010`, `v210`, `v210x`, `r210`, `R10k`, `v308`, `v408`, `v410`, `Y41P`, `yuv4`, `012v` and many more, Avid 1:1 and Meridien, Matrox M101, Forward Uncompressed, Pinnacle TARGA CineWave | Floating point numbers, samples as a sensor sees them (Bayer) |
| Avid DNxUncompressed | 4:2:2 and RGB with 8, 10 and 12 bits | Floating point numbers |
| PNG | Everything in the standard for still images: 1 to 16 bits, palettes, gray, RGB, transparency, interlaced images; also the color difference of MNG; CorePNG (`PNG1`), whose frames can be the difference from the last one | Animated PNG; differences of CorePNG with fewer than 8 bits |
| TIFF | Strips with 1 to 16 bits, gray, palettes, RGB, CMYK (turned into RGB), YCbCr, transparency, color planes, PackBits, LZW, Deflate | Tiles, fax, JPEG, LZMA, more than 16 bits, floating point numbers, samples as a sensor sees them (Bayer) |
| Truevision Targa | All kinds with 8 to 32 bits | |
| BMP | 1 to 32 bits, runs, OS/2 | Unusual places of the colors, JPEG and PNG inside |
| DPX | 8 to 16 bits, gray, RGB, transparency, YCbCr with 8 bits | Runs, YCbCr with more bits, floating point numbers |
| Ut Video | All 18 variants that FFmpeg knows: 8 and 10 bits, YCbCr and RGB, transparency, interlaced video, and the fast ones whose names start with UM | Gradient and median prediction with 10 bits |
| MagicYUV | Version 7 of its frames, the only one that FFmpeg knows, in 17 variants: 8 to 14 bits, gray, YCbCr and RGB, transparency, interlaced video | Other versions of its frames |
| Lagarith | RGB, 4:2:2 and 4:2:0, transparency, packets without data for frames that do not change | Frames without compression or with a reduced size, RGB from before version 1.1 |
| Canopus Lossless | YUY2, RGB and RGBA | Another variant of YUY2 with blocks, which FFmpeg cannot decode either |
| LCL | Both formats, MSZH and ZLIB, with all six kinds of samples | |
| LOCO | RGB, RGBA, 4:2:2 and 4:2:0, also with loss | Sizes that do not fit the chroma |
| ZeroCodec | Everything that is known of it | Odd widths |
| VBLE | Version 1, the only one that is known | |
| YLC | Everything that is known of it | |
| APV (Advanced Professional Video) | 4:2:2, 4:4:4 and gray, 10 to 16 bits, transparency | Other pictures in the same packet, such as previews; metadata |
| CineForm HD | 4:2:2 with 10 bits, RGB with 12 bits, transparency, interlaced video, pairs of frames that share a packet, [samples of a sensor](#samples-of-a-sensor) (RAW) | VC-5, which is another format |
| Canopus HQ and HQA | All 21 sizes that HQ can have, and HQA with transparency, interlaced video too | |
| Canopus HQX | 4:2:2 and 4:4:4 with 12 bits, transparency, interlaced video | |
| Hap, Hap Alpha, Hap Q, Hap Q Alpha and Hap Alpha-Only | Everything, also data in several parts | Hap R and Hap HDR |
| DXV (Resolume) | Versions 1 to 3, in normal and high quality, with and without transparency | |
| NotchLC | LZF, LZ4 and data that is not packed, 12 bits, transparency | |
| NewTek SpeedHQ | All variants: 4:2:0, 4:2:2 and 4:4:4, both kinds of transparency, interlaced video | |
| vMix Video | Progressive video | Interlaced video, which FFmpeg cannot decode either |
| Media 100 | Everything that is known of it | |
| Apple Intermediate Codec | Everything that is known of it, interlaced video too | |
| Apple Pixlet | Everything that is known of it. It gives 16 bits with the full range | |
| Theora | Version 3.2, which nearly all files have, with 4:2:0, 4:2:2 and 4:4:4 | Older test versions |
| VP3 | VP3.1 (`VP31`), which Theora was made out of | VP3.0 (`VP30`), which FFmpeg cannot decode either |
| VP4 | Everything that FFmpeg knows (`VP40`) | Versions of the format other than 3, which no file is known to have |
| VP5 | Everything that is known of it, interlaced video too | |
| VP6 | VP6.0 to VP6.2 from AVI, NSV and Flash files and from games, both ways to store coefficients, transparency in Flash videos, interlaced video | |
| VP7 | Both profiles, pictures that get lighter or darker, the golden picture, both filters | Macroblocks with special features, which FFmpeg ignores; pictures that are shown larger than they are |
| Microsoft Video 1 and Microsoft RLE | Palettes, 15 bits, and for RLE also 24 bits | RLE with 1, 16 or 32 bits |
| FLIC (FLI, FLC and FLX) | 1, 8, 15, 16 and 24 bits, from its own files, two games, AVI and MOV files | Small pictures for previews |
| id RoQ | Everything that FFmpeg knows of it | Pictures that are stored as JPEG |
| id CIN | Everything that is known of it | |
| CMV, TGV, TGQ, TQI and MAD (Electronic Arts) | Everything that FFmpeg knows of them | |
| Interplay MVE | Everything that FFmpeg knows of it | |
| Interplay C93 | Everything that FFmpeg knows of it | |
| LucasArts SMUSH | Files `ANIM` and `SANM` | |
| 4X Movie | Everything that FFmpeg knows of it | |
| Westwood VQA | Versions 1 to 3 | |
| Xan (Wing Commander III and IV) | Everything that FFmpeg knows of both | |
| Sierra VMD | Everything that FFmpeg knows of it | Files that have Indeo 3 inside, which is a format of its own |
| HNM 4 and 4A | Everything that FFmpeg knows of them | Other versions |
| Flash Screen Video 1 and 2 | Everything that FFmpeg knows of them | In version 2, palettes of its own, a second picture, and data that continues any other block |
| CamStudio | 16, 24 and 32 bits, both kinds of compression | |
| TSCC (TechSmith Screen Capture Codec) | 8, 16, 24 and 32 bits | |
| TSCC2 (TechSmith Screen Codec 2) | Everything that is known of it | |
| MSS1 and MSS2 (Windows Media Video 7 and 9 Screen) | Everything that FFmpeg knows of them, with parts that are WMV3 | |
| MSA1 (ATC Screen) and MTS2 (Expression Encoder Screen) | Everything that is known of them | |
| ZMBV (Zip Motion Blocks Video, from DOSBox) | 8, 15, 16, 24 and 32 bits, packed or not | 1, 2 and 4 bits, which no file is known to have |
| Fraps | Versions 0 to 5 | |
| THP (GameCube, Wii) | Everything that FFmpeg knows | |
| PlayStation MDEC, PlayStation 2 IPU | Everything that FFmpeg knows: versions 1, 2 and 3 of `.str` data, both codes of IPU | The other kinds of data that single games have in `.str` files |
| MobiClip (Nintendo DS, 3DS) | Everything that FFmpeg knows: prediction from 5 pictures and from the sides, both sets of codes | |
| Digital Pictures SGA (Sega CD) | Everything that FFmpeg knows: eight kinds of data, maps of tiles | |
| Amuse Graphics Movie | All that FFmpeg knows of `AGM0` to `AGM7` | Packed data in `AGM0` and `AGM1`, which FFmpeg cannot decode either |
| Playdate PDV | Everything that FFmpeg knows of it | |
| MM, AVS, VB, VID, BFI, JV, DFA, CIN (Delphine), BMV, DXA, GDV, PAF, YOP, RL2, IMX and SEQ, each in a few games | Everything that FFmpeg knows | |
| Argonaut Games (BRP) | Everything that FFmpeg knows, with a palette and with 24 bits | One step of pictures with a palette that FFmpeg does not know either |
| IFF ANIM, ILBM, PBM, ACBM, DEEP, RGB8 and RGBN (Amiga) | Everything that FFmpeg knows: the kinds of differences 3, 5, 7, 8, J, d, e and l, "hold and modify", masks | Interlaced differences of the kinds d and e |
| CDXL, TMV, CD Graphics, CDToons, Kega Game Video, SGI RLE, SGI Motion Video Compressor 1 and 2 | Everything that FFmpeg knows | |
| Dxtory | Everything that FFmpeg knows | Sizes that do not fit the chroma |
| Bink 1 | Everything that FFmpeg knows: versions b, f, g, h, i and k, transparency | Sound, Bink 2, and version b with transparency |
| Smacker | Everything that FFmpeg knows of versions 2 and 4 | Sound, and rows that a player doubles |
| TrueMotion 1, 2 and 2 Real Time | Everything that FFmpeg knows of them, with 16 and 24 bits in version 1 | Small pictures inside a larger one in version 1 |
| QuickTime Animation (RLE), Graphics (SMC), Apple Video (RPZA) and Planar RGB (8BPS) | All numbers of colors, with palettes or shades of gray, transparency | |
| QuickDraw in QuickTime | PICT of version 2 with one packed image in each frame: 4 to 256 colors, 15, 24 and 32 bits | Version 1, anything that is drawn and not an image |
| RealVideo 1 and 2 | Both versions, with B frames and pictures of several sizes in version 2 | Two pictures in one in version 1, which FFmpeg cannot decode either; prediction from a picture of another size |
| RealVideo 3 and 4 | Everything that is known of them: B frames, several sizes, a size that changes within the video | Prediction from a picture of another size |
| RealVideo 6 | Everything that is known of it: B frames, a size that changes before an I frame | Prediction from a picture of another size |
| Sorenson Video 1 | Everything that is known of it. It has one Cb and Cr sample for 4x4 pixels | |
| Sorenson Video 3 | Everything that is known of it: B frames, vectors in thirds of a sample, files with a watermark | Encrypted files |
| Indeo 2 and 3 | Everything that is known of them | Indeo 3 with 8 bits or vectors in half samples, which no file is known to have |
| Indeo 4 and 5 | Key frames, P and B frames, tiles, and luma in four bands | Cosine transforms and bands for Cb and Cr, which no file is known to have, and videos with a password. Transparent parts are shown like the others |
| Cinepak | Color, gray and palettes, partial frames, and the variant in games for the Sega Saturn | |

What is not supported is reported as `Error::Unsupported`.

Damaged data gives an error for the packet concerned, and decoding goes on with the next
one. Macroblocks that are lost are filled in from another frame. The frame counts them, and
frames that were predicted from damaged ones say so too.

More formats can be added next to these. Each has a module of its own and implements the
`Format` trait in `src/decoder.rs`.

## Use

It needs Rust 1.88 or newer. In `Cargo.toml`:

```toml
[dependencies]
video-tracer = { git = "https://github.com/Xzpy909/video-tracer", tag = "v2.0.0" }
```

[CHANGELOG.md](CHANGELOG.md) tells what is new in each version.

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

Frames come out in the order in which they are shown. For AVI files, and for tracks with
`V_MS/VFW/FOURCC` in MKV files, call `Decoder::set_decoding_times`, because the times there are
in the order of the packets. After a jump to another place in the file, call `Decoder::reset`
and go on with a key frame. ZeroCodec, Amuse Graphics Movie, Playdate PDV and CorePNG also need
`Decoder::set_key_frame` before each packet, because only the container knows their key frames.

`packets` splits raw streams (`.m2v`, `.m4v`, `.vc1`, `.dv` and others) into packets. From the
command line, to a raw file with the planes of each frame:

```sh
cargo run --release --example decode -- --threads 4 clip.m2v clip.yuv
```

### Details from LCEVC

LCEVC makes the video of another format larger and better. That format is mostly H.264 or HEVC,
which this library does not decode, so `Enhancer` takes the frames of any decoder:

```rust
use video_tracer::{ChromaFormat, Enhancer, Frame};

let mut enhancer = Enhancer::new();

// Then each frame in the order in which they are shown, with its data. This is a unit of
// LCEVC, or the content of user data (SEI with type 4) that starts with b4 00 50 00.
let base = Frame::from_planes((960, 540), ChromaFormat::Yuv420, &[y, cb, cr], Some(time))?;
let frame = enhancer.enhance(&base, &data)?;
```

`Frame::from_planes_16` is for more than 8 bits.

### Samples of a sensor

A camera can store what its sensor sees, where each sample is only red, green or blue. Frames keep
it like that: a single plane, as in gray video, and no colors are computed.

```rust
if let Some(pattern) = frame.sensor() {
    let rows = frame.rows_16(0).into_iter().flatten().enumerate();
    for (y, row) in rows {
        for (x, sample) in row.iter().enumerate() {
            // Red, green or blue.
            let color = pattern.color_at(x, y);
        }
    }
}
```

ProRes RAW gives 16 bits that are proportional to the light, because its files say how to undo the
curve of the camera. CineForm RAW and JPEG XS give the values as they were stored, and a camera may
have used a curve for these. White balance and the other notes of a camera are not read.

## Tests

`cargo test` needs nothing but Rust. The streams in `tests/data` come from synthetic
pictures or random numbers, and the checksums are those of FFmpeg's decoder.

Larger tests run on request and need FFmpeg:

```sh
cargo test ffmpeg -- --ignored
```

They write streams with random contents, which reach what encoders hardly ever use, and
compare every sample of every frame. `VIDEO_TRACER_ROUNDS` and `VIDEO_TRACER_SEED` choose
how many and which ones. For FFV1 and some of HuffYUV, FFmpeg encodes random pictures
instead, which have to come back exactly. The same is true of some of Ut Video and MagicYUV.
It also encodes videos in every Microsoft format that it can write.

APV needs FFmpeg 8.0 or newer. FFmpeg up to version 8.0 has wrong tables for one kind of
DNxHR, HQX. A newer one can be compared with `VIDEO_TRACER_NEW_FFMPEG=1`. This also compares
interlaced VP6, which FFmpeg 6.1 does not decode.

`tests/fuzz.rs` decodes damaged streams with overflow checks on, and fails if any of them
causes a panic:

```sh
cargo test --profile fuzz --test fuzz -- --ignored
```

### Real files

All formats were also compared with FFmpeg 6.1 on files from two public collections, those of
MPlayer and of FFmpeg's own tests. There were about 1,400 files from cameras, discs,
television, phones and many programs, some of them more than once, with up to 300 packets
from each. About 1,220 are the same in every sample of every frame. Most of the others are
damaged, start in the middle of a video or have something that is not supported. The files
are not in this repository.

For VC-1 and WMV3, 70 files are the same, and some of them are official conformance streams.
Windows Media Image, which moves and mixes pictures for slide shows, is the same on five real
files with up to 1,500 frames each, and on 9,000 random ones. The random ones leave out where
FFmpeg goes wrong: at the right edge it can show samples that are not part of the picture, it
can take a row of one plane for a row of the next, and it leaves out a column or row of chroma
if the size is odd. Neither shows interlaced ones that consist of fields.

Where the results differ on intact files, FFmpeg does something else:

- MPEG-2 with vectors that lead out of the picture: FFmpeg leaves such a block out, and here
  the edge goes on
- MPEG-1 with vectors in whole samples: FFmpeg halves them where B pictures skip macroblocks
- MPEG-1, MPEG-2 and others with coefficients that are too large: what FFmpeg shows depends on
  the processor
- MPEG-4 with coefficients that are 0 although the standard forbids it: FFmpeg changes them
- WMV3 with packets that end exactly at the last bit: FFmpeg loses the last macroblock
- H.263 with overlapped blocks: FFmpeg predicts some of them from the wrong vectors

FFV1 has its own set of test files, 384 in all, and 72 of them are of version 2. All of these
are the same. In rare files of version 2 that were made with two passes, FFmpeg takes the
checksum of the header for a part of it, and then shows something else than what it encoded.
This happened in one of 300 random videos, but in none of the test files.

Cinepak, Theora and Ut Video were tried on 135 more files from the same collections, some
of them more than once, and 126 of them are the same. In eight damaged Cinepak files all
frames are the same too, but this decoder also reports an error. The last one has a test
version of Theora.

Theora was also compared with libtheora, the reference decoder, on 4,300 random videos, and
every sample is the same. FFmpeg differs from both in rare cases:

- coefficients that are too large for 16 bits, where what FFmpeg shows depends on the processor
- blocks whose only token after the first coefficient stands for zeros up to the end

FFmpeg also refuses videos with a width of less than 18 pixels.

VP3 and VP6 were compared with FFmpeg 8.1 on 95 files from these collections, some of them more
than once: 20 with VP3 and 75 with VP6, of which 6 have transparency and 3 are interlaced. All
are the same except the only one with VP3.0, which is not supported. FFmpeg does not show it
properly either. FFmpeg has no encoder for these formats, so there were also about 3,000 random
videos for VP3 and 5,000 for VP6, and all of these are the same. What FFmpeg shows depends on
the processor here too if coefficients are too large for 16 bits.

VP4 was compared with FFmpeg 8.0 on the only file that was found, with 364 frames, and on 8,000
random videos. All are the same.

VP5 was compared with FFmpeg 8.0 on eight files, with up to 700 packets from each. Seven are the
same, and one of them is interlaced. The other one is damaged, and both report the same 31
packets, but they fill the gaps in another way. About 4,000 random videos are the same too.

FLIC was compared with FFmpeg 6.1 on 20 files with about 1,900 frames, RoQ on four files with
1,110 frames, and id CIN on two files with 130 frames. All are the same. None of these files has
more than 8 bits per pixel, so this was only compared on random videos, of which there were
4,000 for FLIC and 3,000 for each of the others.

The formats of Electronic Arts were compared with FFmpeg 6.1 on 16 files with about 4,600
frames: six files with TGV, five with MAD, two each with TGQ and TQI, and one with CMV. All are
the same, except for the last frame of files that end too early. So are 1,500 random videos for
each of the five.

Interplay C93, Westwood VQA, Xan, Sierra VMD and HNM 4 were compared with FFmpeg 8.0.1 on 56
files with VQA, 21 with VMD, nine with Xan, five with HNM 4 and four with C93, which have about
22,800 frames. All are the same, except for frames that are damaged, and for six files with
VQA: FFmpeg reads one byte too many of some packed data, so it does not show some frames. With
this corrected, these files are the same too. So are 3,000 random videos for each of the six
formats.

LucasArts SMUSH was compared on 58 files, which have about 16,600 frames. 53 of these files are
the same. FFmpeg mixes up the rows of pictures that are smaller than the whole one, in two
files. In two others with a height that is no multiple of 8, it does not show some frames,
because it takes blocks at the bottom for wrong ones, and in the last one it leaves out pictures
with objects that go past the right edge. With these three mistakes corrected, all frames are
the same. 10,000 random videos without these cases are the same too.

Interplay MVE was compared on nine files with about 5,300 frames, and 4X Movie on eleven with
about 5,900. All are the same, and so are 3,000 random videos for each of the two.

ZMBV was compared with FFmpeg 6.1 on ten files with 15,778 frames, CamStudio on four files, of
which 5,428 frames were looked at, and Flash Screen Video 1 on one file with 79 frames. All are
the same. For version 2 there was no real file, so FFmpeg's own encoder made two with 1,700
frames. Of each format 3,000 random videos are the same too. FFmpeg has ZMBV with 24 bits only
as code that is turned off. It was turned on to compare 1,000 random videos.

TSCC was compared with FFmpeg 6.1 on four files, with up to 700 packets from each, and TSCC2 on
two files. All are the same, except for 12 samples in one file with TSCC2. They are a little
below 0, and FFmpeg makes 255 or so out of them instead of 0. About 2,500 random videos for each
of the two that leave out this case are the same too.

MSS1 was compared with FFmpeg 6.1 on three files, MSS2 on nine, MSA1 on one and MTS2 on two,
with about 2,500 frames in all. They are the same, except for one file with MSS2 that has parts
with a reduced contrast, as WMV3 can have it. FFmpeg filters the edges of blocks after it
restores the contrast. Here the filter comes first, because WMV3 predicts later pictures from
filtered samples with the reduced contrast. Without the filter this file is the same too. About
2,500 random videos for each of the four formats are also the same, but these leave out parts
that are WMV3.

Fraps and Dxtory were compared with FFmpeg 8.0 on seven files. Six of them have Fraps, with 95
whole frames in all, and one has Dxtory, with a single frame. All are the same, and so are 5,000
random videos for each format.

Smacker was compared with FFmpeg 6.1 on seven files with 1,170 frames. All are the same. These
are version 2, so version 4 was only compared on random videos. Of both versions there were
5,000.

Bink was compared with FFmpeg 8.0 on 18 files. Eight of them have version b, one has version f
and nine have version i. 2,199 of 2,279 frames are the same. The others are in three files with
version b, where FFmpeg forgets the columns that fill up the last block, although later blocks
are copied from there. With that corrected in FFmpeg, these frames are the same too. The last
packets of two files were cut off. About 5,000 random videos are the same. They leave out sizes
where FFmpeg forgets columns or rows, which also happens in version k.

TrueMotion 1 was compared with FFmpeg 8.0 on eight files and TrueMotion 2 on five files. Of
7,075 frames, 26 are different. All of these are in one file with TrueMotion 1 and 24 bits,
which has packets that only say that nothing changes. FFmpeg then loses the picture, and this
decoder keeps it. TrueMotion 2 Real Time was compared with FFmpeg 6.1 on three files with one
frame each, which are the same. So are 5,000 random videos for TrueMotion 1, and 2,500 for each
of the other two.

H.261 was compared with FFmpeg 6.1 on six files with about 2,500 pictures. All are the same,
except the last one of files that were cut off. In a seventh file, some pictures are spread over
several packets. Neither decodes those, but FFmpeg then shows random samples for what is
missing. About 8,000 random videos are the same too. They have no coefficients that are too
large for 16 bits together.

VP7 was compared with FFmpeg 6.1 on eight files, with up to 700 packets from each. All 5,325
frames are the same, and so are those of 6,000 random videos. These leave out what depends on
luck in FFmpeg: it fades a picture that it has already given away, so a program can see it
either way. What needs more than 16 bits is left out too.

FFmpeg puts rows in the wrong places if the part of a VP6 video for transparency is interlaced.
No real file has that. Color in interlaced macroblocks is smoothed two rows higher than elsewhere,
because FFmpeg does so. It could be a mistake there.

Lagarith was compared with FFmpeg 6.1 on all ten files that these collections have, and all 622
frames are the same. One of the files has empty packets for frames that do not change. The
collections have no files with MagicYUV. There were also about 3,000 random videos for MagicYUV
and 1,500 for Lagarith, and all of these are the same.

Canopus Lossless, LCL, LOCO, VBLE and YLC were compared with FFmpeg 6.1 on 50 files, with up to
60 packets from each. 41 of them have LCL, four LOCO, three Canopus Lossless, and the other two
one file each. All are the same, apart from the last packets of four files that were cut off.
About 1,500 random videos for each of them, and for both formats of LCL, are the same too. They
leave out sizes where FFmpeg does not fill the last columns, and pictures with LOCO that have an
odd width and are higher than that, where it does not straighten all rows.

CineForm was compared with FFmpeg 6.1 on six files from these collections, and all 159 frames that
were tried are the same. So are about 2,000 random videos.

CineForm RAW was compared with FFmpeg 9.1 on 1,500 random videos, and ProRes RAW on 4,000. They
are the same. FFmpeg before 9.1 decodes ProRes RAW in another way, with 12 bits and without the
curve of the camera. FFmpeg does not look at what CineForm RAW says about the pattern of the
sensor, and always puts red first. The same happens here. No real files with these two were at
hand.

Canopus HQ, HQA and HQX were compared with FFmpeg 6.1 on five files with 12 frames in all. They
are the same, except for blocks of HQA that have nothing in them. These are fully transparent
here. FFmpeg gives all their samples the value 64, but in the real file the parts next to them
are fully transparent, and it treats HQX like this too. About 2,500 random videos for each of
the three are also the same apart from this.

Hap was compared with FFmpeg 8.0 on nine files and DXV on six. They are the same, and so are
about 2,500 random videos for each of them. NotchLC was compared with FFmpeg 6.1 and with a
newer one on seven files with nine frames, and on about 1,250 random videos. Luma and colors are
the same in all files that FFmpeg can read correctly. It differs in three things. For
transparency FFmpeg takes the first two values of each 16x16 block for all of its 4x4 blocks.
Here each 4x4 block has its own two values, which gives smooth pictures. If the data is not
packed, FFmpeg looks for it 16 bytes too early. Here such a file gives the same pictures as a
packed one of the same video. And FFmpeg refuses some files without transparency, because it
reads a size that has no meaning there.

SpeedHQ was compared with FFmpeg 6.1 on ten files, with 12 frames from each of the larger ones,
and Media 100 on three files with 145 frames. They are the same, and so are about 2,500 random
videos with SpeedHQ and 2,000 with Media 100. FFmpeg says that Media 100 uses all values from 0
to 255, but in a real file black is 16, and so this crate says that it does not. No real file
with vMix Video was at hand. About 2,500 random videos are the same as with FFmpeg on a usual
x86 processor. Without the special instructions of these processors, FFmpeg swaps the rows and
columns of a table and gives other pictures.

The variants of Motion JPEG were compared with FFmpeg on real files: format B of QuickTime on
three, SP5X on three, AMV on 29, Sigmatel Motion Video on nine and MxPEG on one, with up to
3,000 frames of each. They are the same, and so are 3,000 random videos with each, except for
Sigmatel's, which only puts several pictures into a usual image. JPEG-LS is the same as in
FFmpeg on four real images and 3,000 random ones, and the same as in CharLS on 5,500 random
images. FFmpeg loses images with restart intervals after their first row, and does not know
images where the colors take turns after each sample. Here both give the same as CharLS.

The rarer kinds of JPEG were compared too. 3,000 random images each with 12 bits, without
losses and with four components are the same as in FFmpeg, and so are a real image with 12 bits
and a real video without losses with 20 frames. FFmpeg does not know arithmetic coding, so
about 7,500 images were turned into it with libjpeg-turbo, and they give the same pictures as
before. About 190 images that libjpeg-turbo stored without losses, with 2 to 16 bits, come out
as they were. FFmpeg reads the largest difference in such images with 16 bits in another way
than the standard. When it adds black to CMYK images it always rounds down, which makes white a
bit darker, and so samples can differ by 1. RGB images without losses that have 9 bits are
taken for those with 8 bits that FFmpeg writes, where two of the colors are differences.

JPEG 2000 was compared with FFmpeg 8.0.1 on about 40 real files: the conformance files of the
standard, files with the faster blocks of HTJ2K, digital cinema and videos in MXF, MOV and AVI,
about 730 frames. They are the same, except for two conformance files whose last two components
are smaller, which are not supported here. So are 70,000 random pictures, about a third of them
with HTJ2K. The random pictures leave out the cases where FFmpeg does not do what the standard
says: the order that goes by component first with small components or several tiles, the order
that goes by level first when a level is empty, and important parts that are different in each
component.

JPEG XS was compared with the crate oxideav-jpegxs 0.0.11 on 105,000 random pictures and the
one real file that was found, a test file of FFmpeg. They are all the same. So are the real
file and about 1,950 of 5,000 more random pictures with jpeg-xs 0.1.0, which comes from
SVT-JPEG-XS and does not support the others. Only five are different there, because it does not
round odd sizes up for small components, and for the last of several columns. `TRACER_JPEG_XS`
has to name a program that gets a file and writes the planes as this library has them. The
samples of a sensor were compared with oxideav-jpegxs only, on about 1,800 random pictures
among 34,000 new ones.

Dirac was compared with FFmpeg 8.0.1 on four real files, with 260 frames, and VC-2 on twelve
videos from FFmpeg's encoder, with 10 frames each and up to 12 bits. They are the same. FFmpeg
cannot read videos with fields. One from its own encoder was compared with the pictures that
went in. 36,000 random videos are the same too, but only after these mistakes in FFmpeg were
corrected for the test: the Daubechies filter rounds down in the end, and its last column is
wrong; vectors with eighths of a sample are wrong if the other direction is exactly in the
middle between two samples; in small pictures, blocks at the edge overwrite each other; the
third filter reads too far when a plane gets very small; weights are applied twice to most
samples; and a picture without coefficients gets old ones. The random test of this library
leaves these cases out. FFmpeg also makes up a coefficient when a slice of VC-2 ends early,
where the standard has zeros.

The formats of consoles were compared with FFmpeg on real files where the sample sites have
some, and all frames are the same: five THP files with 591 frames, five `.str` files of
PlayStation with 521 frames, and two MobiClip videos with 402 frames. No real files were found
for IPU and SGA, so these were only tested with random videos, at least 4,000 for each of the
five formats. In SGA, FFmpeg takes the start of the tiles for the map of palettes when the
palettes come first. This library expects the map at the end, as in all other cases, and the
random test leaves this out.

The formats that only a few games have were compared with FFmpeg on all frames of 44 real
files, 13,216 in total, and they are the same. Only the last frame of one file that was cut off
is different: FFmpeg leaves it out, and this library marks it as damaged. No real files were
found for IMX and for Argonaut Games. At least 2,000 random videos of each format are the same
too. Three mistakes in FFmpeg had to be corrected for this, and the random tests leave them
out: it takes any skip in the chunk `DDS1` of DFA for an error, which drops 46 frames of a real
file; it puts all pixels of BMV one place too far to the left if the data goes from the end to
the start; and when GDV changes to half of the columns, it leaves gaps between the rows.

The formats of home computers, karaoke discs and SGI workstations were compared with FFmpeg on
all frames of 71 real files, about 114,000 in total, most of them from CD Graphics. No real
files were found for CDToons. At least 2,000 random videos of each format are the same too.
Three mistakes in FFmpeg make a difference in real files. In animations of kind 8 with 16 bits,
it leaves out the last commands if they are in the last four bytes; it takes some differences
of kind l for a brush and then changes the wrong picture; and when Kega Game Video copies from
the end of the last picture and goes on at its start, it stops and shows the rest of an older
picture. With the first two corrected, all frames are the same; the last one changes 18 frames
of one file. The random tests leave out these and four smaller ones: CD Graphics that scroll in
both directions at once or not at all, new pixels in DEEP that go on in the next row, and new
colors in an animation with half bright ones.

The formats of old television cards and webcams were compared with FFmpeg on all frames of one
to three real files each: ASUS V1 and V2, ATI VCR1, Aura 1 and 2, ProSumer, AccuPak, Creative
YUV, VideoXL, WNV1, Mimic and NuppelVideo, about 3,500 frames in all. They are the same. No real
file with CPiA was at hand. 3,000 random videos with each of these formats are the same too.

Infinity IMM4 was compared with FFmpeg on two real files with 4,688 frames, and Intel H.263 on
two with 318 frames. They are the same. No real file with HuffYUV MT was at hand. 2,000 random
videos with each of the three are the same too. With median prediction, FFmpeg puts all slices
of HuffYUV MT at the top of the picture, so the random tests leave this out.

The studio profile of MPEG-4 is the same as in FFmpeg 8.0.1 on the only real file that was
found, which has a single frame, and on 3,000 random videos.

AVS1 was compared with FFmpeg 8.0.1 on two real streams with 1,571 frames, and on 3,000 random
ones. All frames are the same, except three at the ends, where the files are cut off. The
random streams leave out three things that FFmpeg gets wrong: it goes on with the next slice
too early if the last row of a slice has very few bits, the filters for quarters of a sample
can overflow next to very bright samples, and it stops at extra sections before the first
slice. An official stream with such sections was decoded without errors, but there was nothing
to compare it with.

FFmpeg has no AVS2 decoder of its own, so AVS2 was compared with davs2 1.6, which was made by
the people behind the standard. About a hundred videos that the encoder xavs2 made with random
options, and thousands of random streams with 8 and 10 bits, are the same. Where davs2 goes its
own way, the frames are the same as those the encoder made: davs2 smooths other edges if a
picture has several slices. The random streams leave out two things that it gets wrong:
quantizers of chroma above 63 with 10 bits, and a last picture without an end of the sequence
after it. There was no real stream to compare with. To repeat the random tests, `TRACER_DAVS2`
and `TRACER_DAVS2_10` have to name davs2 built for 8 and 10 bits; without them these tests do
nothing.

The same goes for AVS3, which was compared with uavs3d, also by the people behind the
standard. Thousands of random streams with 8 and 10 bits are the same. They were compared with
its version without AVX instructions, because the other one lets some values of very noisy
pictures overflow. The random streams leave out one thing that it gets wrong: the adaptive
filter for patches with only eight rows of samples. There was no real stream to compare with.
`TRACER_UAVS3D` and `TRACER_UAVS3D_10` have to name uavs3d built for 8 and 10 bits.

EVC was compared with xevd, by the people behind the standard: on files that their encoder xeve
made, and on tens of thousands of random streams of the Baseline profile and 8,000 of the Main
profile, with 8 and 10 bits. They are the same. There was no real stream to compare with.

The random streams leave out some things that xevd gets wrong. In both profiles it reads
outside of a table in the filter if quantizers for chroma are negative or above 51, shows two
key pictures in the wrong order if nothing is between them, and its program ignores what is
hidden on the left and at the top. In the Main profile it takes the numbers of tiles for their
places, takes the times of the second list of pictures from the first one, and keeps some
settings of the picture before. Its SIMD code also differs from its C code for very noisy
pictures.

Other mistakes are so common in random streams that xevd had to be corrected for the
comparison: it uses the filters of the Baseline profile for turned blocks that come before
any other moved block, loses its place in tiles that are smaller than its buffer, keeps
pointers to adaptive filters that are gone, overflows when it sorts blocks with 10 bits for
them, and does not limit chroma when it changes the range. `TRACER_XEVDB` has to name its
program for the Baseline profile, `xevdb_app`, and `TRACER_XEVD` the corrected one for the Main
profile, `xevd_app`. `NOSIMD` has to be set for a copy that then uses only its C code.

LCEVC was compared with lcevcdec, by the people behind the format: on its six test files with
H.264 and HEVC, whose 157 frames are the same, and on more than 40,000 random streams. One of
the files is from before the standard and does not tell its version, so it needs
`Enhancer::with_version(0)`. lcevcdec had to be corrected in two places: its numbers overflow
when it writes 14 bits, and it ignores a change of the sharpness or colors if no other settings
come with it. Noise was switched off. `TRACER_LCEVC` has to name a program that uses lcevcdec.
It gets a file such as those in `tests/data`, which `tests/lcevc.rs` reads, and the name of a
file for the planes of all frames.

Snow was compared with FFmpeg on 600 videos that its encoder made with random options, and on
5,000 with random headers and data. They are the same. The only real file that was found was
made by an early version of FFmpeg, and the later ones do not decode it any more.

Uncompressed video was compared with FFmpeg on 47 real files and on random pictures in 90
layouts. They are the same. No real file with Matrox M101 or TARGA CineWave was at hand. FFmpeg
does not know `P010` and its relatives in AVI files. It cannot decode DNxUncompressed either.
Twelve test files for it have color bars and ramps with 8, 10 and 12 bits. Their colors are
right, and the same with each number of bits.

The still images were compared with FFmpeg on 195 image files, on five MOV files that have PNG,
TIFF or Targa images as frames, and on all 33 frames of an AVI file with CorePNG. They are the
same. Colors with 5 or 6 bits, which 12 more images have, fill all 8 bits here. 3,000 random
videos with each of PNG, TIFF, Targa, BMP and DPX, and 800 with CorePNG, are the same too.
FFmpeg makes a few mistakes that the random tests leave out: the color difference of MNG with
16 bits or in an interlaced image, Deflate in TIFF images with 12 bits, the last column of
YCbCr images with an odd size, and DPX images whose rows do not fill the last word.

The formats that need to know the key frames from the container were compared with FFmpeg 9.1:
4,000 random videos with Amuse Graphics Movie, and 400 each with ZeroCodec and Playdate PDV.
They are the same, and so are all 38 frames of a real file with ZeroCodec. No real files with
the other two were at hand. The random videos leave out blocks that FFmpeg does not fill at
all.

The rare formats of AVI files and games were compared with FFmpeg on real files too, about
14,000 frames: Autodesk RLE, ARBC, ClearVideo, Deluxe Paint ANM, Escape 124 and 130,
UltiMotion, KMVC, LEAD, MidiVid VQ and 3.0, Motion Pixels, QPEG and ViewQuest VQC. They are the
same, except for one LEAD file where FFmpeg puts wrong samples into the last rows. No real file
with MidiVid Archive or RivaTuner Video was at hand. 3,000 random videos with each of these
formats are the same too.

Of the rarer formats that record the screen, FM, LEAD, MatchWare and Rsupport Screen Capture,
Screenpresso and VMware were compared with FFmpeg on real files, over 1,100 frames. They are
the same, except for pictures of VMware where the top or the left of the cursor is cut off:
FFmpeg draws the wrong part of it. No real file with Mandsoft, RemotelyAnywhere, Screen
Recorder Gold or WinCAM was at hand. 3,000 random videos with each of these formats are the
same too, without the cases where FFmpeg writes over its own data (RemotelyAnywhere).

Go2Meeting, Mirillis FIC, ScreenPressor and TDSC were compared with FFmpeg on 16 real files,
about 2,800 frames, and 3,000 random videos with each. All are the same. The random videos
leave out a few cases where FFmpeg is wrong, such as black and white cursors of TDSC whose
width is not a multiple of 32. The only real file with ScreenPressor has version 2, so versions
1 and 3 were only tested with random ones.

Apple Intermediate Codec was compared with FFmpeg 6.1 on two files with 72 frames, and Pixlet on
three files with 60 packets from each. All are the same. About 2,500 random videos for each of
the two formats are also the same, but these leave out very narrow pictures, where FFmpeg uses
data that it has not cleared.

APV was compared with FFmpeg 8.0, because 6.1 does not have it. The two files from these collections,
with 4:2:2 and gray, are the same, and so are about 3,000 random videos.

The old formats of Microsoft and QuickTime were compared with FFmpeg 6.1 on 71 files from these
collections, with up to 150 packets from each, and 70 are the same. In the last one, with
QuickTime Animation, the header of each frame has the last row that changes and not the number
of rows. FFmpeg does not show these frames, and here they are decoded. There were also about 800
random videos for each of the seven formats, and all of these are the same. Colors with 5 bits
are given with 8 bits, where 31 becomes 255.

For Sorenson Video 1, ten files from these collections were compared, with up to 150 packets from
each. Nine are the same. The height of the last one cannot be divided by 4, and FFmpeg does not
fill the last row of Cb and Cr. Here it repeats the row above. All of about 2,300 random videos
are the same.

For Sorenson Video 3 it was 18 files, and 12 are the same. In the other six, FFmpeg does not
take the mean of two predictions for some blocks of 2x2 samples in Cb and Cr of B frames, and a
few samples differ. With the same mistake here, all six are the same too. So are about 2,900
random videos that leave out this case.

Of Indeo 2, 13 files are the same, and of Indeo 3 nine, where FFmpeg and this decoder refuse the
same packets of two. Both refuse every packet of a tenth file with Indeo 3. About 2,800 random
videos with Indeo 2 and 2,500 with Indeo 3 are the same too.

Of Indeo 4 and 5, 20 files were compared. 19 are the same, apart from the last packet of one
that is cut off. One with Indeo 5 splits luma into bands, and there FFmpeg counts a part of one
band twice, which makes halos below edges. With the same mistake here, this file is the same
too. So are about 2,800 random videos with each of the two that leave out this case.

RealVideo 1 and 2 were compared on 28 files, with up to 150 packets from each, and 26 are the
same. One with RealVideo 1 has many damaged packets, and after an error FFmpeg fills the gaps in
another way. In one with RealVideo 2, FFmpeg forgets a vector before a slice that starts within
a row, and the B frames that use it have a wrong block. With the same mistake here, this file is
the same too. So are about 2,000 random videos with each of the two that leave out this case.
FFmpeg never shows the last frame of newer videos with RealVideo 2, and here it is there.

RealVideo 3 and 4 were compared on 33 files, with 60 packets from each, and on five more where
most have several sizes. They are the same once three things are put aside. In RealVideo 3,
FFmpeg picks the edges between rows of Cr by which blocks of Cb have coefficients, so Cr has
other values in most files. In RealVideo 4, it takes a picture where nothing changes for
damaged. With these two mistakes out of the way, all are the same. And FFmpeg with the vector
instructions of a processor rounds RealVideo 4 in another way than its plain code, which is the
one that was compared. When the size changes, FFmpeg also loses a frame that is here. About
4,500 random videos with each of the two that leave out these cases are the same too.

RealVideo 6 was compared with FFmpeg 8.0, because 6.1 does not have it. The collections have
only two short files, and all of their 39 frames are the same. So are about 4,000 random videos.

### What is not verified

No real file had any of these, and most of them were not compared with another decoder at all:

- Lagarith with a difference that occurs more than a million times in a plane. Its number has
  a longer code then, and FFmpeg stops one bit earlier than here
- QuickDraw with anything but 256 colors, which was only compared on random streams
- APV with 4:4:4, with more than 10 bits or with transparency, which was only compared on random
  streams
- B frames of Indeo 4 with vectors in full samples, where FFmpeg ignores the next picture
- RealVideo 1 with overlapped blocks, and RealVideo 2 with another size than the container has,
  which were only compared on random streams
- RealVideo 2 with a size that changes within the video
- ProRes RAW, CineForm RAW and JPEG XS with the samples of a sensor, which were only compared on
  random streams
- CineForm with fields or transparency, which were only compared on random streams
- Lagarith with runs of zeros but no other compression
- MagicYUV from its own encoder. FFmpeg's encoder made the files that were tried, or they were
  random
- VC-1: the direct mode of B pictures between frames and fields, which is only approximate
- VC-1: the range mapping of the Advanced profile, and range reduction in P pictures
- VC-1: another quantizer at all four edges of a picture at once (`DQUANT` 2)
- the first version of Sorenson Spark, which was only compared on random streams
- DNxHD with red, green and blue: the two files with it switch to YCbCr within a frame, which
  is not supported
- the variants of Ut Video whose names start with UM, which were only compared on random
  streams. Files may fill up their rows in another way than expected here. Of the variants with
  10 bits, there was only one file
- H.263 with vectors of any size in PB frames or before a new slice in videos with B
  pictures, and slices in pictures of 704x576

FFmpeg has no counterpart for a few more things, so they only follow the standards:

- which frames of DV and DNxHD are interlaced, and which field comes first
- interlaced Ut Video and VP6: the file does not say which field comes first, so it is always
  given as the top one
- tapes of DV with lost parts: these keep what the last frame had there
- Sorenson Spark with a picture that no other one is predicted from right after the first
  one: FFmpeg leaves it out

## Origin

The code was written for this project. The standards were not at hand for all of it, so
FFmpeg's source code served as a guide to how the formats behave, and for VC-1 also the
decoder in Intel's Media SDK. No code was copied. The constant tables, such as the codes
of VC-1, have the values that the standards define, but many of these values were taken
from the tables in FFmpeg, and those of Motion JPEG from libjpeg-turbo.

Before version 1.0, the tables were compared with these public documents. All values are the
same:

| Tables | Document |
|---|---|
| MPEG-2, and those that MPEG-1 shares with it | ITU-T H.262 (2000) |
| H.263, which are also the tables of Sorenson Spark and many of those of MPEG-4 | ITU-T H.263 (2005) |
| MPEG-4: the codes of coefficients, and the matrix for macroblocks that are not intra | A public draft of the standard from 1997 |
| VC-1 and WMV3, some of which Microsoft MPEG-4, WMV1 and WMV2 also use | SMPTE ST 421 (2013) |
| DNxHD and DNxHR | SMPTE ST 2019-1 (2026) |
| ProRes | SMPTE RDD 36 (2022) |
| DV and DVCPRO HD | ITU-R BT.1618 and BT.1620 |
| Motion JPEG | RFC 2435, which prints those of ITU-T T.81 |
| FFV1 | RFC 9043 |
| VP3 | The appendix of the Theora specification |

A few tables of MPEG-4 could not be compared, because the final standard, ISO/IEC 14496-2, is
not free: the reversible codes, the codes for the sizes of first coefficients and how these are
scaled, the matrix for intra macroblocks, the three longest codes for the points of sprites,
and all codes of the studio profile. They have FFmpeg's values. What is different in Sorenson
Spark was learned from FFmpeg's source code.

Theora follows its public specification. Where that was not clear, libtheora, which has a BSD
license, and FFmpeg's source code served as guides. Its few tables are in the specification.
This specification also has an appendix about VP3 with its tables. What it leaves out, such as
the start of each picture, was learned from FFmpeg's source code.

There is no public standard for Microsoft MPEG-4, WMV1, WMV2, HuffYUV, HuffYUV MT, FFVHUFF,
Infinity IMM4, Intel H.263, Snow, most kinds of uncompressed video, Ut Video, MagicYUV,
Lagarith, Canopus Lossless, LCL, LOCO, ZeroCodec, VBLE, YLC, CineForm HD, ProRes RAW, Canopus
HQ, HQA and HQX, DXV, NotchLC, SpeedHQ, vMix Video, Media 100, Motion JPEG B, SP5X, AMV, THP,
MDEC, IPU, MobiClip, SGA, Sigmatel Motion Video, MxPEG, ASUS V1 and V2, ATI VCR1, Aura 1 and 2,
ProSumer, AccuPak, CPiA, Creative YUV, Mimic, VideoXL, NuppelVideo, WNV1, Autodesk RLE, ARBC,
ClearVideo, Deluxe Paint ANM, Escape 124 and 130, UltiMotion, KMVC, LEAD, MidiVid, Motion
Pixels, QPEG, RivaTuner Video, ViewQuest VQC, FM, LEAD, Mandsoft, MatchWare, RemotelyAnywhere
and Rsupport Screen Capture, Screen Recorder Gold, Screenpresso, VMware, WinCAM, Go2Meeting,
Mirillis FIC, ScreenPressor, TDSC, Apple Intermediate Codec, Pixlet, Cinepak, VP4, VP5, VP6,
VP7, Sorenson Video 1 and 3, Indeo 2 to 5, RealVideo 1 to 4 and 6, FLIC, id RoQ, id CIN, CMV,
TGV, TGQ, TQI and MAD of Electronic Arts, Interplay MVE and C93, LucasArts SMUSH, 4X Movie,
Westwood VQA, Xan, Sierra VMD, HNM 4, American Laser Games MM, Argonaut Games, AVS of a game,
Beam Software VB, Bethesda VID, BFI, JV, DFA, Delphine CIN, BMV, DXA, Gremlin GDV, Amazing
Studio PAF, Psygnosis YOP, RL2, Simbiosis IMX, Tiertex SEQ, CDXL, IFF ANIM, TMV, CD Graphics,
CDToons, Amuse Graphics Movie, Playdate PDV, Kega Game Video, SGI RLE, SGI Motion Video
Compressor, Smacker, Bink, TrueMotion, CamStudio, TSCC, TSCC2, MSS1, MSS2, MSA1, MTS2, ZMBV,
Fraps, Dxtory and the old formats of Microsoft and QuickTime. How they work was learned from
FFmpeg's source code, and all of their own tables have its values. What is in packets of
DNxUncompressed was learned from its test files. The same is true of version 2 of FFV1, which
was an experiment that RFC 9043 does not describe. APV has a public standard, RFC 9924, but it
was written with FFmpeg's source code as the guide too. The same goes for H.261 and ITU-T
H.261, for AVS1 and GB/T 20090.2, for JPEG-LS and ITU-T T.87, for JPEG 2000 and ITU-T T.800 and
T.814, for Dirac and its specification, for PNG, TIFF, Targa, BMP, DPX and their public
specifications, and for Flash Screen Video, which Adobe's specification of SWF files describes.
AVS2 was written with the source code of davs2 as the guide to how GB/T 33475.2 works. davs2 is
under the GPL, so none of its code was taken, and only the tables of the standard have the same
values. In the same way, uavs3d was the guide to how AVS3 (IEEE 1857.10) works, xevd to how EVC
(ISO/IEC 23094-1) works, and lcevcdec to how LCEVC (ISO/IEC 23094-2) works. For JPEG XS
(ISO/IEC 21122-1) it was the crate oxideav-jpegxs. No code was taken from them.

## License

Either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at
your option. [NOTICE](NOTICE) names the project and credits the outside sources.
