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
    Apv "random-3.apv"
    Apv "random-10.apv"
    Apv "random-13.apv"
    Apv "random-30.apv"
    Apv "random-60.apv"
    Apv "random-66.apv"
    Apv "random-67.apv"
    Apv "random-76.apv"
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
    // I pictures of the second kind.
    Vc1 "random-2.x8.rcv"
    Vc1 "random-8.x8.rcv"
    MotionJpeg "frames.mjpeg"
    MotionJpeg "random-0.mjpeg"
    MotionJpeg "random-3.mjpeg"
    MotionJpeg "random-10.mjpeg"
    MotionJpeg "random-12.mjpeg"
    MotionJpeg "random-20.mjpeg"
    // Two fields in each packet.
    MotionJpeg "random-3.mjpeg.avi"
    MotionJpeg "random-10.mjpeg.avi"
    MotionJpeg "random-38.mjpeg.avi"
    Sp5x "random-173.sp5x.avi"
    Sp5x "random-86.sp5x.avi"
    Amv "random-6.amv.avi"
    Amv "random-295.amv.avi"
    MotionJpegB "random-6.mjpegb.avi"
    MotionJpegB "random-223.mjpegb.avi"
    MxPeg "random-86.mxpeg.avi"
    MxPeg "random-337.mxpeg.avi"
    JpegLs "random-391.jpegls.avi"
    JpegLs "random-18.jpegls.avi"
    JpegLs "random-241.jpegls.avi"
    JpegLs "random-267.jpegls.avi"
    JpegLs "random-294.jpegls.avi"
    JpegLs "random-317.jpegls.avi"
    JpegLs "mixed.jls"
    AsusV1 "random-5.asv1.avi"
    AsusV1 "random-138.asv1.avi"
    AsusV2 "random-138.asv2.avi"
    AsusV2 "random-156.asv2.avi"
    AtiVcr1 "random-97.vcr1.avi"
    Aura1 "random-97.aura.avi"
    Aura2 "random-97.aura2.avi"
    ProSumer "random-54.prosumer.avi"
    AccuPak "random-97.cljr.avi"
    Cpia "random-168.cpia.avi"
    Cpia "random-54.cpia.avi"
    CreativeYuv "random-97.cyuv.avi"
    Mimic "random-96.mimic.avi"
    VideoXl "random-97.xl.avi"
    Winnov "random-129.wnv1.avi"
    NuppelVideo "random-125.nuv.avi"
    NuppelVideo "random-175.nuv.avi"
    NuppelVideo "random-227.rjpg.avi"
    NuppelVideo "random-325.rjpg.avi"
    AutodeskRle "random-27.aasc.avi"
    Arbc "random-4.arbc.avi"
    DeluxePaint "random-23.anm.avi"
    ClearVideo "random-1.clearvideo.avi"
    ClearVideo "random-12.clearvideo.avi"
    ClearVideo "random-31.clearvideo.avi"
    Escape124 "random-31.escape124.avi"
    Escape130 "random-31.escape130.avi"
    UltiMotion "random-38.ultimotion.avi"
    Kmvc "random-19.kmvc.avi"
    Kmvc "random-32.kmvc.avi"
    Lead "random-15.lead.avi"
    Lead "random-32.lead.avi"
    Lead "random-3.lead.avi"
    MidiVid "random-21.mvdv.avi"
    MidiVid "random-38.mvdv.avi"
    MidiVid3 "random-1.mv30.avi"
    MidiVid3 "random-6.mv30.avi"
    MidiVidArchive "random-7.mvha.avi"
    MidiVidArchive "random-6.mvha.avi"
    MotionPixels "random-27.motionpixels.avi"
    MotionPixels "random-21.motionpixels.avi"
    Qpeg "random-15.qpeg.avi"
    RivaTuner "random-4.rtv1.avi"
    Vqc "random-27.vqc.avi"
    FmScreen "random-30.fmvc.avi"
    LeadScreen "random-6.lscr.avi"
    Mandsoft "random-5.mscc.avi"
    MatchWare "random-3.mwsc.avi"
    RemotelyAnywhere "random-6.rasc.avi"
    RemotelyAnywhere "random-4.rasc.avi"
    RemotelyAnywhere "random-23.rasc.avi"
    Rsupport "random-10.rscc.avi"
    Rsupport "random-32.rscc.avi"
    Rsupport "random-17.rscc.avi"
    ScreenRecorderGold "random-5.srgc.avi"
    ScreenRecorderGold "random-24.srgc.avi"
    ScreenRecorderGold "random-11.srgc.avi"
    Screenpresso "random-14.screenpresso.avi"
    VMware "random-35.vmnc.avi"
    VMware "random-32.vmnc.avi"
    WinCam "random-28.wcmv.avi"
    WinCam "random-24.wcmv.avi"
    Tdsc "random-20.tdsc.avi"
    Tdsc "random-32.tdsc.avi"
    Tdsc "random-41.tdsc.avi"
    ScreenPressor "random-28.scpr.avi"
    ScreenPressor "random-33.scpr.avi"
    ScreenPressor "random-40.scpr.avi"
    Mirillis "random-5.fic.avi"
    Mirillis "random-45.fic.avi"
    Mirillis "random-29.fic.avi"
    Go2Meeting "random-18.g2m.avi"
    Go2Meeting "random-31.g2m.avi"
    Go2Meeting "random-17.g2m.avi"
    Go2Meeting "random-22.g2m.avi"
    Go2Meeting "random-6.g2m.avi"
    Dnxhd "frames.dnxhr"
    Dnxhd "random-1.dnxhr"
    Dnxhd "random-4.dnxhr"
    Dnxhd "random-14.dnxhr"
    Dnxhd "random-16.dnxhr"
    Dnxhd "random-32.dnxhr"
    Dnxhd "random-3.hqx.dnxhr"
    Dnxhd "random-6.hqx.dnxhr"
    Dv "525.dv"
    Dv "625.dv"
    Dv "720p.dv"
    Ffv1 "frames.ffv1.avi"
    Ffv1 "random-1.ffv1.avi"
    Ffv1 "random-3.ffv1.avi"
    Ffv1 "random-4.ffv1.avi"
    Ffv1 "random-8.ffv1.avi"
    Ffv1 "random-10.ffv1.avi"
    Ffv1 "random-14.ffv1.avi"
    Ffv1 "random-19.ffv1.avi"
    Ffv1 "random-23.ffv1.avi"
    Ffv1 "random-28.ffv1.avi"
    Ffv1 "random-31.ffv1.avi"
    Ffv1 "random-34.ffv1.avi"
    Ffv1 "random-64.v2.ffv1.avi"
    Ffv1 "random-89.v2.ffv1.avi"
    Ffv1 "random-116.v2.ffv1.avi"
    Ffv1 "random-118.v2.ffv1.avi"
    Ffv1 "random-128.v2.ffv1.avi"
    Flic "random-484.flic.avi"
    Flic "random-2713.flic.avi"
    Flic "random-1199.flic.avi"
    Flic "random-3800.flic.avi"
    Flic "random-1876.flic.avi"
    Roq "random-1319.roq.avi"
    Roq "random-1853.roq.avi"
    IdCin "random-2355.cin.avi"
    CamStudio "random-1809.camstudio.avi"
    CamStudio "random-1860.camstudio.avi"
    CamStudio "random-1612.camstudio.avi"
    Tscc "random-3056.tscc.avi"
    Tscc "random-2580.tscc.avi"
    Tscc "random-2171.tscc.avi"
    Tscc "random-2626.tscc.avi"
    Tscc "random-1650.tscc.avi"
    Tscc "random-2021.tscc.avi"
    Tscc "random-2079.tscc.avi"
    Tscc "random-2056.tscc.avi"
    Tscc2 "random-3057.tscc2.avi"
    Tscc2 "random-2624.tscc2.avi"
    Tscc2 "random-1094.tscc2.avi"
    Tscc2 "random-3027.tscc2.avi"
    Mss1 "random-112.mss1.avi"
    Mss1 "random-186.mss1.avi"
    Mss1 "random-476.mss1.avi"
    Mss2 "random-366.mss2.avi"
    Mss2 "random-192.mss2.avi"
    Mss2 "random-142.mss2.avi"
    Mss2 "random-275.mss2.avi"
    Mss2 "random-202.mss2.avi"
    Mss2 "random-234.mss2.avi"
    Mss2 "random-153.mss2.avi"
    Msa1 "random-467.msa1.avi"
    Msa1 "random-226.msa1.avi"
    Msa1 "random-428.msa1.avi"
    Mts2 "random-466.mts2.avi"
    Mts2 "random-463.mts2.avi"
    Mts2 "random-380.mts2.avi"
    AppleIntermediate "random-2.icod.avi"
    AppleIntermediate "random-54.icod.avi"
    AppleIntermediate "random-78.icod.avi"
    Pixlet "random-78.pxlt.avi"
    Pixlet "random-126.pxlt.avi"
    CanopusHq "random-15.cuvc.avi"
    CanopusHq "random-235.cuvc.avi"
    CanopusHq "random-96.hqa.avi"
    CanopusHq "random-49.hqa.avi"
    CanopusHqx "random-170.chqx.avi"
    CanopusHqx "random-276.chqx.avi"
    CanopusHqx "random-178.chqx.avi"
    CanopusHqx "random-146.chqx.avi"
    Hap "random-26.hap.avi"
    Hap "random-69.hap.avi"
    Hap "random-23.hap.avi"
    Hap "random-12.hap.avi"
    Hap "random-0.hap.avi"
    Dxv "random-27.dxv.avi"
    Dxv "random-127.dxv.avi"
    Dxv "random-55.dxv.avi"
    Dxv "random-41.dxv.avi"
    Dxv "random-67.dxv.avi"
    Dxv "random-105.dxv.avi"
    NotchLc "random-12.nlc1.avi"
    NotchLc "random-74.nlc1.avi"
    NotchLc "random-25.nlc1.avi"
    SpeedHq "random-135.shq.avi"
    SpeedHq "random-14.shq.avi"
    SpeedHq "random-82.shq.avi"
    SpeedHq "random-37.shq.avi"
    SpeedHq "random-94.shq.avi"
    SpeedHq "random-113.shq.avi"
    SpeedHq "random-32.shq.avi"
    SpeedHq "random-29.shq.avi"
    SpeedHq "random-127.shq.avi"
    Vmix "random-48.vmx1.avi"
    Vmix "random-43.vmx1.avi"
    Media100 "random-139.dtpa.avi"
    Media100 "random-27.dtpa.avi"
    EaCmv "random-57.cmv.avi"
    EaCmv "random-139.cmv.avi"
    EaTgv "random-57.tgv.avi"
    EaTgv "random-97.tgv.avi"
    EaTgq "random-0.tgq.avi"
    EaTgq "random-193.tgq.avi"
    EaTqi "random-184.tqi.avi"
    EaTqi "random-172.tqi.avi"
    EaMad "random-54.mad.avi"
    EaMad "random-6.mad.avi"
    XanWc4 "random-121.xan_wc4.avi"
    Hnm4 "random-116.hnm4video.avi"
    Hnm4 "random-165.hnm4video.avi"
    WestwoodVqa "random-88.vqavideo.avi"
    WestwoodVqa "random-173.vqavideo.avi"
    WestwoodVqa "random-194.vqavideo.avi"
    WestwoodVqa "random-151.vqavideo.avi"
    SierraVmd "random-142.vmdvideo.avi"
    XanWc3 "random-4.xan_wc3.avi"
    InterplayC93 "random-77.c93.avi"
    LucasArtsSmush "random-227.sanm.avi"
    LucasArtsSmush "random-63.sanm.avi"
    LucasArtsSmush "random-119.sanm.avi"
    LucasArtsSmush "random-128.sanm.avi"
    LucasArtsSmush "random-245.sanm.avi"
    LucasArtsSmush "random-58.sanm.avi"
    LucasArtsSmush "random-80.sanm.avi"
    InterplayMve "random-143.interplayvideo.avi"
    InterplayMve "random-135.interplayvideo.avi"
    InterplayMve "random-53.interplayvideo.avi"
    FourXMovie "random-14.4xm.avi"
    FourXMovie "random-190.4xm.avi"
    FourXMovie "random-249.4xm.avi"
    Zmbv "random-2378.zmbv.avi"
    Zmbv "random-2053.zmbv.avi"
    Zmbv "random-2547.zmbv.avi"
    FlashScreen1 "random-2815.screen1.avi"
    FlashScreen2 "random-1810.screen2.avi"
    Fraps "random-33.fraps.avi"
    Fraps "random-34.fraps.avi"
    Fraps "random-88.fraps.avi"
    Fraps "random-129.fraps.avi"
    Fraps "random-145.fraps.avi"
    Dxtory "random-1.dxtory.avi"
    Dxtory "random-28.dxtory.avi"
    Dxtory "random-47.dxtory.avi"
    Dxtory "random-79.dxtory.avi"
    Dxtory "random-115.dxtory.avi"
    Dxtory "random-126.dxtory.avi"
    CanopusLossless "random-1513.canopus.avi"
    CanopusLossless "random-2027.canopus.avi"
    CanopusLossless "random-1175.canopus.avi"
    Loco "random-1590.loco.avi"
    Loco "random-1860.loco.avi"
    Loco "random-2481.loco.avi"
    Loco "random-1706.loco.avi"
    Loco "random-2415.loco.avi"
    LclMszh "random-1325.mszh.avi"
    LclMszh "random-1884.mszh.avi"
    LclMszh "random-1492.mszh.avi"
    LclMszh "random-2469.mszh.avi"
    LclMszh "random-1238.mszh.avi"
    LclMszh "random-2102.mszh.avi"
    LclMszh "random-1080.mszh.avi"
    LclMszh "random-1777.mszh.avi"
    LclZlib "random-2481.zlib.avi"
    LclZlib "random-1013.zlib.avi"
    LclZlib "random-2461.zlib.avi"
    LclZlib "random-1165.zlib.avi"
    LclZlib "random-2288.zlib.avi"
    LclZlib "random-1147.zlib.avi"
    LclZlib "random-1109.zlib.avi"
    LclZlib "random-1858.zlib.avi"
    Vble "random-2344.vble.avi"
    Ylc "random-1521.ylc.avi"
    Smacker "random-4725.smacker.avi"
    Smacker "random-424.smacker.avi"
    Smacker "random-3363.smacker.avi"
    Smacker "random-729.smacker.avi"
    Bink "random-582.bink.avi"
    Bink "random-1902.bink.avi"
    Bink "random-758.bink.avi"
    Bink "random-1669.bink.avi"
    Bink "random-1676.bink.avi"
    Bink "random-356.bink.avi"
    Bink "random-1211.bink.avi"
    Bink "random-1864.bink.avi"
    Bink "random-319.bink.avi"
    Bink "random-1635.bink.avi"
    Bink "random-84.bink.avi"
    Bink "random-1542.bink.avi"
    TrueMotion1 "random-59.truemotion1.avi"
    TrueMotion1 "random-77.truemotion1.avi"
    TrueMotion1 "random-142.truemotion1.avi"
    TrueMotion1 "random-33.truemotion1.avi"
    TrueMotion2 "random-285.truemotion2.avi"
    TrueMotion2 "random-179.truemotion2.avi"
    TrueMotion2 "random-10.truemotion2.avi"
    TrueMotion2 "random-218.truemotion2.avi"
    TrueMotion2RealTime "random-112.truemotion2rt.avi"
    TrueMotion2RealTime "random-6.truemotion2rt.avi"
    TrueMotion2RealTime "random-252.truemotion2rt.avi"
    TrueMotion2RealTime "random-270.truemotion2rt.avi"
    H261 "random-791.h261"
    H261 "random-4470.h261"
    H261 "random-4510.h261"
    H261 "random-4565.h261"
    H261 "random-4610.h261"
    H263 "frames.h263"
    H263 "tools.h263"
    H263 "random-2.h263"
    H263 "random-7.h263"
    H263 "random-12.h263"
    H263 "random-17.h263"
    H263 "random-21.h263"
    H263 "random-22.h263"
    H263 "random-8.h263"
    H263 "random-18.h263"
    MsMpeg4V2 "frames.msmpeg4v2.avi"
    MsMpeg4V3 "frames.msmpeg4.avi"
    Wmv1 "frames.wmv1.avi"
    Wmv2 "frames.wmv2.avi"
    MsMpeg4V1 "random-0.msmpeg4.avi"
    MsMpeg4V1 "random-11.msmpeg4.avi"
    MsMpeg4V2 "random-5.msmpeg4.avi"
    MsMpeg4V2 "random-16.msmpeg4.avi"
    MsMpeg4V3 "random-2.msmpeg4.avi"
    MsMpeg4V3 "random-12.msmpeg4.avi"
    Wmv1 "random-4.msmpeg4.avi"
    Wmv1 "random-8.msmpeg4.avi"
    Wmv1 "random-18.msmpeg4.avi"
    Wmv1 "random-19.msmpeg4.avi"
    Wmv1 "random-21.msmpeg4.avi"
    Wmv2 "random-3.msmpeg4.avi"
    Wmv2 "random-9.msmpeg4.avi"
    Wmv2 "random-17.msmpeg4.avi"
    Wmv2 "random-33.msmpeg4.avi"
    Wmv2 "random-49.msmpeg4.avi"
    Wmv2 "random-73.msmpeg4.avi"
    Wmv2 "random-133.msmpeg4.avi"
    SorensonSpark "frames.spark.avi"
    SorensonSpark "random-6.spark.avi"
    SorensonSpark "random-8.spark.avi"
    SorensonSpark "random-10.spark.avi"
    SorensonSpark "random-16.spark.avi"
    SorensonSpark "random-28.spark.avi"
    HuffYuv "frames.huffyuv.avi"
    HuffYuv "random-7.huffyuv.avi"
    HuffYuv "random-11.huffyuv.avi"
    HuffYuv "random-14.huffyuv.avi"
    HuffYuv "random-26.huffyuv.avi"
    HuffYuv "random-30.huffyuv.avi"
    HuffYuv "random-31.huffyuv.avi"
    HuffYuv "random-47.huffyuv.avi"
    HuffYuv "random-21.encoded.huffyuv.avi"
    HuffYuv "random-31.encoded.huffyuv.avi"
    HuffYuv "random-34.encoded.huffyuv.avi"
    HuffYuv "random-38.encoded.huffyuv.avi"
    HuffYuv "random-47.encoded.huffyuv.avi"
    HuffYuv "random-54.encoded.huffyuv.avi"
    UtVideo "frames.utvideo.avi"
    UtVideo "random-2.utvideo.avi"
    UtVideo "random-6.utvideo.avi"
    UtVideo "random-11.utvideo.avi"
    UtVideo "random-13.utvideo.avi"
    UtVideo "random-14.utvideo.avi"
    UtVideo "random-20.utvideo.avi"
    UtVideo "random-25.utvideo.avi"
    UtVideo "random-26.utvideo.avi"
    UtVideo "random-30.utvideo.avi"
    UtVideo "random-31.utvideo.avi"
    UtVideo "random-41.utvideo.avi"
    UtVideo "random-42.utvideo.avi"
    UtVideo "random-2.encoded.utvideo.avi"
    UtVideo "random-13.encoded.utvideo.avi"
    UtVideo "random-23.encoded.utvideo.avi"
    UtVideo "random-50.encoded.utvideo.avi"
    MagicYuv "frames.magicyuv.avi"
    MagicYuv "random-4.magicyuv.avi"
    MagicYuv "random-6.magicyuv.avi"
    MagicYuv "random-7.magicyuv.avi"
    MagicYuv "random-10.magicyuv.avi"
    MagicYuv "random-14.magicyuv.avi"
    MagicYuv "random-15.magicyuv.avi"
    MagicYuv "random-24.magicyuv.avi"
    MagicYuv "random-27.magicyuv.avi"
    MagicYuv "random-28.magicyuv.avi"
    MagicYuv "random-30.magicyuv.avi"
    MagicYuv "random-51.magicyuv.avi"
    MagicYuv "random-13.encoded.magicyuv.avi"
    MagicYuv "random-18.encoded.magicyuv.avi"
    Lagarith "random-2.lagarith.avi"
    Lagarith "random-4.lagarith.avi"
    Lagarith "random-7.lagarith.avi"
    Lagarith "random-12.lagarith.avi"
    Lagarith "random-14.lagarith.avi"
    Lagarith "random-21.lagarith.avi"
    Lagarith "random-27.lagarith.avi"
    Lagarith "random-39.lagarith.avi"
    Lagarith "random-51.lagarith.avi"
    CineForm "frames.cineform.avi"
    CineForm "random-1.cineform.avi"
    CineForm "random-5.cineform.avi"
    CineForm "random-7.cineform.avi"
    CineForm "random-14.cineform.avi"
    CineForm "random-21.cineform.avi"
    CineForm "random-31.cineform.avi"
    CineForm "random-42.cineform.avi"
    CineForm "random-38.encoded.cineform.avi"
    MicrosoftVideo1 "random-6.msvideo1.avi"
    MicrosoftVideo1 "random-12.msvideo1.avi"
    MicrosoftVideo1 "random-34.msvideo1.avi"
    MicrosoftVideo1 "random-35.msvideo1.avi"
    MicrosoftRle "random-12.msrle.avi"
    MicrosoftRle "random-20.msrle.avi"
    MicrosoftRle "random-29.msrle.avi"
    MicrosoftRle "random-31.msrle.avi"
    MicrosoftRle "random-39.msrle.avi"
    QuickTimeAnimation "random-6.qtrle.avi"
    QuickTimeAnimation "random-12.qtrle.avi"
    QuickTimeAnimation "random-14.qtrle.avi"
    QuickTimeAnimation "random-15.qtrle.avi"
    QuickTimeAnimation "random-31.qtrle.avi"
    QuickTimeAnimation "random-33.qtrle.avi"
    QuickTimeAnimation "random-39.qtrle.avi"
    AppleVideo "random-12.rpza.avi"
    AppleVideo "random-15.rpza.avi"
    QuickTimeGraphics "random-29.smc.avi"
    QuickTimeGraphics "random-38.smc.avi"
    QuickTimeGraphics "random-39.smc.avi"
    PlanarRgb "random-12.8bps.avi"
    PlanarRgb "random-31.8bps.avi"
    PlanarRgb "random-35.8bps.avi"
    QuickDraw "random-12.qdraw.avi"
    QuickDraw "random-18.qdraw.avi"
    QuickDraw "random-24.qdraw.avi"
    QuickDraw "random-33.qdraw.avi"
    QuickDraw "random-39.qdraw.avi"
    SorensonVideo1 "frames.svq1.avi"
    SorensonVideo1 "random-4.svq1.avi"
    SorensonVideo1 "random-12.svq1.avi"
    SorensonVideo1 "random-31.svq1.avi"
    SorensonVideo1 "random-32.svq1.avi"
    SorensonVideo3 "random-4.svq3.avi"
    SorensonVideo3 "random-18.svq3.avi"
    SorensonVideo3 "random-22.svq3.avi"
    SorensonVideo3 "random-40.svq3.avi"
    SorensonVideo3 "random-53.svq3.avi"
    Indeo2 "random-25.indeo2.avi"
    Indeo2 "random-38.indeo2.avi"
    Indeo2 "random-42.indeo2.avi"
    Indeo3 "random-1.indeo3.avi"
    Indeo3 "random-7.indeo3.avi"
    Indeo3 "random-14.indeo3.avi"
    Indeo3 "random-15.indeo3.avi"
    Indeo3 "random-54.indeo3.avi"
    Indeo4 "random-1.indeo4.avi"
    Indeo4 "random-2.indeo4.avi"
    Indeo4 "random-5.indeo4.avi"
    Indeo4 "random-19.indeo4.avi"
    Indeo4 "random-24.indeo4.avi"
    Indeo4 "random-37.indeo4.avi"
    Indeo5 "random-0.indeo5.avi"
    Indeo5 "random-10.indeo5.avi"
    Indeo5 "random-13.indeo5.avi"
    Indeo5 "random-14.indeo5.avi"
    Indeo5 "random-24.indeo5.avi"
    Indeo5 "random-27.indeo5.avi"
    RealVideo1 "random-9.real1.avi"
    RealVideo1 "random-14.real1.avi"
    RealVideo1 "random-37.real1.avi"
    RealVideo1 "random-49.real1.avi"
    RealVideo2 "random-5.real2.avi"
    RealVideo2 "random-14.real2.avi"
    RealVideo2 "random-28.real2.avi"
    RealVideo2 "random-36.real2.avi"
    RealVideo2 "random-50.real2.avi"
    RealVideo3 "random-1120.real3.avi"
    RealVideo3 "random-1158.real3.avi"
    RealVideo3 "random-1481.real3.avi"
    RealVideo3 "random-1546.real3.avi"
    RealVideo3 "random-1718.real3.avi"
    RealVideo4 "random-1115.real4.avi"
    RealVideo4 "random-1145.real4.avi"
    RealVideo4 "random-1203.real4.avi"
    RealVideo4 "random-1503.real4.avi"
    RealVideo4 "random-1793.real4.avi"
    RealVideo6 "random-51.real6.avi"
    RealVideo6 "random-21.real6.avi"
    RealVideo6 "random-597.real6.avi"
    RealVideo6 "random-53.real6.avi"
    RealVideo6 "random-85.real6.avi"
    RealVideo6 "random-411.real6.avi"
    RealVideo6 "random-426.real6.avi"
    Cinepak "frames.cinepak.avi"
    Cinepak "random-11.cinepak.avi"
    Cinepak "random-35.cinepak.avi"
    Cinepak "random-36.cinepak.avi"
    Cinepak "random-41.cinepak.avi"
    Cinepak "random-52.cinepak.avi"
    Theora "frames.theora.avi"
    Theora "random-1.theora.avi"
    Theora "random-7.theora.avi"
    Theora "random-13.theora.avi"
    Theora "random-19.theora.avi"
    Theora "random-20.theora.avi"
    Theora "random-29.theora.avi"
    Theora "random-60.theora.avi"
    Vp3 "random-12.vp3.avi"
    Vp3 "random-154.vp3.avi"
    Vp3 "random-278.vp3.avi"
    Vp4 "random-7.vp4.avi"
    Vp4 "random-11.vp4.avi"
    Vp4 "random-29.vp4.avi"
    Vp5 "random-132.vp5.avi"
    Vp5 "random-904.vp5.avi"
    Vp5 "random-1230.vp5.avi"
    Vp5 "random-1518.vp5.avi"
    Vp5 "random-2106.vp5.avi"
    Vp6 "random-107.vp6.avi"
    Vp6 "random-129.vp6.avi"
    Vp6 "random-62.interlaced.vp6.avi"
    Vp6 "random-64.interlaced.vp6.avi"
    Vp7 "random-14.vp7.avi"
    Vp7 "random-504.vp7.avi"
    Vp7 "random-769.vp7.avi"
    Vp7 "random-1129.vp7.avi"
    Vp7 "random-1249.vp7.avi"
    Vp6Flash "random-59.vp6.avi"
    Vp6Flash "random-163.vp6.avi"
    Vp6Flash "random-287.vp6.avi"
    Vp6Flash "random-296.vp6.avi"
    Vp6FlashAlpha "random-156.vp6.avi"
    Vp6FlashAlpha "random-237.vp6.avi"
    Vp6FlashAlpha "random-246.interlaced.vp6.avi"
};

/// These start with a B picture, which cannot be decoded. It tells that there are more of
/// them, so that other pictures wait until they are shown.
#[allow(dead_code)]
pub const B_PICTURES_FIRST: &[Stream] = streams! {
    H263 "random-0.h263"
    H263 "random-4.h263"
    H263 "random-13.h263"
    H263 "random-20.h263"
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

    /// Most formats here have no raw streams either, and Motion JPEG needs the size of the
    /// frame if there are fields.
    fn is_avi(&self) -> bool {
        self.name.ends_with(".avi")
    }

    /// The packets of this stream or of a damaged version.
    pub fn split<'a>(&self, data: &'a [u8]) -> Vec<&'a [u8]> {
        if self.is_avi() {
            let chunks = avi_chunks(data).into_iter();
            let frames = chunks.filter(|(name, _)| name == b"00dc");
            return frames.map(|(_, contents)| contents).collect();
        }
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
        if self.is_avi() {
            let format = self.avi_format();
            let number = |at: usize| u32::from_le_bytes(format[at..at + 4].try_into().unwrap());
            decoder.set_size(number(4) as usize, number(8) as usize);
            decoder.set_bits_per_pixel(u16::from_le_bytes([format[14], format[15]]));
            decoder.set_fourcc(format[16..20].try_into().unwrap());
            decoder.configure(self.config()).unwrap();
        }
        decoder
    }

    /// What goes to [`Decoder::configure`], or the start of the stream if there is nothing.
    #[allow(dead_code)]
    pub fn config(&self) -> &'static [u8] {
        if !self.is_avi() {
            return &self.data[..self.data.len().min(60)];
        }
        // The size does not count the byte that makes it even.
        let format = self.avi_format();
        let size = u32::from_le_bytes(format[..4].try_into().unwrap());
        &format[40..size as usize]
    }

    fn avi_format(&self) -> &'static [u8] {
        let chunks = avi_chunks(self.data);
        chunks.iter().find(|(name, _)| name == b"strf").unwrap().1
    }
}

/// The names and contents of the parts of an AVI file, except those that only have others
/// inside.
fn avi_chunks(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut chunks = Vec::new();
    let mut rest = data.get(12..).unwrap_or_default();
    while let Some((header, contents)) = rest.split_first_chunk::<8>() {
        let [a, b, c, d, size @ ..] = *header;
        let name = [a, b, c, d];
        if &name == b"LIST" {
            rest = contents.get(4..).unwrap_or_default();
            continue;
        }
        let size = u32::from_le_bytes(size) as usize;
        chunks.push((name, &contents[..size.min(contents.len())]));
        rest = contents.get(size.next_multiple_of(2)..).unwrap_or_default();
    }
    chunks
}
