//! The error type of `dsdamp-netout`.

/// What can go wrong playing to a network speaker.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A network or file operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Reading or converting the track failed.
    #[error(transparent)]
    Engine(#[from] dsdamp_engine::Error),
    /// FLAC encoding failed.
    #[error("FLAC encoder: {0}")]
    Encode(String),
    /// A device sent something this crate does not accept.
    #[error("bad reply from the device: {0}")]
    Protocol(String),
    /// The device answered a control request with a fault.
    #[error("the device refused {action}: {detail}")]
    Refused {
        /// The request.
        action: String,
        /// The device's fault code and text.
        detail: String,
    },
    /// No device with that name answered.
    #[error("no speaker found: {0}")]
    NotFound(String),
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl From<Error> for dsdamp_engine::Error {
    fn from(e: Error) -> dsdamp_engine::Error {
        match e {
            Error::Engine(e) => e,
            Error::Cancelled => dsdamp_engine::Error::Cancelled,
            e => dsdamp_engine::Error::Renderer(e.to_string()),
        }
    }
}
