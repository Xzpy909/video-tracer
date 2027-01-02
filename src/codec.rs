//! The formats, and what containers call them.

use crate::{
    apv, avs, avs2, avs3, bink, cineform, cinepak, dirac, dnxhd, dv, evc, ffv1, h261, h263,
    huffyuv, indeo2, indeo3, indeo5, lagarith, magicyuv, mjpeg, mpeg2, mpeg4, msmpeg4, old, prores,
    svq1, svq3, theora, truemotion, uncompressed, utvideo, vc1, vp6, vp7,
};

/// A video format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// MPEG-2 (ITU-T H.262, ISO/IEC 13818-2) and MPEG-1 (ISO/IEC 11172-2). The
    /// stream tells which one it is.
    Mpeg2,
    /// AVS1 (GB/T 20090.2), the Jizhun profile, which television in China used. In raw streams
    /// and MPEG-TS files it has stream type 0x42.
    Avs1,
    /// AVS2 (GB/T 33475.2), which television in China uses for 4K. In raw streams and MPEG-TS
    /// files it has stream type 0xd2.
    Avs2,
    /// AVS3 (IEEE 1857.10), which television in China uses for 8K. In raw streams and MPEG-TS
    /// files it has stream type 0xd4.
    Avs3,
    /// EVC (ISO/IEC 23094-1), Essential Video Coding, with its Baseline and Main profiles.
    /// Packets have the size of each unit before it, as in MP4 files. In MPEG-TS files it has
    /// stream type 0x35.
    Evc,
    /// MPEG-4 Part 2 (ISO/IEC 14496-2), as DivX from version 4 on, Xvid and many
    /// phones and cameras write it. DivX 3 is another format.
    Mpeg4,
    /// Microsoft MPEG-4 version 1, which came before MPEG-4 was finished.
    MsMpeg4V1,
    /// Microsoft MPEG-4 version 2.
    MsMpeg4V2,
    /// Microsoft MPEG-4 version 3, and DivX 3, which is the same.
    MsMpeg4V3,
    /// WMV1 (Windows Media Video 7).
    Wmv1,
    /// WMV2 (Windows Media Video 8).
    Wmv2,
    /// H.261 (ITU-T H.261), which was for video calls before H.263.
    H261,
    /// H.263 (ITU-T H.263), as phones and video calls used it.
    H263,
    /// Sorenson Spark, also known as Sorenson H.263 or FLV1, which is a variant of H.263.
    /// Videos in FLV files have it if their `CodecID` is 2. Sorenson Video in MOV files is
    /// another format.
    SorensonSpark,
    /// Intel H.263 (`I263`), which has another header for pictures. The size goes to
    /// [`set_size`](crate::Decoder::set_size).
    IntelH263,
    /// Apple ProRes (SMPTE RDD 36), from Proxy to 4444 XQ. ProRes RAW is another
    /// format.
    ProRes,
    /// Apple ProRes RAW (`aprn` and `aprh`). Its samples are as the sensor of a camera sees them:
    /// [`Frame::sensor`](crate::Frame::sensor). They have 16 bits without the curve of the camera.
    ProResRaw,
    /// VC-1 (SMPTE 421M), and WMV3 (Windows Media Video 9), which is a part of it.
    /// WMV1 and WMV2 are other formats.
    Vc1,
    /// Microsoft Video 1, from the first version of Video for Windows.
    MicrosoftVideo1,
    /// Microsoft RLE, the compression of BMP images.
    MicrosoftRle,
    /// QuickTime Animation, which is also called RLE.
    QuickTimeAnimation,
    /// QuickTime Graphics, which is also called SMC.
    QuickTimeGraphics,
    /// Apple Video from QuickTime, which is also called RPZA.
    AppleVideo,
    /// Planar RGB from QuickTime, which is also called 8BPS.
    PlanarRgb,
    /// QuickDraw pictures (PICT) in QuickTime files.
    QuickDraw,
    /// Intel Indeo 2.
    Indeo2,
    /// Intel Indeo 3.
    Indeo3,
    /// Intel Indeo 4.
    Indeo4,
    /// Intel Indeo 5.
    Indeo5,
    /// RealVideo 1, which RealMedia files (`.rm`) have.
    RealVideo1,
    /// RealVideo 2, which is also called RealVideo G2.
    RealVideo2,
    /// RealVideo 3, which RealPlayer 8 came with.
    RealVideo3,
    /// RealVideo 4 from RealPlayer 9 and 10.
    RealVideo4,
    /// RealVideo 6, which is also called RealMedia HD (`.rmhd`).
    RealVideo6,
    /// Sorenson Video 1 from QuickTime 3, which is also called SVQ1.
    SorensonVideo1,
    /// Sorenson Video 3 from QuickTime 5, which is also called SVQ3.
    SorensonVideo3,
    /// Advanced Professional Video (RFC 9924).
    Apv,
    /// CineForm HD, as GoPro's programs and others write it for editing. VC-5 (SMPTE ST 2073),
    /// which was made out of it, is another format. CineForm RAW has samples as the sensor of a
    /// camera sees them: [`Frame::sensor`](crate::Frame::sensor).
    CineForm,
    /// Apple Intermediate Codec (`icod`).
    AppleIntermediate,
    /// Apple Pixlet (`pxlt`).
    Pixlet,
    /// Motion JPEG (ITU-T T.81), where every frame is a JPEG image, or two of them for
    /// the fields.
    MotionJpeg,
    /// JPEG-LS (ITU-T T.87), which keeps every sample as it was, or nearly so.
    JpegLs,
    /// JPEG 2000 (ITU-T T.800), which cinemas and archives use, and HTJ2K (ITU-T T.814), which is
    /// faster. Every frame is an image. The box `jp2h` of MOV files goes to
    /// [`configure`](crate::Decoder::configure), if there is one. A packet with an image for each
    /// field gives two frames, and only the first has the timestamp.
    Jpeg2000,
    /// JPEG XS (ISO/IEC 21122), which is for live pictures. A packet can have boxes before the
    /// picture, as in files `.jxs`. One with an image for each field gives two frames, and only
    /// the first has the timestamp. [`configure`](crate::Decoder::configure) takes the box `colr`
    /// of MP4 files, if there is one.
    JpegXs,
    /// Dirac from the BBC, and VC-2 (SMPTE ST 2042-1), which is the part of it without prediction.
    Dirac,
    /// Motion JPEG format B of QuickTime, which has no markers.
    MotionJpegB,
    /// Motion JPEG of small media players, with several pictures in an image. Files `.smv` say how
    /// many, and [`configure`](crate::Decoder::configure) takes this number (4 bytes, the least
    /// significant first). Only the first picture of a packet has its timestamp.
    SigmatelJpeg,
    /// JPEG images without headers, from cameras with chips by Sunplus (`SP54` and others). The
    /// size goes to [`set_size`](crate::Decoder::set_size).
    Sp5x,
    /// JPEG images without headers, in the AMV files of small media players. The size goes to
    /// [`set_size`](crate::Decoder::set_size).
    Amv,
    /// THP of games for GameCube and Wii: Motion JPEG without extra bytes in its data.
    Thp,
    /// The chip MDEC of PlayStation, in files `.str` and some games of Electronic Arts. The size
    /// goes to [`set_size`](crate::Decoder::set_size).
    Mdec,
    /// The chip IPU of PlayStation 2. The size goes to [`set_size`](crate::Decoder::set_size).
    Ipu,
    /// MobiClip of games for Nintendo DS, and of Nintendo 3DS. The size goes to
    /// [`set_size`](crate::Decoder::set_size).
    MobiClip,
    /// SGA by Digital Pictures, from games for Sega CD.
    Sga,
    /// MM by American Laser Games. The size goes to [`set_size`](crate::Decoder::set_size).
    AlgMm,
    /// The videos of Argonaut Games, in files BRP. They need
    /// [`set_size`](crate::Decoder::set_size), and
    /// [`set_bits_per_pixel`](crate::Decoder::set_bits_per_pixel) with 24 if there is no palette.
    ArgonautVideo,
    /// AVS, in a game. This is not one of the Chinese standards with this name. A packet has the
    /// palette, if there is a new one, and the picture, both with the 4 bytes before them.
    GameAvs,
    /// VB by Beam Software, in files SIFF. The size goes to [`set_size`](crate::Decoder::set_size).
    /// A packet starts with the flags of the chunk, and has no sound.
    BeamVb,
    /// VID by Bethesda Softworks. The size goes to [`set_size`](crate::Decoder::set_size). A packet
    /// is what the file has for one picture, without the time after the first byte. Palettes are
    /// packets of their own, and give no frame.
    BethesdaVid,
    /// BFI, in a game. The size goes to [`set_size`](crate::Decoder::set_size), and the palette
    /// with 6 bits for each color to [`configure`](crate::Decoder::configure).
    Bfi,
    /// JV by Bitmap Brothers. The size goes to [`set_size`](crate::Decoder::set_size). In a packet,
    /// the size of the picture comes first (4 bytes), then its kind, the picture and the palette,
    /// if there is a new one.
    Jv,
    /// DFA, in a game. The size goes to [`set_size`](crate::Decoder::set_size), and the version (2
    /// bytes) to [`configure`](crate::Decoder::configure). A packet has all chunks of a picture.
    Dfa,
    /// CIN by Delphine Software. The size goes to [`set_size`](crate::Decoder::set_size). In a
    /// packet, the kind of the palette comes first, then the number of its colors (2 bytes), the
    /// kind of the picture, and the data of both.
    DelphineCin,
    /// BMV, in a game. A packet starts with the kind of the chunk, without its size.
    Bmv,
    /// DXA of ScummVM. The size goes to [`set_size`](crate::Decoder::set_size).
    Dxa,
    /// GDV by Gremlin. The size goes to [`set_size`](crate::Decoder::set_size), and the palette
    /// from the header of the file to [`configure`](crate::Decoder::configure).
    GremlinGdv,
    /// PAF by Amazing Studio. The size goes to [`set_size`](crate::Decoder::set_size).
    AmazingStudioPaf,
    /// YOP by Psygnosis. The size goes to [`set_size`](crate::Decoder::set_size).
    /// [`configure`](crate::Decoder::configure) takes three bytes of the header: how many colors a
    /// packet has, and the first one for both kinds of pictures.
    PsygnosisYop,
    /// RL2, in a game. [`configure`](crate::Decoder::configure) takes from the header where
    /// pictures start (2 bytes), the number of colors (4 bytes), the palette, and the picture
    /// behind all others, if there is one.
    Rl2,
    /// IMX by Simbiosis. A packet has the chunks of the palette and the picture, each with its size
    /// and kind (4 bytes each).
    SimbiosisImx,
    /// SEQ by Tiertex. In a packet, a byte comes first: 1 if there is a palette, 2 more if there is
    /// a picture.
    TiertexSeq,
    /// CDXL of Commodore, for the Amiga and CDTV. A packet starts with the header of the picture.
    CommodoreCdxl,
    /// Animations of the Amiga (IFF ANIM), and its pictures: ILBM, PBM, ACBM, DEEP, RGB8 and RGBN.
    /// A packet is what one `FORM` has, from its type on.
    AmigaIff,
    /// TMV, which plays text with colors on the first PCs.
    Tmv,
    /// CD Graphics, the pictures on karaoke discs. A packet is one of their 24 bytes. Only some
    /// have something to show.
    CdGraphics,
    /// CDToons.
    CdToons,
    /// Kega Game Video, with which an emulator records games.
    KegaGameVideo,
    /// SGI RLE with 8 bits per pixel, in files `.mv` and QuickTime.
    SgiRle,
    /// SGI Motion Video Compressor 1, with 16 bits per color.
    SgiMvc1,
    /// SGI Motion Video Compressor 2, with up to 128 colors per picture. If the rows go from the
    /// bottom to the top, the nine bytes `BottomUp\0` go to
    /// [`configure`](crate::Decoder::configure).
    SgiMvc2,
    /// MxPEG of cameras by Mobotix, JPEG images where only a part is new. A packet can have sound
    /// too, and nothing is shown until all parts of the picture were there.
    MxPeg,
    /// ASUS V1, from graphics cards. The data behind the usual header of an AVI file goes to
    /// [`configure`](crate::Decoder::configure). The size goes to [`set_size`](crate::Decoder::set_size).
    AsusV1,
    /// ASUS V2, which takes the same as [`AsusV1`](Self::AsusV1).
    AsusV2,
    /// ATI VCR1, from television cards. It needs [`set_size`](crate::Decoder::set_size), and so do
    /// the other formats of such cards.
    AtiVcr1,
    /// Auravision Aura.
    Aura1,
    /// Auravision Aura 2.
    Aura2,
    /// Brooktree ProSumer Video.
    ProSumer,
    /// Cirrus Logic AccuPak.
    AccuPak,
    /// Webcams with the chip CPiA. The size goes to [`set_size`](crate::Decoder::set_size).
    Cpia,
    /// Creative YUV.
    CreativeYuv,
    /// Mimic, which webcams in MSN Messenger used. Packets start with the header of 20 bytes that
    /// has the size.
    Mimic,
    /// Miro VideoXL.
    VideoXl,
    /// NuppelVideo. Packets start with the header of 12 bytes that files have. A packet of the kind
    /// `DR` has the weights of the coefficients, and [`configure`](crate::Decoder::configure) takes
    /// them without its header.
    /// MythTV writes a second header (`RJPG`), see [`set_fourcc`](crate::Decoder::set_fourcc).
    NuppelVideo,
    /// Infinity IMM4, from video surveillance. The size goes to
    /// [`set_size`](crate::Decoder::set_size), but many packets have their own.
    Imm4,
    /// Winnov WNV1.
    Winnov,
    /// Autodesk RLE. It needs [`set_fourcc`](crate::Decoder::set_fourcc) and
    /// [`set_bits_per_pixel`](crate::Decoder::set_bits_per_pixel).
    AutodeskRle,
    /// Gryphon's Anim Compressor.
    Arbc,
    /// Deluxe Paint Animation (ANM). The 1,152 bytes of the file from the ranges of colors to the
    /// palette go to [`configure`](crate::Decoder::configure).
    DeluxePaint,
    /// Escape 124, from games.
    Escape124,
    /// Escape 130, from games.
    Escape130,
    /// IBM UltiMotion.
    UltiMotion,
    /// Karl Morton's video codec.
    Kmvc,
    /// LEAD MCMP.
    Lead,
    /// MidiVid with vectors (MVDV).
    MidiVid,
    /// Q-team QPEG.
    Qpeg,
    /// The videos of RivaTuner (RTV1).
    RivaTuner,
    /// ClearVideo by Iterated Systems. It needs [`set_fourcc`](crate::Decoder::set_fourcc).
    ClearVideo,
    /// MidiVid 3.0 (MV30).
    MidiVid3,
    /// MidiVid Archive (MVHA), which keeps every sample as it was.
    MidiVidArchive,
    /// Motion Pixels, from games. The two bytes after the version in the header of an MVI file go
    /// to [`configure`](crate::Decoder::configure).
    MotionPixels,
    /// ViewQuest VQC.
    Vqc,
    /// FM Screen Capture (FMVC).
    FmScreen,
    /// Go2Meeting (G2M2 to G2M5).
    Go2Meeting,
    /// LEAD Screen Capture (LSCR).
    LeadScreen,
    /// Mandsoft Screen Capture (MSCC).
    Mandsoft,
    /// MatchWare Screen Capture (MWSC).
    MatchWare,
    /// FIC of the recorders by Mirillis (FICV).
    Mirillis,
    /// RemotelyAnywhere Screen Capture (RASC).
    RemotelyAnywhere,
    /// The screen capture formats of Rsupport (RSCC) and innoHeim (ISCC). They need
    /// [`set_fourcc`](crate::Decoder::set_fourcc).
    Rsupport,
    /// Screen Recorder Gold (SRGC).
    ScreenRecorderGold,
    /// ScreenPressor (SCPR).
    ScreenPressor,
    /// Screenpresso (SPV1).
    Screenpresso,
    /// TDSC, tiles with JPEG images or plain pixels.
    Tdsc,
    /// The videos of VMware (VMnc).
    VMware,
    /// WinCAM Motion Video (WCMV).
    WinCam,
    /// VC-3 (SMPTE ST 2019-1), known as Avid DNxHD and DNxHR.
    Dnxhd,
    /// DV with 25, 50 or 100 Mbit/s: DV and DVCAM (IEC 61834), DVCPRO, DVCPRO50 (ITU-R
    /// BT.1618) and DVCPRO HD (ITU-R BT.1620).
    Dv,
    /// Snow, an experimental format of FFmpeg. The size goes to
    /// [`set_size`](crate::Decoder::set_size).
    Snow,
    /// FFV1 (RFC 9043), versions 0 to 3, which keeps every sample as it was.
    Ffv1,
    /// HuffYUV, and FFVHUFF, which FFmpeg made out of it for more kinds of samples. Both
    /// keep every sample as it was.
    HuffYuv,
    /// HuffYUV MT, whose pictures have parts that can be decoded at the same time. It takes the
    /// same as [`HuffYuv`](Self::HuffYuv).
    HuffYuvMt,
    /// Ut Video in all variants, which keeps every sample as it was.
    UtVideo,
    /// MagicYUV, which keeps every sample as it was.
    MagicYuv,
    /// Lagarith, which keeps every sample as it was.
    Lagarith,
    /// Cinepak, which many AVI and MOV files of the 1990s have.
    Cinepak,
    /// FLIC, the animations of Autodesk Animator: FLI, FLC and FLX files, and some AVI and MOV
    /// files. The start of an FLI or FLC file goes to [`configure`](crate::Decoder::configure):
    /// 128 bytes, or 12 bytes in one game.
    Flic,
    /// id CIN, the videos of a game. Both the tables at the start of the file and each new
    /// palette go to [`configure`](crate::Decoder::configure). The palette has 1,024 bytes, as AVI
    /// has it.
    IdCin,
    /// CMV, in games of Electronic Arts. For this one and the next three, a packet is a chunk of
    /// the file with its name and size in front. The header (`MVIh`) goes together with the
    /// picture after it.
    EaCmv,
    /// TGV, in games of Electronic Arts.
    EaTgv,
    /// TGQ, in games of Electronic Arts.
    EaTgq,
    /// MAD, in games of Electronic Arts.
    EaMad,
    /// TQI, in games of Electronic Arts. A packet is what a chunk has after its name and size.
    EaTqi,
    /// Interplay C93, in a game. In a packet, a byte comes first: 1 if there is a palette, 2 more
    /// for the first picture of the file. Then there are the data of the picture and of the
    /// palette, without their sizes.
    InterplayC93,
    /// Interplay MVE, in games. A packet has the number of the opcode with the data of the picture
    /// (1 byte), 1 if the picture is shown and otherwise 0, the sizes of these data, of the
    /// decoding map and of the skip map (2 bytes each), and then these three. Palettes go to
    /// [`configure`](crate::Decoder::configure), with 1,024 bytes as AVI has them. Videos without
    /// one need [`set_bits_per_pixel`](crate::Decoder::set_bits_per_pixel) with 16.
    InterplayMve,
    /// 4X Movie, in games. The version in the header of the file (4 bytes) goes to
    /// [`configure`](crate::Decoder::configure). A packet is a chunk (`ifrm`, `pfrm`, `cfrm`…) with
    /// its name and size in front. Those that are only a part of a picture give no frame.
    FourXMovie,
    /// LucasArts SMUSH, in games. Files `ANIM` need [`configure`](crate::Decoder::configure) with
    /// the version from their header (2 bytes) and the palette after it, with 4 bytes for each
    /// color: blue, green, red and one that means nothing. A packet is what a chunk `FRME` has.
    /// Files `SANM` have pixels with 16 bits and need nothing. A packet there is what a chunk `Bl16`
    /// has.
    LucasArtsSmush,
    /// Westwood VQA in games, versions 1 to 3. The 42 bytes of the header of the file (`VQHD`) go
    /// to [`configure`](crate::Decoder::configure). A packet is what a chunk `VQFR` has, with the
    /// contents of a chunk `VQFL` before it put at the end.
    WestwoodVqa,
    /// Xan of Wing Commander III, which has a palette. A packet has all chunks up to the picture
    /// (`VGA `), with their names and sizes, so the first one has the palettes.
    XanWc3,
    /// Xan of Wing Commander IV (`Xxan`).
    XanWc4,
    /// Sierra VMD, in games. The header of the file (816 bytes) goes to
    /// [`configure`](crate::Decoder::configure). A packet is the entry of the table with 16 bytes
    /// and then the data of this part.
    SierraVmd,
    /// HNM 4, in games. The version goes to [`configure`](crate::Decoder::configure) as one byte:
    /// `0x4a` for HNM 4A, and otherwise 4. A packet is a chunk with its header. Those with a
    /// palette give no frame.
    Hnm4,
    /// Fraps, which records games (`FPS1`). Packets for which nothing changes give no frame.
    Fraps,
    /// Dxtory, which records games (`xtor`).
    Dxtory,
    /// Canopus HQ and HQA (`CUVC`).
    CanopusHq,
    /// Canopus HQX (`CHQX`).
    CanopusHqx,
    /// Hap (`Hap1`, `Hap5`, `HapY`, `HapA`, `HapM`).
    Hap,
    /// Resolume DXV (`DXDI`, `DXD3`).
    Dxv,
    /// NotchLC (`nclc`, `nlc1`).
    NotchLc,
    /// NewTek SpeedHQ, which NDI uses too (`SHQ0` to `SHQ5`, `SHQ7`, `SHQ9`).
    SpeedHq,
    /// vMix Video (`VMX1`).
    Vmix,
    /// Media 100 (`601N`, `601P`, `dtNT`, `dtPA`).
    Media100,
    /// Canopus Lossless (`CLLC`).
    CanopusLossless,
    /// MSZH, one of the two formats of LCL, the LossLess Codec Library. Packets without data stand
    /// for frames that do not change, and give no frame.
    LclMszh,
    /// ZLIB (`ZLIB`), the other format of LCL, where the same is true.
    LclZlib,
    /// ZeroCodec (`ZECO`), which needs [`set_key_frame`](crate::Decoder::set_key_frame).
    ZeroCodec,
    /// The videos of the Playdate, a handheld console (`.pdv`). They need
    /// [`set_key_frame`](crate::Decoder::set_key_frame).
    PlaydateVideo,
    /// Amuse Graphics Movie (`AGM0` to `AGM7`), which games have. It needs
    /// [`set_key_frame`](crate::Decoder::set_key_frame) and
    /// [`set_fourcc`](crate::Decoder::set_fourcc).
    AmuseGraphics,
    /// LOCO.
    Loco,
    /// VBLE.
    Vble,
    /// YLC, the YUY2 Lossless Codec (`YLC0`).
    Ylc,
    /// Smacker, the videos of many games. Packets are as FFmpeg gives them: a byte that is 2 for
    /// key frames and otherwise 0, where 1 more tells that there is a new palette, 768 bytes with
    /// red, green and blue for each color, and what the file has for the picture. The headers
    /// for [`configure`](crate::Decoder::configure) are the four sizes of the codes, with four
    /// bytes each, and then the codes.
    Smacker,
    /// CamStudio, which records the screen.
    CamStudio,
    /// TechSmith Screen Capture Codec, with which Camtasia records the screen (`tscc`). Packets for
    /// which nothing changes give no frame.
    Tscc,
    /// TechSmith Screen Codec 2 (`TSC2`), where the same is true.
    Tscc2,
    /// Windows Media Video 7 Screen. This and the next one need the header from the container,
    /// with [`configure`](crate::Decoder::configure).
    Mss1,
    /// Windows Media Video 9 Screen.
    Mss2,
    /// The ATC Screen codec of Live Meeting.
    Msa1,
    /// The Screen codec of Expression Encoder.
    Mts2,
    /// Zip Motion Blocks Video, in which DOSBox records games.
    Zmbv,
    /// The first version of Flash Screen Video. Videos in FLV files have it if their `CodecID`
    /// is 3.
    FlashScreen1,
    /// The second version of Flash Screen Video, with a `CodecID` of 6. Only FLV files tell
    /// which packets are key frames, and the decoder has to know. So a packet starts with the
    /// byte that has the `FrameType` and the `CodecID`, which other formats leave out. It is
    /// 0x16 for a key frame, and 0x26 for most others.
    FlashScreen2,
    /// RoQ, the videos of several games. A packet is a chunk with a picture, and the
    /// chunk with the lists before it if there is one.
    Roq,
    /// Bink 1 (`BIKb`, `BIKf` to `BIKi`, `BIKk`), the videos of very many games.
    Bink,
    /// TrueMotion 1 (`DUCK`), the videos of several games.
    TrueMotion1,
    /// TrueMotion 2 (`TM20`).
    TrueMotion2,
    /// TrueMotion 2 Real Time (`TR20`), which is for recording.
    TrueMotion2RealTime,
    /// Theora, from Ogg and MKV files.
    Theora,
    /// VP3 (On2 VP3.1, `VP31`; the older VP3.0 is another format), which Theora was made out of.
    Vp3,
    /// VP4 (On2 VP4, `VP40`).
    Vp4,
    /// VP5 (On2 VP5), which a few AVI and NSV files have. The last row is first.
    Vp5,
    /// VP6 (On2 VP6.0 to VP6.2) as AVI files have it, with the last row first.
    Vp6,
    /// VP6 in Flash videos. FLV files have it if their `CodecID` is 4.
    Vp6Flash,
    /// VP6 in Flash videos with another picture that tells how opaque each one is. FLV
    /// files have it if their `CodecID` is 5.
    Vp6FlashAlpha,
    /// VP7 (On2 VP7), which a few AVI files have.
    Vp7,
    /// Samples without any compression, such as `YUY2`, `NV12`, `v210`, bitmaps and about a
    /// hundred more. [`set_fourcc`](crate::Decoder::set_fourcc) tells which one it is. Without
    /// it these are bitmaps as AVI files have them, with the last row first. If `biHeight` in
    /// the file is negative, the first row is first, and then the names `PAL` and `BGR` say so,
    /// which have the number of bits as their last byte, or 0 for 32 bits.
    Uncompressed,
    /// Pinnacle TARGA CineWave. This is `Y216` in MOV files. In AVI files that name stands for
    /// something else, which is one of the formats of [`Codec::Uncompressed`].
    CineWave,
    /// Avid DNxUncompressed (SMPTE RDD 50) with 8, 10 or 12 bits for each sample. There are also
    /// layouts with floating point numbers, which are not supported.
    DnxUncompressed,
    /// PNG images as frames. CorePNG, which is `PNG1` in AVI files, has the same, but its frames can
    /// also be the difference from the last one. Only the file tells which ones are, so it needs
    /// [`set_key_frame`](crate::Decoder::set_key_frame).
    Png,
    /// TIFF images as frames, without compression or with PackBits, LZW or Deflate.
    Tiff,
    /// Truevision Targa images as frames.
    Targa,
    /// Whole BMP files as frames, with their header. MP4 files can have one as a cover. Video with
    /// bitmaps has no such header, and is [`Codec::Uncompressed`] or [`Codec::MicrosoftRle`].
    Bmp,
    /// DPX images (SMPTE ST 268) as frames.
    Dpx,
}

impl Codec {
    /// Finds the format for the four characters that AVI, MP4 and MOV files have
    /// for it.
    pub fn from_fourcc(code: [u8; 4]) -> Option<Codec> {
        Some(match &code.map(|c| c.to_ascii_uppercase()) {
            b"MPG1" | b"MPG2" | b"MP1V" | b"MP2V" | b"M1V " | b"M2V1" | b"MPEG" | b"MMES"
            | b"\x01\0\0\x10" | b"\x02\0\0\x10" => Codec::Mpeg2,
            // HDV and XDCAM, for each size and frame rate.
            [b'H', b'D', b'V', _] | [b'X', b'D', b'V' | b'5', _] => Codec::Mpeg2,
            // IMX
            [b'M', b'X', b'3' | b'4' | b'5', b'N' | b'P'] => Codec::Mpeg2,
            b"MP4V" | b"FMP4" | b"DIVX" | b"DX50" | b"XVID" | b"XVIX" | b"MP4S" | b"M4S2"
            | b"3IV2" | b"BLZ0" | b"UMP4" | b"RMP4" | b"ZMP4" | b"SEDG" | b"DM4V" | b"SMP4"
            | b"HDX4" | b"SIPP" | b"SM4V" | b"PM4V" | b"FFDS" | b"FVFW" | b"DCOD" | b"MVXM"
            | b"WV1F" | b"DXGM" | b"VIDM" | b"M4T3" | b"QMP4" | b"\x04\0\0\0" => Codec::Mpeg4,
            b"MPG4" | b"MP41" => Codec::MsMpeg4V1,
            b"MP42" | b"DIV2" => Codec::MsMpeg4V2,
            b"MP43" | b"DIV3" | b"DIV4" | b"DIV5" | b"DIV6" | b"MPG3" | b"DVX3" | b"AP41"
            | b"COL0" | b"COL1" | b"3IVD" => Codec::MsMpeg4V3,
            b"WMV1" => Codec::Wmv1,
            b"WMV2" | b"GXVE" => Codec::Wmv2,
            b"AFLC" | b"FLIC" => Codec::Flic,
            b"FPS1" => Codec::Fraps,
            b"XTOR" => Codec::Dxtory,
            b"CUVC" => Codec::CanopusHq,
            b"CHQX" => Codec::CanopusHqx,
            b"HAP1" | b"HAP5" | b"HAPY" | b"HAPA" | b"HAPM" => Codec::Hap,
            b"DXDI" | b"DXD3" => Codec::Dxv,
            b"NCLC" | b"NLC1" => Codec::NotchLc,
            b"SHQ0" | b"SHQ1" | b"SHQ2" | b"SHQ3" | b"SHQ4" | b"SHQ5" | b"SHQ7" | b"SHQ9" => {
                Codec::SpeedHq
            }
            b"VMX1" => Codec::Vmix,
            b"601N" | b"601P" | b"DTNT" | b"DTPA" => Codec::Media100,
            b"CLLC" => Codec::CanopusLossless,
            b"MSZH" => Codec::LclMszh,
            b"ZLIB" => Codec::LclZlib,
            b"LOCO" => Codec::Loco,
            b"VBLE" => Codec::Vble,
            b"YLC0" => Codec::Ylc,
            b"SMK2" | b"SMK4" => Codec::Smacker,
            b"CSCD" => Codec::CamStudio,
            b"TSCC" => Codec::Tscc,
            b"TSC2" => Codec::Tscc2,
            b"MSS1" => Codec::Mss1,
            b"MSS2" => Codec::Mss2,
            b"MSA1" => Codec::Msa1,
            b"MTS2" => Codec::Mts2,
            b"ZMBV" => Codec::Zmbv,
            b"FSV1" => Codec::FlashScreen1,
            b"H261" => Codec::H261,
            b"H263" | b"X263" | b"T263" | b"L263" | b"VX1K" | b"ZYGO" | b"M263" | b"LSVM"
            | b"U263" | b"VSM4" => Codec::H263,
            // In capitals it is another format.
            _ if &code == b"s263" => Codec::H263,
            b"FLV1" | b"S263" => Codec::SorensonSpark,
            b"I263" => Codec::IntelH263,
            b"APCO" | b"APCS" | b"APCN" | b"APCH" | b"AP4H" | b"AP4X" => Codec::ProRes,
            b"APRN" | b"APRH" => Codec::ProResRaw,
            b"WMV3" | b"WVC1" | b"VC-1" | b"WMVA" | b"WMVP" | b"WVP2" => Codec::Vc1,
            b"MJPG" | b"JPEG" | b"AVRN" | b"AVDJ" | b"MJPA" | b"DMB1" | b"MJPX" | b"JPGL"
            | b"LJPG" | b"SMJG" | b"JFIF" | b"CJPG" | b"ACDV" | b"QIVG" | b"\x6c\0\0\0" => {
                Codec::MotionJpeg
            }
            b"MJLS" => Codec::JpegLs,
            b"ZECO" => Codec::ZeroCodec,
            b"AGM0" | b"AGM1" | b"AGM2" | b"AGM3" | b"AGM4" | b"AGM5" | b"AGM6" | b"AGM7" => {
                Codec::AmuseGraphics
            }
            b"MJP2" | b"MJ2C" | b"LJ2C" | b"LJ2K" | b"IPJ2" | b"AVJ2" => Codec::Jpeg2000,
            b"JXSM" => Codec::JpegXs,
            b"CAVS" => Codec::Avs1,
            b"AVS2" => Codec::Avs2,
            b"AVS3" => Codec::Avs3,
            b"EVC1" => Codec::Evc,
            b"DRAC" => Codec::Dirac,
            b"ASV1" => Codec::AsusV1,
            b"ASV2" => Codec::AsusV2,
            b"VCR1" => Codec::AtiVcr1,
            b"AURA" => Codec::Aura1,
            b"AUR2" => Codec::Aura2,
            b"BT20" => Codec::ProSumer,
            b"CLJR" => Codec::AccuPak,
            b"CYUV" => Codec::CreativeYuv,
            b"ML20" | b"LM20" => Codec::Mimic,
            b"VIXL" => Codec::VideoXl,
            b"RJPG" => Codec::NuppelVideo,
            b"SNOW" => Codec::Snow,
            b"IMM4" => Codec::Imm4,
            b"WNV1" | b"YUV8" => Codec::Winnov,
            b"AASC" | b"AAS4" => Codec::AutodeskRle,
            b"ARBC" => Codec::Arbc,
            b"E124" => Codec::Escape124,
            b"E130" => Codec::Escape130,
            b"ULTI" => Codec::UltiMotion,
            b"KMVC" => Codec::Kmvc,
            b"KGV1" => Codec::KegaGameVideo,
            b"RLE1" => Codec::SgiRle,
            b"QKBK" => Codec::CdToons,
            b"LEAD" => Codec::Lead,
            b"MVDV" => Codec::MidiVid,
            b"QPEG" | b"Q1.0" | b"Q1.1" => Codec::Qpeg,
            b"RTV1" => Codec::RivaTuner,
            b"UCOD" | b"CLV1" => Codec::ClearVideo,
            b"MV30" => Codec::MidiVid3,
            b"MVHA" => Codec::MidiVidArchive,
            b"VQC1" | b"VQC2" => Codec::Vqc,
            b"FMVC" => Codec::FmScreen,
            b"G2M2" | b"G2M3" | b"G2M4" | b"G2M5" => Codec::Go2Meeting,
            b"LSCR" => Codec::LeadScreen,
            b"MSCC" => Codec::Mandsoft,
            b"MWSC" => Codec::MatchWare,
            b"FICV" => Codec::Mirillis,
            b"RASC" => Codec::RemotelyAnywhere,
            b"RSCC" | b"ISCC" => Codec::Rsupport,
            b"SRGC" => Codec::ScreenRecorderGold,
            b"SCPR" => Codec::ScreenPressor,
            b"SPV1" => Codec::Screenpresso,
            b"TDSC" => Codec::Tdsc,
            b"VMNC" => Codec::VMware,
            b"WCMV" => Codec::WinCam,
            b"MJPB" => Codec::MotionJpegB,
            b"SP53" | b"SP54" | b"SP55" | b"SP56" | b"SP57" | b"SP58" => Codec::Sp5x,
            b"AMVF" => Codec::Amv,
            b"AVDN" | b"AVDH" => Codec::Dnxhd,
            b"DVSD" | b"DVHD" | b"DVH1" | b"DVSL" | b"DV25" | b"DV50" | b"CDVC" | b"CDV5"
            | b"DVC " | b"DVCS" | b"DVIS" | b"PDVC" | b"SL25" | b"SLDV" | b"IPMA" => Codec::Dv,
            // DVCPRO, DVCPRO50 and DVCPRO HD in MOV files, for each size and frame rate.
            b"DVCP" | b"DVPP" | b"DV5N" | b"DV5P" | b"DVHQ" | b"DVHP" | b"DVH2" | b"DVH3"
            | b"DVH4" | b"DVH5" | b"DVH6" | b"AVDV" | b"AVD1" => Codec::Dv,
            b"XXAN" => Codec::XanWc4,
            b"MSVC" | b"CRAM" | b"WHAM" => Codec::MicrosoftVideo1,
            b"MRLE" | b"WRLE" | b"\x01\0\0\0" | b"\x02\0\0\0" => Codec::MicrosoftRle,
            b"RLE " => Codec::QuickTimeAnimation,
            b"SMC " => Codec::QuickTimeGraphics,
            b"RPZA" | b"AZPR" => Codec::AppleVideo,
            b"8BPS" => Codec::PlanarRgb,
            b"QDRW" => Codec::QuickDraw,
            b"RT21" => Codec::Indeo2,
            b"IV31" | b"IV32" => Codec::Indeo3,
            b"IV41" => Codec::Indeo4,
            b"IV50" => Codec::Indeo5,
            b"RV10" | b"RV13" => Codec::RealVideo1,
            b"RV20" | b"RVTR" => Codec::RealVideo2,
            b"RV30" => Codec::RealVideo3,
            b"RV40" => Codec::RealVideo4,
            b"RV60" => Codec::RealVideo6,
            b"SVQ1" | b"SVQI" => Codec::SorensonVideo1,
            b"SVQ3" => Codec::SorensonVideo3,
            b"APV1" => Codec::Apv,
            b"CFHD" => Codec::CineForm,
            b"ICOD" => Codec::AppleIntermediate,
            b"PXLT" => Codec::Pixlet,
            b"FFV1" => Codec::Ffv1,
            b"HYMT" => Codec::HuffYuvMt,
            b"HFYU" | b"FFVH" => Codec::HuffYuv,
            b"ULRG" | b"ULRA" | b"ULY0" | b"ULY2" | b"ULY4" | b"ULH0" | b"ULH2" | b"ULH4"
            | b"UQY0" | b"UQY2" | b"UQRG" | b"UQRA" | b"UMY2" | b"UMY4" | b"UMH2" | b"UMH4"
            | b"UMRG" | b"UMRA" => Codec::UtVideo,
            b"MAGY" | b"M8RG" | b"M8RA" | b"M8G0" | b"M8Y0" | b"M8Y2" | b"M8Y4" | b"M8YA"
            | b"M0RG" | b"M0RA" | b"M0R0" | b"M0G0" | b"M0Y0" | b"M0Y2" | b"M0Y4" | b"M2RG"
            | b"M2RA" | b"M4RG" | b"M4RA" => Codec::MagicYuv,
            b"LAGS" => Codec::Lagarith,
            b"CVID" => Codec::Cinepak,
            b"BIKB" | b"BIKF" | b"BIKG" | b"BIKH" | b"BIKI" | b"BIKK" => Codec::Bink,
            b"DUCK" | b"PVEZ" => Codec::TrueMotion1,
            b"TM20" => Codec::TrueMotion2,
            b"TR20" => Codec::TrueMotion2RealTime,
            b"THEO" => Codec::Theora,
            b"VP31" | b"VP3 " => Codec::Vp3,
            b"VP40" => Codec::Vp4,
            b"VP50" => Codec::Vp5,
            b"VP60" | b"VP61" | b"VP62" | b"VP6 " => Codec::Vp6,
            b"VP70" | b"VP71" => Codec::Vp7,
            b"VP6F" | b"FLV4" => Codec::Vp6Flash,
            b"VP6A" => Codec::Vp6FlashAlpha,
            b"PNG " | b"MPNG" | b"MNG " | b"PNG1" => Codec::Png,
            b"TIFF" => Codec::Tiff,
            b"TGA " => Codec::Targa,
            b"DPX " => Codec::Dpx,
            _ if uncompressed::is_name(code) => Codec::Uncompressed,
            _ => return None,
        })
    }

    /// Finds the format for the `CodecID` of a track in an MKV file.
    pub fn from_matroska(id: &str) -> Option<Codec> {
        match id {
            "V_MPEG1" | "V_MPEG2" => Some(Codec::Mpeg2),
            "V_MPEG4/ISO/SP" | "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/AP" => Some(Codec::Mpeg4),
            "V_MPEG4/MS/V3" => Some(Codec::MsMpeg4V3),
            "V_FFV1" => Some(Codec::Ffv1),
            "V_UNCOMPRESSED" => Some(Codec::Uncompressed),
            "V_MJPEG" => Some(Codec::MotionJpeg),
            "V_PRORES" => Some(Codec::ProRes),
            "V_REAL/RV10" => Some(Codec::RealVideo1),
            "V_REAL/RV20" => Some(Codec::RealVideo2),
            "V_REAL/RV30" => Some(Codec::RealVideo3),
            "V_REAL/RV40" => Some(Codec::RealVideo4),
            "V_REAL/RV60" => Some(Codec::RealVideo6),
            "V_THEORA" => Some(Codec::Theora),
            "V_DIRAC" => Some(Codec::Dirac),
            _ => None,
        }
    }
}

/// Splits a raw stream, such as an `.m2v` file, into packets for
/// [`Decoder::decode`](crate::Decoder::decode). Each has one frame, or one field.
/// The raw streams are those of MPEG video, H.263, VC-1, Dirac, ProRes, APV, Motion JPEG, DNxHD
/// and DV.
/// The other formats have none, so everything is taken for one packet there.
///
/// A demuxer for MPEG transport or program streams can use this too, after it
/// has put together the contents of the packets there.
pub fn packets(codec: Codec, stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = match codec {
        Codec::Mpeg2 => mpeg2::packet_starts(stream),
        Codec::Avs1 => avs::packet_starts(stream),
        Codec::Avs2 => avs2::packet_starts(stream),
        Codec::Avs3 => avs3::packet_starts(stream),
        Codec::Evc => evc::packet_starts(stream),
        Codec::Mpeg4 => mpeg4::packet_starts(stream),
        Codec::MicrosoftVideo1
        | Codec::MicrosoftRle
        | Codec::QuickTimeAnimation
        | Codec::QuickTimeGraphics
        | Codec::AppleVideo
        | Codec::PlanarRgb
        | Codec::QuickDraw
        | Codec::Flic
        | Codec::IdCin
        | Codec::EaCmv
        | Codec::EaTgv
        | Codec::EaTgq
        | Codec::EaMad
        | Codec::EaTqi
        | Codec::InterplayC93
        | Codec::InterplayMve
        | Codec::FourXMovie
        | Codec::LucasArtsSmush
        | Codec::WestwoodVqa
        | Codec::XanWc3
        | Codec::XanWc4
        | Codec::SierraVmd
        | Codec::Hnm4
        | Codec::CamStudio
        | Codec::Tscc
        | Codec::Tscc2
        | Codec::Mss1
        | Codec::Mss2
        | Codec::Msa1
        | Codec::Mts2
        | Codec::AppleIntermediate
        | Codec::Pixlet
        | Codec::Smacker
        | Codec::Fraps
        | Codec::Dxtory
        | Codec::CanopusHq
        | Codec::CanopusHqx
        | Codec::Hap
        | Codec::Dxv
        | Codec::NotchLc
        | Codec::SpeedHq
        | Codec::Vmix
        | Codec::Media100
        | Codec::MotionJpegB
        | Codec::JpegLs
        | Codec::Jpeg2000
        | Codec::JpegXs
        | Codec::ZeroCodec
        | Codec::PlaydateVideo
        | Codec::AmuseGraphics
        | Codec::SigmatelJpeg
        | Codec::Sp5x
        | Codec::Amv
        | Codec::MxPeg
        | Codec::Thp
        | Codec::Mdec
        | Codec::Ipu
        | Codec::MobiClip
        | Codec::Sga
        | Codec::AlgMm
        | Codec::ArgonautVideo
        | Codec::GameAvs
        | Codec::BeamVb
        | Codec::BethesdaVid
        | Codec::Bfi
        | Codec::Jv
        | Codec::Dfa
        | Codec::DelphineCin
        | Codec::Bmv
        | Codec::Dxa
        | Codec::GremlinGdv
        | Codec::AmazingStudioPaf
        | Codec::PsygnosisYop
        | Codec::Rl2
        | Codec::SimbiosisImx
        | Codec::TiertexSeq
        | Codec::CommodoreCdxl
        | Codec::AmigaIff
        | Codec::Tmv
        | Codec::CdGraphics
        | Codec::CdToons
        | Codec::KegaGameVideo
        | Codec::SgiRle
        | Codec::SgiMvc1
        | Codec::SgiMvc2
        | Codec::AsusV1
        | Codec::AsusV2
        | Codec::AtiVcr1
        | Codec::Aura1
        | Codec::Aura2
        | Codec::ProSumer
        | Codec::AccuPak
        | Codec::Cpia
        | Codec::CreativeYuv
        | Codec::Mimic
        | Codec::VideoXl
        | Codec::NuppelVideo
        | Codec::Winnov
        | Codec::Snow
        | Codec::Imm4
        | Codec::AutodeskRle
        | Codec::Arbc
        | Codec::DeluxePaint
        | Codec::Escape124
        | Codec::Escape130
        | Codec::UltiMotion
        | Codec::Kmvc
        | Codec::Lead
        | Codec::MidiVid
        | Codec::Qpeg
        | Codec::RivaTuner
        | Codec::ClearVideo
        | Codec::MidiVid3
        | Codec::MidiVidArchive
        | Codec::MotionPixels
        | Codec::Vqc
        | Codec::FmScreen
        | Codec::Go2Meeting
        | Codec::LeadScreen
        | Codec::Mandsoft
        | Codec::MatchWare
        | Codec::Mirillis
        | Codec::RemotelyAnywhere
        | Codec::Rsupport
        | Codec::ScreenRecorderGold
        | Codec::ScreenPressor
        | Codec::Screenpresso
        | Codec::Tdsc
        | Codec::VMware
        | Codec::WinCam
        | Codec::CanopusLossless
        | Codec::LclMszh
        | Codec::LclZlib
        | Codec::Loco
        | Codec::Vble
        | Codec::Ylc
        | Codec::Zmbv
        | Codec::FlashScreen1
        | Codec::FlashScreen2
        | Codec::Uncompressed
        | Codec::CineWave
        | Codec::DnxUncompressed
        | Codec::Png
        | Codec::Tiff
        | Codec::Targa
        | Codec::Bmp
        | Codec::Dpx
        | Codec::Roq => old::packet_starts(stream),
        Codec::Indeo2 => indeo2::packet_starts(stream),
        Codec::Indeo3 => indeo3::packet_starts(stream),
        Codec::Indeo4 | Codec::Indeo5 => indeo5::packet_starts(stream),
        Codec::SorensonVideo1 => svq1::packet_starts(stream),
        Codec::SorensonVideo3 => svq3::packet_starts(stream),
        Codec::Apv => apv::packet_starts(stream),
        Codec::ProRes => prores::packet_starts(stream),
        Codec::ProResRaw => prores::raw_packet_starts(stream),
        Codec::Vc1 => vc1::packet_starts(stream),
        Codec::MotionJpeg => mjpeg::packet_starts(stream),
        Codec::Dirac => dirac::packet_starts(stream),
        Codec::Dnxhd => dnxhd::packet_starts(stream),
        Codec::Dv => dv::packet_starts(stream),
        Codec::Ffv1 => ffv1::packet_starts(stream),
        Codec::H261 => h261::packet_starts(stream),
        Codec::H263 | Codec::IntelH263 => h263::packet_starts(stream),
        Codec::MsMpeg4V1 | Codec::MsMpeg4V2 | Codec::MsMpeg4V3 | Codec::Wmv1 | Codec::Wmv2 => {
            msmpeg4::packet_starts(stream)
        }
        Codec::HuffYuv | Codec::HuffYuvMt => huffyuv::packet_starts(stream),
        Codec::UtVideo => utvideo::packet_starts(stream),
        Codec::MagicYuv => magicyuv::packet_starts(stream),
        Codec::Lagarith => lagarith::packet_starts(stream),
        Codec::CineForm => cineform::packet_starts(stream),
        Codec::Cinepak => cinepak::packet_starts(stream),
        Codec::Bink => bink::packet_starts(stream),
        Codec::TrueMotion1 | Codec::TrueMotion2 | Codec::TrueMotion2RealTime => {
            truemotion::packet_starts(stream)
        }
        Codec::Theora | Codec::Vp3 | Codec::Vp4 => theora::packet_starts(stream),
        Codec::Vp7 => vp7::packet_starts(stream),
        Codec::Vp5 | Codec::Vp6 | Codec::Vp6Flash | Codec::Vp6FlashAlpha => {
            vp6::packet_starts(stream)
        }
        Codec::SorensonSpark
        | Codec::RealVideo1
        | Codec::RealVideo2
        | Codec::RealVideo3
        | Codec::RealVideo4
        | Codec::RealVideo6 => match stream.is_empty() {
            true => Vec::new(),
            false => vec![0],
        },
    }
    .into_iter()
    .peekable();
    std::iter::from_fn(move || {
        let start = starts.next()?;
        let end = starts.peek().copied().unwrap_or(stream.len());
        Some(&stream[start..end])
    })
}

/// Groups sections: a packet starts with the first header after a picture.
/// `is_header` tells what can come before a picture, and `is_picture` what
/// starts one.
pub(crate) fn starts_before_pictures(
    stream: &[u8],
    is_header: impl Fn(u8) -> bool,
    is_picture: impl Fn(u8) -> bool,
) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut has_picture = true;
    for section in crate::startcode::sections(stream) {
        let is_picture = is_picture(section.code);
        if has_picture && (is_picture || is_header(section.code)) {
            starts.push(section.start);
            has_picture = false;
        }
        has_picture |= is_picture;
    }
    starts
}
