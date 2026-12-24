use std::fmt;

/// A failure reported by this crate.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The PDF, the manifest, or a file the manifest names is invalid or does not match.
    Target(String),
    /// The environment failed, such as an unwritable directory or a missing `pdftoppm`.
    Other(String),
}

impl Error {
    pub(crate) fn target(message: impl fmt::Display) -> Self {
        Self::Target(message.to_string())
    }

    pub(crate) fn other(message: impl fmt::Display) -> Self {
        Self::Other(message.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Target(message) | Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
