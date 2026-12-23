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
    /// dsd-upsample refused the conversion, or a conversion thread stopped.
    #[error("upsample: {0}")]
    Upsample(String),
    /// A conversion profile holds a value the conversion does not take, or can't be saved.
    #[error("conversion profile: {0}")]
    Profile(String),
    /// The read-ahead reader failed or stopped.
    #[error("read-ahead: {0}")]
    Feed(String),
    /// The file holds something this build can't play.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The output failed.
    #[error(transparent)]
    Output(#[from] dsdamp_sink::Error),
    /// The output cannot be reached, so the rest of the queue should not be tried.
    #[error("output unavailable: {0}")]
    OutputUnavailable(String),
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

impl Error {
    /// The output itself failed, so the player stops the queue instead of skipping
    /// to the next track.
    ///
    /// A missing or disconnected device is output-level. A file the player cannot
    /// read, a format it cannot play, a protocol fault, or a refusal from a device
    /// that answered are not: those stay with the track. A raw I/O error is not
    /// output-level either; the renderer says so by returning [`Error::OutputUnavailable`].
    pub fn is_output_level(&self) -> bool {
        matches!(self, Error::OutputUnavailable(_) | Error::Output(dsdamp_sink::Error::Device(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn output_level_is_the_output_not_the_track() {
        assert!(Error::OutputUnavailable("speaker cannot be reached".to_owned()).is_output_level());
        assert!(Error::Output(dsdamp_sink::Error::Device("unplugged".to_owned())).is_output_level());
        assert!(!Error::Output(dsdamp_sink::Error::Unsupported("format".to_owned())).is_output_level());
        assert!(!Error::Output(dsdamp_sink::Error::Cancelled).is_output_level());
        assert!(!Error::Renderer("the device refused the track".to_owned()).is_output_level());
        assert!(!Error::Cancelled.is_output_level());
        assert!(!Error::Upsample("the stream takes PCM".to_owned()).is_output_level());
        let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert!(!Error::Io(refused).is_output_level());
    }
}
