//! Two formats of Apple for editing: Apple Intermediate Codec and Pixlet. Each picture is stored
//! on its own.

pub(crate) mod intermediate;
pub(crate) mod pixlet;
#[cfg(test)]
mod random;

use crate::error::{Error, Result};

/// Takes numbers from the front of some data. The most significant byte comes first.
struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (first, rest) = self.0.split_first_chunk().ok_or(Error::UnexpectedEnd)?;
        self.0 = rest;
        Ok(*first)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn word(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn long(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
}
