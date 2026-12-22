use std::fmt;

#[derive(Debug)]
pub(crate) enum Error {
    Clap(clap::Error),
    Usage(String),
    Target(String),
    Other(String),
}

impl Error {
    pub(crate) fn usage(message: impl fmt::Display) -> Self {
        Self::Usage(message.to_string())
    }

    pub(crate) fn target(message: impl fmt::Display) -> Self {
        Self::Target(message.to_string())
    }

    pub(crate) fn other(message: impl fmt::Display) -> Self {
        Self::Other(message.to_string())
    }

    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Clap(_) | Self::Usage(_) => 252,
            Self::Target(_) => 254,
            Self::Other(_) => 255,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clap(error) => write!(formatter, "{}", error.render()),
            Self::Usage(message) | Self::Target(message) | Self::Other(message) => {
                formatter.write_str(message)
            }
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;
