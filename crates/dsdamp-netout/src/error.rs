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
    /// The speaker could not be reached, so the player should stop the queue.
    #[error("output unavailable: {0}")]
    OutputUnavailable(String),
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// A failure to reach the speaker, as opposed to a local file error.
///
/// Only the kinds that mean the connection itself failed are output-level. A missing
/// file, or any other local I/O error, stays [`Error::Io`] and fails that track only.
pub(crate) fn unreachable_io(e: std::io::Error) -> Error {
    match e.kind() {
        std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::TimedOut
        | std::io::ErrorKind::HostUnreachable
        | std::io::ErrorKind::NetworkUnreachable
        | std::io::ErrorKind::NetworkDown
        | std::io::ErrorKind::NotConnected
        | std::io::ErrorKind::BrokenPipe => Error::OutputUnavailable(e.to_string()),
        _ => Error::Io(e),
    }
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl From<Error> for dsdamp_engine::Error {
    fn from(e: Error) -> dsdamp_engine::Error {
        match e {
            Error::Engine(e) => e,
            Error::Cancelled => dsdamp_engine::Error::Cancelled,
            Error::OutputUnavailable(m) => dsdamp_engine::Error::OutputUnavailable(m),
            e => dsdamp_engine::Error::Renderer(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, unreachable_io};

    #[test]
    fn only_an_unreachable_speaker_stops_the_queue() {
        let down = Error::OutputUnavailable("connection refused".to_owned());
        assert!(dsdamp_engine::Error::from(down).is_output_level());
        let late = unreachable_io(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
        assert!(matches!(late, Error::OutputUnavailable(_)));
        assert!(dsdamp_engine::Error::from(late).is_output_level());
        let file = Error::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "track"));
        assert!(!dsdamp_engine::Error::from(file).is_output_level());
        let refused = Error::Refused { action: "Play".to_owned(), detail: "701".to_owned() };
        assert!(!dsdamp_engine::Error::from(refused).is_output_level());
        let proto = Error::Protocol("bad reply".to_owned());
        assert!(!dsdamp_engine::Error::from(proto).is_output_level());
    }
}
