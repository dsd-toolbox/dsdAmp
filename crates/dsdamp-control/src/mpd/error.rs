//! Failures of the MPD listener. A bad command is an `ACK` line, not one of these.

use std::fmt;

/// Why the listener stopped or refused to start.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The library directory is missing or not a directory.
    Library,
    /// The player rejected a command.
    Player(crate::Error),
    /// The socket failed.
    Io(std::io::Error),
    /// The caller asked the listener to stop.
    Cancelled,
}

/// Result of starting or accepting on the listener.
pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Library => f.write_str("the library directory cannot be used"),
            Error::Player(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Player(e) => Some(e),
            Error::Io(e) => Some(e),
            Error::Library | Error::Cancelled => None,
        }
    }
}

impl From<crate::Error> for Error {
    fn from(value: crate::Error) -> Error {
        Error::Player(value)
    }
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Error {
        Error::Io(value)
    }
}
