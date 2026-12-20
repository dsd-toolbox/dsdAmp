//! Errors for the TCP control transport.

use std::io;

/// What can go wrong speaking the control transport.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A length or a payload was not a valid message.
    #[error("malformed control message")]
    Malformed,
    /// The frame was larger than the protocol allows.
    #[error("control message is too large")]
    TooLarge,
    /// The peer spoke an API version this crate does not accept.
    #[error("unsupported control API version")]
    Version,
    /// The command is not carried on this transport.
    #[error("command is not on this transport")]
    Unsupported,
    /// The peer rejected the session.
    #[error("control transport rejected the session: {0}")]
    Rejected(String),
    /// Pairing is temporarily refused after repeated failures.
    #[error("pairing is temporarily locked")]
    Locked,
    /// A command arrived before pairing.
    #[error("not paired")]
    Unpaired,
    /// The random source failed, so no pairing code or secret could be made.
    #[error("could not draw a pairing secret")]
    Random,
    /// Discovery failed.
    #[error("discovery: {0}")]
    Discovery(String),
    /// The peer closed the connection.
    #[error("control connection closed")]
    Closed,
    /// The player stopped taking commands.
    #[error(transparent)]
    Player(#[from] crate::Error),
    /// A network operation failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The caller cancelled the operation.
    #[error("cancelled")]
    Cancelled,
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
