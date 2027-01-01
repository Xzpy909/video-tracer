//! Formats that programs for live shows use. Each picture is stored on its own. Hap and DXV keep
//! them as textures, which graphics cards can read.

pub(crate) mod dxv;
mod dxv_planes;
pub(crate) mod hap;
pub(crate) mod notchlc;
#[cfg(test)]
mod random;
#[cfg(test)]
mod random_blocks;
pub(crate) mod speedhq;
mod speedhq_tables;
pub(crate) mod texture;
mod unpack;
pub(crate) mod vmix;

use crate::error::{Error, Result};

/// Takes numbers from the front of some data. The least significant byte comes first.
#[derive(Clone, Copy)]
struct Numbers<'a>(&'a [u8]);

impl<'a> Numbers<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (first, rest) = self.0.split_at_checked(count).ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(first)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn word(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn long(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Takes a length that fits into a byte, or else goes on with words.
    fn length(&mut self) -> Result<usize> {
        let mut length = usize::from(self.byte()?);
        if length == 0xff {
            loop {
                let more = self.word()?;
                length += usize::from(more);
                if more != 0xffff {
                    break;
                }
            }
        }
        Ok(length)
    }
}
