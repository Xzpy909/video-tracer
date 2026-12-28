//! Why something could not be decoded.

use std::fmt;

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a packet could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The data ended too early.
    UnexpectedEnd,
    /// The data is damaged, or it is of another format. The text says what is
    /// wrong.
    Invalid(&'static str),
    /// The data may be fine, but it uses something this crate does not have.
    /// The text says what.
    Unsupported(&'static str),
    /// Something earlier is missing: a header, or a frame that this one was
    /// predicted from. That is normal when decoding starts in the middle.
    Missing(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnexpectedEnd => f.write_str("unexpected end of data"),
            Error::Invalid(what) => write!(f, "invalid data: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::Missing(what) => write!(f, "missing: {what}"),
        }
    }
}

impl std::error::Error for Error {}
