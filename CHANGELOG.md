# Changelog

Versions follow [Semantic Versioning](https://semver.org).

## 2.0.0 (2027-01-02)

For programs that used 1.0.0: `Codec::from_fourcc` gives `Codec::JpegLs` for `MJLS`, which was
`Codec::MotionJpeg`. Nothing else that was there has another name or is gone.

- New formats: MagicYUV (`Codec::MagicYuv`), Lagarith (`Codec::Lagarith`), CineForm HD and RAW
  (`Codec::CineForm`), ProRes RAW (`Codec::ProResRaw`), Canopus HQ and HQA (`Codec::CanopusHq`),
  Canopus HQX (`Codec::CanopusHqx`), Hap (`Codec::Hap`), DXV (`Codec::Dxv`), NotchLC
  (`Codec::NotchLc`), NewTek SpeedHQ (`Codec::SpeedHq`), vMix Video (`Codec::Vmix`), Media 100
  (`Codec::Media100`), JPEG-LS (`Codec::JpegLs`), JPEG 2000 with HTJ2K (`Codec::Jpeg2000`), JPEG
  XS (`Codec::JpegXs`), Dirac and VC-2 (`Codec::Dirac`), the formats of consoles THP
  (`Codec::Thp`), PlayStation MDEC (`Codec::Mdec`), PlayStation 2 IPU (`Codec::Ipu`), MobiClip
  (`Codec::MobiClip`) and Digital Pictures SGA (`Codec::Sga`), formats that only a few games
  have (`Codec::AlgMm`, `Codec::ArgonautVideo`, `Codec::GameAvs`, `Codec::BeamVb`,
  `Codec::BethesdaVid`, `Codec::Bfi`, `Codec::Jv`, `Codec::Dfa`, `Codec::DelphineCin`,
  `Codec::Bmv`, `Codec::Dxa`, `Codec::GremlinGdv`, `Codec::AmazingStudioPaf`,
  `Codec::PsygnosisYop`, `Codec::Rl2`, `Codec::SimbiosisImx` and `Codec::TiertexSeq`), Commodore
  CDXL (`Codec::CommodoreCdxl`), IFF ANIM and ILBM (`Codec::AmigaIff`), 8088flex TMV
  (`Codec::Tmv`), CD Graphics (`Codec::CdGraphics`), CDToons (`Codec::CdToons`), Kega Game Video
  (`Codec::KegaGameVideo`), SGI RLE (`Codec::SgiRle`) and SGI Motion Video Compressor 1 and 2
  (`Codec::SgiMvc1`, `Codec::SgiMvc2`), Infinity IMM4 (`Codec::Imm4`), Intel H.263
  (`Codec::IntelH263`), HuffYUV MT (`Codec::HuffYuvMt`), Snow (`Codec::Snow`), AVS1
  (`Codec::Avs1`), AVS2 (`Codec::Avs2`), AVS3 (`Codec::Avs3`), EVC with its Baseline and Main
  profiles (`Codec::Evc`), uncompressed video in about a hundred layouts
  (`Codec::Uncompressed`), TARGA CineWave (`Codec::CineWave`), Avid DNxUncompressed
  (`Codec::DnxUncompressed`), frames that are PNG (`Codec::Png`), TIFF (`Codec::Tiff`), Targa
  (`Codec::Targa`), BMP (`Codec::Bmp`) or DPX images (`Codec::Dpx`), Motion JPEG B
  (`Codec::MotionJpegB`), SP5X (`Codec::Sp5x`), AMV (`Codec::Amv`), Sigmatel Motion Video
  (`Codec::SigmatelJpeg`), MxPEG (`Codec::MxPeg`), ASUS V1 and V2 (`Codec::AsusV1`,
  `Codec::AsusV2`), ATI VCR1 (`Codec::AtiVcr1`), Auravision Aura 1 and 2 (`Codec::Aura1`,
  `Codec::Aura2`), Brooktree ProSumer (`Codec::ProSumer`), Cirrus Logic AccuPak
  (`Codec::AccuPak`), CPiA (`Codec::Cpia`), Creative YUV (`Codec::CreativeYuv`), Mimic
  (`Codec::Mimic`), Miro VideoXL (`Codec::VideoXl`), NuppelVideo (`Codec::NuppelVideo`), Winnov
  WNV1 (`Codec::Winnov`), Autodesk RLE (`Codec::AutodeskRle`), ARBC (`Codec::Arbc`), ClearVideo
  (`Codec::ClearVideo`), Deluxe Paint ANM (`Codec::DeluxePaint`), Escape 124 and 130
  (`Codec::Escape124`, `Codec::Escape130`), IBM UltiMotion (`Codec::UltiMotion`), KMVC
  (`Codec::Kmvc`), LEAD MCMP (`Codec::Lead`), MidiVid VQ, 3.0 and Archive (`Codec::MidiVid`,
  `Codec::MidiVid3`, `Codec::MidiVidArchive`), Motion Pixels (`Codec::MotionPixels`), QPEG
  (`Codec::Qpeg`), RivaTuner Video (`Codec::RivaTuner`), ViewQuest VQC (`Codec::Vqc`), FM Screen
  Capture (`Codec::FmScreen`), LEAD Screen Capture (`Codec::LeadScreen`), Mandsoft
  (`Codec::Mandsoft`), MatchWare (`Codec::MatchWare`), RemotelyAnywhere
  (`Codec::RemotelyAnywhere`), Rsupport (`Codec::Rsupport`), Screen Recorder Gold
  (`Codec::ScreenRecorderGold`), Screenpresso (`Codec::Screenpresso`), VMware (`Codec::VMware`),
  WinCAM (`Codec::WinCam`), Go2Meeting (`Codec::Go2Meeting`), Mirillis FIC (`Codec::Mirillis`),
  ScreenPressor (`Codec::ScreenPressor`), TDSC (`Codec::Tdsc`), Apple Intermediate Codec
  (`Codec::AppleIntermediate`), Apple Pixlet (`Codec::Pixlet`), APV (`Codec::Apv`), Microsoft
  Video 1 (`Codec::MicrosoftVideo1`), Microsoft RLE (`Codec::MicrosoftRle`), and from QuickTime
  Animation (`Codec::QuickTimeAnimation`), Graphics (`Codec::QuickTimeGraphics`), Apple Video
  (`Codec::AppleVideo`), Planar RGB (`Codec::PlanarRgb`), QuickDraw (`Codec::QuickDraw`),
  Sorenson Video 1 and 3 (`Codec::SorensonVideo1`, `Codec::SorensonVideo3`), Indeo 2 to 5
  (`Codec::Indeo2`, `Codec::Indeo3`, `Codec::Indeo4`, `Codec::Indeo5`), RealVideo 1 to 4 and 6
  (`Codec::RealVideo1`, `Codec::RealVideo2`, `Codec::RealVideo3`, `Codec::RealVideo4`,
  `Codec::RealVideo6`), VP4 (`Codec::Vp4`), VP5 (`Codec::Vp5`), VP7 (`Codec::Vp7`), H.261
  (`Codec::H261`), FLIC (`Codec::Flic`), id RoQ (`Codec::Roq`), id CIN (`Codec::IdCin`), the
  formats of Electronic Arts (`Codec::EaCmv`, `Codec::EaTgv`, `Codec::EaTgq`, `Codec::EaTqi`,
  `Codec::EaMad`), Interplay C93 (`Codec::InterplayC93`), Westwood VQA (`Codec::WestwoodVqa`),
  Xan (`Codec::XanWc3`, `Codec::XanWc4`), Sierra VMD (`Codec::SierraVmd`), HNM 4
  (`Codec::Hnm4`), Interplay MVE (`Codec::InterplayMve`), LucasArts SMUSH
  (`Codec::LucasArtsSmush`), 4X Movie (`Codec::FourXMovie`), Flash Screen Video 1 and 2
  (`Codec::FlashScreen1`, `Codec::FlashScreen2`), CamStudio (`Codec::CamStudio`), TSCC and TSCC2
  (`Codec::Tscc`, `Codec::Tscc2`), MSS1 and MSS2 (`Codec::Mss1`, `Codec::Mss2`), MSA1
  (`Codec::Msa1`), MTS2 (`Codec::Mts2`), ZMBV (`Codec::Zmbv`), Smacker (`Codec::Smacker`), Bink
  1 (`Codec::Bink`), Fraps (`Codec::Fraps`), Dxtory (`Codec::Dxtory`), Canopus Lossless
  (`Codec::CanopusLossless`), LCL (`Codec::LclMszh`, `Codec::LclZlib`), LOCO (`Codec::Loco`),
  ZeroCodec (`Codec::ZeroCodec`), Amuse Graphics Movie (`Codec::AmuseGraphics`), Playdate PDV
  (`Codec::PlaydateVideo`), VBLE (`Codec::Vble`), YLC (`Codec::Ylc`), and TrueMotion 1, 2 and 2
  Real Time (`Codec::TrueMotion1`, `Codec::TrueMotion2`, `Codec::TrueMotion2RealTime`).
- `Decoder::set_key_frame` takes whether the container says that a packet is a key frame. Only
  ZeroCodec, Amuse Graphics Movie, Playdate PDV and CorePNG need it.
- `Frame::sensor` tells which color each sample has in video with the samples of a camera's sensor.
  `SensorPattern` and `SensorColor` are for this.
- `Enhancer` adds the details of LCEVC to frames of another decoder. `Frame::from_planes` and
  `Frame::from_planes_16` make such frames.
- Motion JPEG can have 12 bits, arithmetic coding, four components, or no losses with 2 to 16
  bits.
- WMV3 and VC-1 can be Windows Media Image (`WMVP` and `WVP2`).
- MPEG-4 can have the Simple Studio profile, with 10 bits, 4:2:2, 4:4:4 or RGB.
- A `NOTICE` file names the project and credits the outside sources. The copyright lines in the
  license files say "xzpy". The license is the same as before.

## 1.0.0 (2026-12-28)

The first release. One interface decodes MPEG-1, MPEG-2, MPEG-4 Part 2, Microsoft MPEG-4, WMV1,
WMV2, WMV3 and VC-1, H.263, Sorenson Spark, ProRes, Motion JPEG, DNxHD and DNxHR, DV, FFV1,
HuffYUV and FFVHUFF, Ut Video, Theora, VP3, VP6 and Cinepak. The README tells what is
supported of each.

For programs that used the repository before:

- `Color::full_range` is an `Option`, and `None` if the video does not tell. Before, that looked
  like video that uses only a part of the values.
- `Decoder::set_decoding_times` is new. AVI files with B frames need it, because their times are
  in the order of the packets.
- `Frame::rows` and `Frame::rows_16` return `None` for planes that do not exist, which was a
  panic. `Frame::plane_size` and `Frame::bit_depth` return zeros.
- ProRes from MKV files works. They leave out the first eight bytes of each frame.
- WMV2 with a huge size, as from a damaged file, gives an error. It used to end the program,
  because there was not enough memory.
- H.263 with long vectors reads some of them in another way if they do not change, as FFmpeg does.
  This matters only for vectors of more than 31.5 samples.
- DNxHR with 4:2:0 gives an error, as it is not supported. It used to be read as 4:2:2.
