//! The error type of `dsdamp-engine`.

/// What can go wrong in the engine.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Reading or converting a file failed.
    #[error(transparent)]
    Read(#[from] dsd2pcm::Error),
    /// A file could not be opened.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The file holds something this build can't play.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The output failed.
    #[error(transparent)]
    Output(#[from] dsdamp_sink::Error),
    /// A network renderer failed.
    #[error("renderer: {0}")]
    Renderer(String),
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The player has shut down.
    #[error("the player has stopped")]
    Closed,
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
