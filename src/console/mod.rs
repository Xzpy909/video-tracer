//! Videos of game consoles: PlayStation 1 and 2, and the handheld consoles of Nintendo.

mod mobiclip;
mod mobiclip_tables;
mod playstation;
#[cfg(test)]
mod random;

pub(crate) use mobiclip::MobiClip;
pub(crate) use playstation::{Ipu, Mdec};
