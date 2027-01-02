//! A decoder for many older and professional video formats in safe Rust, with no
//! dependencies.
//!
//! [`Decoder`] takes the packets of a video as a container stores them, and
//! gives frames in the order in which they are shown. It works in the same way
//! for all formats; [`Codec`] lists them.
//!
//! [`Enhancer`] adds the details of LCEVC to frames, also to those of other
//! decoders.
//!
//! Damaged data gives errors, never a panic. After an error, decoding can go on
//! with the next packet.
//!
//! # Example
//!
//! ```no_run
//! use video_tracer::{Codec, Decoder, packets};
//!
//! let stream = std::fs::read("clip.m2v").unwrap();
//! let mut decoder = Decoder::new(Codec::Mpeg2);
//! for packet in packets(Codec::Mpeg2, &stream) {
//!     if let Err(error) = decoder.decode(packet, None) {
//!         eprintln!("{error}");
//!     }
//!     while let Some(frame) = decoder.next_frame() {
//!         println!("{}x{}", frame.width(), frame.height());
//!     }
//! }
//! decoder.flush();
//! while let Some(frame) = decoder.next_frame() {
//!     println!("{}x{}", frame.width(), frame.height());
//! }
//! ```

mod amuse;
mod apple;
mod apv;
mod avs;
mod avs2;
mod avs3;
mod bink;
mod bits;
mod canopus;
mod capture;
mod cineform;
mod cinepak;
mod codec;
mod console;
mod decoder;
mod dirac;
mod dnxhd;
mod dv;
mod error;
mod evc;
mod ffv1;
mod frame;
mod h261;
mod h263;
mod huffyuv;
mod idct;
mod indeo2;
mod indeo3;
mod indeo5;
mod inflate;
mod jpeg2000;
mod jpegls;
mod jpegxs;
mod lagarith;
mod lcevc;
mod live;
mod lossless;
mod magicyuv;
mod mjpeg;
mod motion;
mod mpeg2;
mod mpeg4;
mod msmpeg4;
mod old;
mod output;
mod parallel;
mod picture;
mod prores;
#[cfg(test)]
mod random;
mod rv40;
mod rv60;
mod scan;
mod sensor;
mod snow;
mod startcode;
mod still;
mod svq1;
mod svq3;
mod theora;
mod truemotion;
mod uncompressed;
mod utvideo;
#[allow(dead_code)]
mod vc1;
mod vlc;
mod vp6;
mod vp7;

pub use codec::{Codec, packets};
pub use decoder::Decoder;
pub use error::{Error, Result};
pub use frame::{Color, FieldOrder, Frame};
pub use lcevc::Enhancer;
pub use picture::ChromaFormat;
pub use sensor::{SensorColor, SensorPattern};
