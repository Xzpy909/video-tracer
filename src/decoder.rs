//! The decoder that programs use, which is the same for all formats.

use crate::amuse;
use crate::apple;
use crate::apv;
use crate::avs;
use crate::avs2;
use crate::avs3;
use crate::bink;
use crate::canopus;
use crate::capture;
use crate::cineform;
use crate::cinepak;
use crate::codec::Codec;
use crate::console;
use crate::dirac;
use crate::dnxhd;
use crate::dv;
use crate::error::Result;
use crate::evc;
use crate::ffv1;
use crate::frame::Frame;
use crate::h261;
use crate::h263::{self, Variant};
use crate::huffyuv;
use crate::indeo2;
use crate::indeo3;
use crate::indeo5;
use crate::jpeg2000;
use crate::jpegls;
use crate::jpegxs;
use crate::lagarith;
use crate::live;
use crate::lossless;
use crate::lossless::canopus::Canopus;
use crate::lossless::changes::Changes;
use crate::lossless::lcl::Lcl;
use crate::lossless::loco::Loco;
use crate::lossless::vble::Vble;
use crate::lossless::ylc::Ylc;
use crate::magicyuv;
use crate::mjpeg;
use crate::mpeg2;
use crate::mpeg4;
use crate::msmpeg4::{self, Version};
use crate::old::{
    self,
    animation::Animation,
    apple_video::AppleVideo,
    flash_screen,
    graphics::Graphics,
    home,
    microsoft_rle::MicrosoftRle,
    microsoft_video::MicrosoftVideo,
    planar::Planar,
    titles::{self, Player},
    tscc::Tscc,
};
use crate::output::Output;
use crate::prores;
use crate::rv40;
use crate::rv60;
use crate::snow;
use crate::still;
use crate::svq1;
use crate::svq3;
use crate::theora;
use crate::truemotion;
use crate::uncompressed;
use crate::utvideo;
use crate::vc1;
use crate::vp6::{self, Container};
use crate::vp7;

/// What each format has to do.
pub(crate) trait Format: Send {
    /// Takes the size in the container. Only some formats need it.
    fn set_size(&mut self, _width: usize, _height: usize) {}

    /// Takes the name of the format in the container. It can tell which encoder made
    /// the video.
    fn set_fourcc(&mut self, _fourcc: [u8; 4]) {}

    /// Takes the number of bits for a pixel in the container.
    fn set_bits_per_pixel(&mut self, _bits: u16) {}

    /// Takes whether the container says that the next packet has a key frame. Most formats know it
    /// themselves.
    fn set_key_frame(&mut self, _is_key: bool) {}

    /// Takes the headers that a container stores apart from the packets.
    fn configure(&mut self, config: &[u8]) -> Result<()>;

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()>;

    /// Gives out what is not finished yet.
    fn finish(&mut self, _output: &mut Output) {}

    /// Forgets all frames, but no headers.
    fn reset(&mut self);
}

/// Decodes a video.
///
/// 1. If the container has headers for the decoder, give them to
///    [`configure`](Self::configure), and the size to
///    [`set_size`](Self::set_size).
/// 2. Give each packet to [`decode`](Self::decode), and take frames with
///    [`next_frame`](Self::next_frame) until there is none.
/// 3. At the end, call [`flush`](Self::flush) and take the last frames.
pub struct Decoder {
    format: Box<dyn Format>,
    codec: Codec,
    output: Output,
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder")
            .field("codec", &self.codec)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decoder that works on the thread that calls it.
    pub fn new(codec: Codec) -> Decoder {
        Decoder::with_threads(codec, 1)
    }

    /// A decoder that uses up to this many threads, with the same result.
    pub fn with_threads(codec: Codec, threads: usize) -> Decoder {
        let format: Box<dyn Format> = match codec {
            Codec::MicrosoftVideo1 => Box::new(old::Decoder::<MicrosoftVideo>::default()),
            Codec::Flic => Box::<old::flic::Decoder>::default(),
            Codec::Fraps => Box::new(old::fraps::Decoder::new(threads)),
            Codec::Dxtory => Box::<old::dxtory::Decoder>::default(),
            Codec::CanopusHq => Box::new(canopus::hq::Decoder::new(threads)),
            Codec::CanopusHqx => Box::new(canopus::hqx::Decoder::new(threads)),
            Codec::Hap => Box::new(live::hap::Decoder::new(threads)),
            Codec::Dxv => Box::new(live::dxv::Decoder::new(threads)),
            Codec::NotchLc => Box::new(live::notchlc::Decoder::new(threads)),
            Codec::SpeedHq => Box::new(live::speedhq::Decoder::new(threads)),
            Codec::Vmix => Box::new(live::vmix::Decoder::new(threads)),
            Codec::Media100 => Box::new(mjpeg::media100::Decoder::new()),
            Codec::CanopusLossless => Box::<lossless::Decoder<Canopus>>::default(),
            Codec::LclMszh => Box::<lossless::Decoder<Lcl<false>>>::default(),
            Codec::LclZlib => Box::<lossless::Decoder<Lcl<true>>>::default(),
            Codec::ZeroCodec => Box::<Changes<false>>::default(),
            Codec::PlaydateVideo => Box::<Changes<true>>::default(),
            Codec::AmuseGraphics => Box::<amuse::Decoder>::default(),
            Codec::Loco => Box::<lossless::Decoder<Loco>>::default(),
            Codec::Vble => Box::<lossless::Decoder<Vble>>::default(),
            Codec::Ylc => Box::<lossless::Decoder<Ylc>>::default(),
            Codec::Smacker => Box::<old::smacker::Decoder>::default(),
            Codec::CamStudio => Box::<old::camstudio::Decoder>::default(),
            Codec::Tscc => Box::new(old::Decoder::<Tscc>::default()),
            Codec::Tscc2 => Box::<old::tscc2::Decoder>::default(),
            Codec::Mss1 => Box::<old::mss::Decoder1>::default(),
            Codec::Mss2 => Box::<old::mss::Decoder2>::default(),
            Codec::Msa1 => Box::<old::mss::DecoderMsa1>::default(),
            Codec::Mts2 => Box::<old::mss::DecoderMts2>::default(),
            Codec::Zmbv => Box::<old::zmbv::Decoder>::default(),
            Codec::FlashScreen1 => Box::new(flash_screen::Decoder::new(flash_screen::Version::One)),
            Codec::FlashScreen2 => Box::new(flash_screen::Decoder::new(flash_screen::Version::Two)),
            Codec::IdCin => Box::<old::cin::Decoder>::default(),
            Codec::EaCmv => Box::<old::ea::cmv::Decoder>::default(),
            Codec::EaTgv => Box::<old::ea::tgv::Decoder>::default(),
            Codec::EaTgq => Box::<old::ea::tgq::Decoder>::default(),
            Codec::EaMad => Box::<old::ea::mad::Decoder>::default(),
            Codec::EaTqi => Box::<old::ea::tqi::Decoder>::default(),
            Codec::InterplayC93 => Box::<old::games::c93::Decoder>::default(),
            Codec::InterplayMve => Box::<old::games::mve::Decoder>::default(),
            Codec::FourXMovie => Box::<old::games::four_x::Decoder>::default(),
            Codec::LucasArtsSmush => Box::<old::games::smush::Decoder>::default(),
            Codec::WestwoodVqa => Box::<old::games::vqa::Decoder>::default(),
            Codec::XanWc3 => Box::<old::games::xan::Decoder>::default(),
            Codec::XanWc4 => Box::<old::games::xan_yuv::Decoder>::default(),
            Codec::SierraVmd => Box::<old::games::vmd::Decoder>::default(),
            Codec::Hnm4 => Box::<old::games::hnm::Decoder>::default(),
            Codec::Roq => Box::<old::roq::Decoder>::default(),
            Codec::MicrosoftRle => Box::new(old::Decoder::<MicrosoftRle>::default()),
            Codec::QuickTimeAnimation => Box::new(old::Decoder::<Animation>::default()),
            Codec::QuickTimeGraphics => Box::new(old::Decoder::<Graphics>::default()),
            Codec::AppleVideo => Box::new(old::Decoder::<AppleVideo>::default()),
            Codec::PlanarRgb => Box::new(old::Decoder::<Planar>::default()),
            Codec::QuickDraw => Box::new(old::quickdraw::Decoder),
            Codec::Indeo2 => Box::new(indeo2::Decoder::default()),
            Codec::Indeo3 => Box::new(indeo3::Decoder::default()),
            Codec::Indeo4 => Box::new(indeo5::Decoder::new(indeo5::Version::Four)),
            Codec::Indeo5 => Box::new(indeo5::Decoder::new(indeo5::Version::Five)),
            Codec::RealVideo1 => Box::new(h263::Decoder::new(Variant::Real1, threads)),
            Codec::RealVideo2 => Box::new(h263::Decoder::new(Variant::Real2, threads)),
            Codec::RealVideo3 => Box::new(rv40::Decoder::new(rv40::Version::Three)),
            Codec::RealVideo4 => Box::new(rv40::Decoder::new(rv40::Version::Four)),
            Codec::RealVideo6 => Box::<rv60::Decoder>::default(),
            Codec::SorensonVideo1 => Box::new(svq1::Decoder::default()),
            Codec::SorensonVideo3 => Box::new(svq3::Decoder::default()),
            Codec::Apv => Box::new(apv::Decoder::new(threads)),
            Codec::AppleIntermediate => Box::new(apple::intermediate::Decoder::new(threads)),
            Codec::Pixlet => Box::<apple::pixlet::Decoder>::default(),
            Codec::CineForm => Box::new(cineform::Decoder::new(threads)),
            Codec::Cinepak => Box::new(cinepak::Decoder::new()),
            Codec::Dnxhd => Box::new(dnxhd::Decoder::new(threads)),
            Codec::Dv => Box::new(dv::Decoder::new(threads)),
            Codec::Snow => Box::new(snow::Decoder::new()),
            Codec::Ffv1 => Box::new(ffv1::Decoder::new(threads)),
            Codec::H261 => Box::<h261::Decoder>::default(),
            Codec::H263 => Box::new(h263::Decoder::new(Variant::H263, threads)),
            Codec::HuffYuv => Box::new(huffyuv::Decoder::new()),
            Codec::HuffYuvMt => Box::new(huffyuv::Decoder::with_slices()),
            Codec::Lagarith => Box::new(lagarith::Decoder::new(threads)),
            Codec::MagicYuv => Box::new(magicyuv::Decoder::new(threads)),
            Codec::MotionJpeg => Box::new(mjpeg::Decoder::new()),
            Codec::Thp => Box::new(mjpeg::Decoder::thp()),
            Codec::Mdec => Box::new(console::Mdec::default()),
            Codec::Ipu => Box::new(console::Ipu::default()),
            Codec::MobiClip => Box::new(console::MobiClip::default()),
            Codec::Sga => Box::new(old::sga::Sga::new()),
            Codec::AlgMm => Box::new(Player::<titles::mm::Mm>::new()),
            Codec::ArgonautVideo => Box::new(Player::<titles::argonaut::Argonaut>::new()),
            Codec::GameAvs => Box::new(Player::<titles::avs::Avs>::new()),
            Codec::BeamVb => Box::new(Player::<titles::beam::Vb>::new()),
            Codec::BethesdaVid => Box::new(Player::<titles::bethesda::Vid>::new()),
            Codec::Bfi => Box::new(Player::<titles::bfi::Bfi>::new()),
            Codec::Jv => Box::new(Player::<titles::jv::Jv>::new()),
            Codec::Dfa => Box::new(Player::<titles::dfa::Dfa>::new()),
            Codec::DelphineCin => Box::new(Player::<titles::delphine::Cin>::new()),
            Codec::Bmv => Box::new(Player::<titles::bmv::Bmv>::new()),
            Codec::Dxa => Box::new(Player::<titles::dxa::Dxa>::new()),
            Codec::GremlinGdv => Box::new(Player::<titles::gdv::Gdv>::new()),
            Codec::AmazingStudioPaf => Box::new(Player::<titles::paf::Paf>::new()),
            Codec::PsygnosisYop => Box::new(Player::<titles::yop::Yop>::new()),
            Codec::Rl2 => Box::new(Player::<titles::rl2::Rl2>::new()),
            Codec::SimbiosisImx => Box::new(Player::<titles::imx::Imx>::new()),
            Codec::TiertexSeq => Box::new(Player::<titles::tiertex::Seq>::new()),
            Codec::CommodoreCdxl => Box::new(Player::<home::cdxl::Cdxl>::new()),
            Codec::AmigaIff => Box::new(Player::<home::iff::Iff>::new()),
            Codec::Tmv => Box::new(Player::<home::cga::Tmv>::new()),
            Codec::CdGraphics => Box::new(Player::<home::karaoke::CdGraphics>::new()),
            Codec::CdToons => Box::new(Player::<home::toons::Toons>::new()),
            Codec::KegaGameVideo => Box::new(Player::<home::kega::Kega>::new()),
            Codec::SgiRle => Box::new(Player::<home::sgi::SgiRle>::new()),
            Codec::SgiMvc1 => Box::new(Player::<home::sgi::Mvc1>::new()),
            Codec::SgiMvc2 => Box::new(Player::<home::sgi::Mvc2>::new()),
            Codec::AsusV1 => Box::new(capture::Asus::v1()),
            Codec::AsusV2 => Box::new(capture::Asus::v2()),
            Codec::AtiVcr1 => Box::new(capture::Decoder::vcr1()),
            Codec::Aura1 => Box::new(capture::Decoder::aura1()),
            Codec::Aura2 => Box::new(capture::Decoder::aura2()),
            Codec::ProSumer => Box::new(capture::Decoder::prosumer()),
            Codec::AccuPak => Box::new(capture::Decoder::accupak()),
            Codec::Imm4 => Box::<capture::Imm4>::default(),
            Codec::Cpia => Box::new(capture::Cpia::default()),
            Codec::CreativeYuv => Box::new(capture::Decoder::creative_yuv()),
            Codec::Mimic => Box::new(capture::Mimic::new()),
            Codec::VideoXl => Box::new(capture::Decoder::video_xl()),
            Codec::NuppelVideo => Box::new(capture::NuppelVideo::default()),
            Codec::Winnov => Box::new(capture::Decoder::winnov()),
            Codec::AutodeskRle => Box::<old::rare::AutodeskRle>::default(),
            Codec::Arbc => Box::<old::Decoder<old::rare::Arbc>>::default(),
            Codec::DeluxePaint => Box::<old::rare::DeluxePaint>::default(),
            Codec::Escape124 => Box::<old::Decoder<old::rare::Escape124>>::default(),
            Codec::Escape130 => Box::<old::rare::Decoder<old::rare::Escape130>>::default(),
            Codec::UltiMotion => Box::<old::rare::Decoder<old::rare::UltiMotion>>::default(),
            Codec::Kmvc => Box::<old::rare::Kmvc>::default(),
            Codec::Lead => Box::new(old::rare::lead()),
            Codec::MidiVid => Box::<old::rare::Decoder<old::rare::MidiVid>>::default(),
            Codec::Qpeg => Box::<old::Decoder<old::rare::Qpeg>>::default(),
            Codec::RivaTuner => Box::<old::rare::RivaTuner>::default(),
            Codec::ClearVideo => Box::<old::rare::Decoder<old::rare::ClearVideo>>::default(),
            Codec::MidiVid3 => Box::<old::rare::Decoder<old::rare::MidiVid3>>::default(),
            Codec::MidiVidArchive => Box::new(old::rare::midivid_archive()),
            Codec::MotionPixels => Box::<old::rare::MotionPixels>::default(),
            Codec::Vqc => Box::new(old::rare::vqc()),
            Codec::FmScreen => Box::<old::screen::Decoder<old::screen::Fm>>::default(),
            Codec::Go2Meeting => Box::<old::screen::Go2Meeting>::default(),
            Codec::LeadScreen => Box::<old::screen::Decoder<old::screen::Lead>>::default(),
            Codec::Mandsoft => Box::<old::screen::Decoder<old::screen::Mandsoft>>::default(),
            Codec::MatchWare => Box::<old::screen::Decoder<old::screen::MatchWare>>::default(),
            Codec::Mirillis => Box::<old::screen::Mirillis>::default(),
            Codec::RemotelyAnywhere => Box::<old::screen::RemotelyAnywhere>::default(),
            Codec::Rsupport => Box::<old::screen::Decoder<old::screen::Rsupport>>::default(),
            Codec::ScreenRecorderGold => Box::<old::screen::Decoder<old::screen::Gold>>::default(),
            Codec::ScreenPressor => Box::<old::screen::Decoder<old::screen::Pressor>>::default(),
            Codec::Tdsc => Box::<old::screen::Tdsc>::default(),
            Codec::Screenpresso => {
                Box::<old::screen::Decoder<old::screen::Screenpresso>>::default()
            }
            Codec::VMware => Box::<old::screen::Decoder<old::screen::VMware>>::default(),
            Codec::WinCam => Box::<old::screen::Decoder<old::screen::WinCam>>::default(),
            Codec::JpegLs => Box::new(jpegls::Decoder),
            Codec::Dirac => Box::new(dirac::Decoder::new(threads)),
            Codec::Jpeg2000 => Box::new(jpeg2000::Decoder::new(threads)),
            Codec::JpegXs => Box::new(jpegxs::Decoder::new(threads)),
            Codec::MotionJpegB => Box::new(mjpeg::format_b::Decoder::new()),
            Codec::SigmatelJpeg => Box::new(mjpeg::stacked::Decoder::new()),
            Codec::Sp5x => Box::new(mjpeg::bare::Decoder::new(false)),
            Codec::Amv => Box::new(mjpeg::bare::Decoder::new(true)),
            Codec::MxPeg => Box::new(mjpeg::mxpeg::Decoder::new()),
            Codec::Avs1 => Box::new(avs::Decoder::new()),
            Codec::Avs2 => Box::new(avs2::Decoder::new(threads)),
            Codec::Avs3 => Box::new(avs3::Decoder::new(threads)),
            Codec::Evc => Box::new(evc::Decoder::new()),
            Codec::Mpeg2 => Box::new(mpeg2::Decoder::new(threads)),
            Codec::Mpeg4 => Box::new(mpeg4::Decoder::new(threads)),
            Codec::MsMpeg4V1 => Box::new(msmpeg4::Decoder::new(Version::V1)),
            Codec::MsMpeg4V2 => Box::new(msmpeg4::Decoder::new(Version::V2)),
            Codec::MsMpeg4V3 => Box::new(msmpeg4::Decoder::new(Version::V3)),
            Codec::Wmv1 => Box::new(msmpeg4::Decoder::new(Version::Wmv1)),
            Codec::Wmv2 => Box::new(msmpeg4::Decoder::new(Version::Wmv2)),
            Codec::ProResRaw => Box::new(prores::raw::Decoder::new(threads)),
            Codec::ProRes => Box::new(prores::Decoder::new(threads)),
            Codec::IntelH263 => Box::new(h263::Decoder::new(Variant::Intel, threads)),
            Codec::SorensonSpark => Box::new(h263::Decoder::new(Variant::SorensonSpark, threads)),
            Codec::Theora => Box::new(theora::Decoder::new(threads)),
            Codec::UtVideo => Box::new(utvideo::Decoder::new(threads)),
            Codec::Vc1 => Box::new(vc1::Decoder::new(threads)),
            Codec::Bink => Box::<bink::Decoder>::default(),
            Codec::TrueMotion1 => Box::<truemotion::one::Decoder>::default(),
            Codec::TrueMotion2 => Box::<truemotion::two::Decoder>::default(),
            Codec::TrueMotion2RealTime => Box::<truemotion::real_time::Decoder>::default(),
            Codec::Vp3 => Box::new(theora::Decoder::vp3(threads)),
            Codec::Vp4 => Box::new(theora::Decoder::vp4(threads)),
            Codec::Vp5 => Box::new(vp6::Decoder::new(Container::Vp5, threads)),
            Codec::Png => Box::new(still::Decoder::png()),
            Codec::Tiff => Box::new(still::Decoder::tiff()),
            Codec::Targa => Box::new(still::Decoder::targa()),
            Codec::Bmp => Box::new(still::Decoder::bmp()),
            Codec::Dpx => Box::new(still::Decoder::dpx()),
            Codec::Uncompressed => Box::<uncompressed::Decoder>::default(),
            Codec::CineWave => Box::new(uncompressed::Decoder::cine_wave()),
            Codec::DnxUncompressed => Box::new(uncompressed::Decoder::dnx()),
            Codec::Vp7 => Box::<vp7::Decoder>::default(),
            Codec::Vp6 => Box::new(vp6::Decoder::new(Container::Avi, threads)),
            Codec::Vp6Flash => Box::new(vp6::Decoder::new(Container::Flash, threads)),
            Codec::Vp6FlashAlpha => Box::new(vp6::Decoder::new(Container::FlashAlpha, threads)),
        };
        Decoder {
            format,
            codec,
            output: Output::default(),
        }
    }

    /// The format that it is for.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Tells the size of the video in the container. WMV1, WMV2, WMV3, Microsoft MPEG-4, FFV1,
    /// HuffYUV, Ut Video, Lagarith, Canopus Lossless, LCL, LOCO, VBLE, YLC, VP3, VP4, Indeo 2,
    /// RealVideo 1 to 3, CamStudio, TSCC, TSCC2, MSA1, MTS2, ZMBV, Fraps, Dxtory, Hap, DXV,
    /// SpeedHQ, vMix Video, Media 100, Smacker, Bink, TrueMotion 2, video without compression and
    /// the old formats of Microsoft and QuickTime need it. So do a few MPEG-4 files that lack
    /// headers or have a wrong size in them, and Sorenson Video 3 without its own header. Motion
    /// JPEG uses it to tell fields from frames, and to leave out rows that are not part of the
    /// picture. Cinepak takes this one rather than its own. VP6 in Flash videos uses it to leave
    /// out hidden columns and rows, unless [`configure`](Self::configure) tells how many there
    /// are. ZeroCodec, Amuse Graphics Movie and the videos of the Playdate need it too. The other
    /// formats have it in their own headers and ignore this.
    pub fn set_size(&mut self, width: usize, height: usize) {
        self.format.set_size(width, height);
    }

    /// Tells the four characters that the container has for the format. This is
    /// optional. For ProRes they tell whether samples have 10 or 12 bits. Some old
    /// MPEG-4 encoders do things in their own way, and at times this is the only
    /// sign of them. The same is true of Avid's Motion JPEG. Ut Video, SpeedHQ
    /// and video without compression need them, because nothing else tells which
    /// variant it is, and so does version 4 of Smacker. Bink needs them to know its version,
    /// and so does Amuse Graphics Movie. They also tell CorePNG from other PNG images.
    pub fn set_fourcc(&mut self, fourcc: [u8; 4]) {
        self.format.set_fourcc(fourcc);
    }

    /// Tells the number of bits per pixel that the container has: `biBitCount` in AVI. Old HuffYUV
    /// files need this, where it also tells how samples are predicted. So does Cinepak if the
    /// video has a palette: then it is 8. For Lagarith it tells whether frames of a single color
    /// have transparency: then it is 32. Microsoft Video 1, Microsoft RLE, CamStudio, TSCC and the
    /// QuickTime formats need it too, and bitmaps without compression. In MOV files it is the
    /// depth in the sample description, where 33 to 40 stand for 1 to 8 bits with shades of gray.
    pub fn set_bits_per_pixel(&mut self, bits: u16) {
        self.format.set_bits_per_pixel(bits);
    }

    /// Tells whether the container says that the next packet has a key frame, which is a frame that
    /// needs no other. Only ZeroCodec, Amuse Graphics Movie, the videos of the Playdate and CorePNG
    /// (`PNG1`) need this, before every packet, because nothing in their packets says so. All other
    /// formats know it themselves and ignore this.
    pub fn set_key_frame(&mut self, is_key: bool) {
        self.format.set_key_frame(is_key);
    }

    /// Tells that the timestamps for [`decode`](Self::decode) are in the order of the packets,
    /// and not the times at which their frames are shown. AVI files are like that, and so are
    /// tracks with `V_MS/VFW/FOURCC` in MKV files. Frames then get them in the order in which
    /// they are shown. This only makes a difference for video with B frames.
    pub fn set_decoding_times(&mut self, has_decoding_times: bool) {
        self.output.has_decoding_times = has_decoding_times;
    }

    /// Takes the headers that a container stores apart from the packets:
    /// `CodecPrivate` in MKV, `DecoderSpecificInfo` in MP4, or what comes after
    /// the `BITMAPINFOHEADER` in AVI.
    ///
    /// For Cinepak and older formats with a palette this is the palette, as AVI has it:
    /// four bytes for each color, which are blue, green, red and one that is not used. If
    /// it changes later, give the new one before the next packet. A MOV file can have
    /// none, and then the formats of QuickTime use those of a Macintosh. For Theora these
    /// are the three headers, either as in MKV or each one after its size in two bytes.
    /// They can also go to [`decode`](Self::decode) one by one, as Ogg has them. For VP6
    /// in Flash videos this is the first byte after the `CodecID` in an FLV file, which
    /// tells how many columns and rows are hidden. Every packet there starts with this
    /// byte, and [`decode`](Self::decode) wants only what comes after it. RealVideo needs
    /// what RealMedia files have about the video, either all of it from the size before
    /// `VIDO` on, as in MKV, or only the part after the frame rate. MSS1 and MSS2 need
    /// what ASF files have after the `BITMAPINFOHEADER`. Bink needs the four bytes with
    /// flags from the header of the file to know whether there is transparency. Some of the
    /// formats of Avid, AJA and Pinnacle without compression need the boxes at the end of the
    /// sample description in MOV files.
    pub fn configure(&mut self, config: &[u8]) -> Result<()> {
        self.format.configure(config)
    }

    /// Decodes a packet of the container. [`packets`](crate::packets) finds them
    /// in raw streams.
    ///
    /// The frame gets `timestamp`, which can be any number, unless
    /// [`set_decoding_times`](Self::set_decoding_times) says something else. After an error there
    /// can still be a frame, with the damaged parts filled in.
    pub fn decode(&mut self, packet: &[u8], timestamp: Option<i64>) -> Result<()> {
        self.format.decode(packet, timestamp, &mut self.output)
    }

    /// The next frame in the order in which they are shown, if it is known
    /// already.
    pub fn next_frame(&mut self) -> Option<Frame> {
        self.output.next()
    }

    /// Declares the end of the video, so that [`next_frame`](Self::next_frame)
    /// gives all frames that are left.
    pub fn flush(&mut self) {
        self.format.finish(&mut self.output);
        self.output.finish();
    }

    /// Prepares for a packet from somewhere else in the same video. It should be
    /// one with a key frame.
    pub fn reset(&mut self) {
        self.format.reset();
        self.output.clear();
    }
}
