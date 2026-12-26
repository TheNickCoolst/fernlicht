//! Error type for `sr-proto`.

/// Errors returned while encoding or decoding protocol messages.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Error
pub enum Error {
    /// The input buffer is shorter than required.
    UnexpectedEof {
        /// Bytes required.
        need: usize,
        /// Bytes available.
        have: usize,
    },
    /// A field value is outside the allowed range.
    InvalidValue(&'static str),
    /// A length prefix exceeds the remaining buffer or a hard cap.
    TooLarge(usize),
    /// The buffer is too small to hold the encoded message.
    BufferTooSmall {
        /// Bytes required.
        need: usize,
        /// Bytes available.
        have: usize,
    },
    /// A UTF-8 string field is not valid UTF-8.
    InvalidUtf8,
    /// Unknown packet type byte.
    UnknownPacketType(u8),
    /// Unknown control message subtype byte.
    UnknownControl(u8),
    /// The header version is not supported.
    UnsupportedVersion(u8),
    /// Trailing bytes after a complete message.
    TrailingBytes(usize),
    /// A blocking wait (decode/reassembly) timed out.
    Timeout,
    /// The peer closed the connection.
    Disconnected,
    /// A bounded buffer or pool is exhausted.
    ResourceExhausted(&'static str),
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, Error>;

impl From<Error> for sr_core::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Timeout => sr_core::Error::Timeout,
            Error::Disconnected => sr_core::Error::Closed("disconnected".to_string()),
            other => sr_core::Error::InvalidArgument(other.to_string()),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::UnexpectedEof { need, have } => {
                write!(
                    f,
                    "unexpected end of input (need {need} bytes, have {have})"
                )
            }
            Error::InvalidValue(s) => write!(f, "invalid value: {s}"),
            Error::TooLarge(n) => write!(f, "length too large: {n}"),
            Error::BufferTooSmall { need, have } => {
                write!(f, "output buffer too small (need {need}, have {have})")
            }
            Error::InvalidUtf8 => write!(f, "invalid utf-8"),
            Error::UnknownPacketType(b) => write!(f, "unknown packet type: {b}"),
            Error::UnknownControl(b) => write!(f, "unknown control message: {b}"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported version: {v}"),
            Error::TrailingBytes(n) => write!(f, "trailing bytes: {n}"),
            Error::Timeout => write!(f, "timed out"),
            Error::Disconnected => write!(f, "disconnected"),
            Error::ResourceExhausted(s) => write!(f, "resource exhausted: {s}"),
        }
    }
}

impl std::error::Error for Error {}
