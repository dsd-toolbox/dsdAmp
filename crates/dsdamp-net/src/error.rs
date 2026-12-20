//! The error type of `dsdamp-net`.

/// What can go wrong speaking the endpoint protocol or writing the sink.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A length, preamble or payload was not a valid message.
    #[error("malformed dsdamp-net message")]
    Malformed,
    /// The peer spoke a protocol version this crate does not accept.
    #[error("unsupported dsdamp-net version")]
    Version,
    /// The player sent more audio than the endpoint had granted.
    #[error("dsdamp-net credit exceeded")]
    Credit,
    /// A `Data` message skipped or repeated a sequence number.
    #[error("dsdamp-net sequence gap")]
    Sequence,
    /// The message is not legal in this state.
    #[error("unexpected dsdamp-net message")]
    Unexpected,
    /// The stream format is not one this protocol carries, or the endpoint rejected it.
    #[error("dsdamp-net format rejected")]
    Format,
    /// The endpoint rejected the hello. The number is the reject reason in the protocol.
    #[error("dsdamp-net hello rejected ({0})")]
    Rejected(u16),
    /// The output device failed.
    #[error("output device: {0}")]
    Device(String),
    /// The peer went quiet, or the preamble did not arrive in time.
    #[error("dsdamp-net idle timeout")]
    Idle,
    /// The capture file does not match the generated stream.
    #[error("capture mismatch at byte {0}")]
    Mismatch(u64),
    /// A network or file operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The caller cancelled the operation.
    #[error("cancelled")]
    Cancelled,
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Wire code for an [`Error`] the endpoint sends as an `Error` message.
pub fn code_of(err: &Error) -> u16 {
    match err {
        Error::Malformed | Error::Mismatch(_) => 1,
        Error::Version => 2,
        Error::Credit => 3,
        Error::Sequence => 4,
        Error::Unexpected => 5,
        Error::Cancelled => 6,
        Error::Device(_) => 7,
        Error::Format | Error::Rejected(_) => 8,
        Error::Idle => 9,
        Error::Io(_) => 7,
    }
}

/// [`Error`] for a wire code. Unknown codes are malformed.
pub fn from_code(code: u16) -> Error {
    match code {
        1 => Error::Malformed,
        2 => Error::Version,
        3 => Error::Credit,
        4 => Error::Sequence,
        5 => Error::Unexpected,
        6 => Error::Cancelled,
        7 => Error::Device("peer".to_owned()),
        8 => Error::Format,
        9 => Error::Idle,
        _ => Error::Malformed,
    }
}
