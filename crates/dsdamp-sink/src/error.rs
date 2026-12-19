//! The error type of `dsdamp-sink`.

/// What can go wrong opening or running an output.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No output device, or the device refused the stream.
    #[error("output device: {0}")]
    Device(String),
    /// The device can't take the requested format.
    #[error("unsupported by the output: {0}")]
    Unsupported(String),
    /// The caller cancelled the operation.
    #[error("cancelled")]
    Cancelled,
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
