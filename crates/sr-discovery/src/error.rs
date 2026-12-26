//! Error type of `sr-discovery`.

use std::fmt;

/// Errors produced by discovery, config and pairing helpers.
#[derive(Debug)]
pub enum DiscoveryError {
    /// A DNS message could not be encoded (name too long, message too big,
    /// invalid record data).
    DnsEncode(String),
    /// A DNS message could not be decoded (truncated, bad pointer, ...).
    DnsDecode(String),
    /// Invalid argument from the caller (bad PIN, bad settings, ...).
    InvalidArgument(String),
    /// The object is in the wrong state for the call.
    InvalidState(String),
    /// Socket or filesystem failure.
    Io(String),
    /// Underlying platform error.
    Platform(String),
    /// Any other failure.
    Other(String),
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, DiscoveryError>;

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscoveryError::DnsEncode(m) => write!(f, "dns encode error: {m}"),
            DiscoveryError::DnsDecode(m) => write!(f, "dns decode error: {m}"),
            DiscoveryError::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            DiscoveryError::InvalidState(m) => write!(f, "invalid state: {m}"),
            DiscoveryError::Io(m) => write!(f, "io error: {m}"),
            DiscoveryError::Platform(m) => write!(f, "platform error: {m}"),
            DiscoveryError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

impl From<std::io::Error> for DiscoveryError {
    fn from(e: std::io::Error) -> Self {
        DiscoveryError::Io(e.to_string())
    }
}

impl From<DiscoveryError> for sr_core::Error {
    fn from(e: DiscoveryError) -> Self {
        match e {
            DiscoveryError::DnsEncode(m) | DiscoveryError::DnsDecode(m) => {
                sr_core::Error::Other(format!("dns: {m}"))
            }
            DiscoveryError::InvalidArgument(m) => sr_core::Error::InvalidArgument(m),
            DiscoveryError::InvalidState(m) => sr_core::Error::InvalidState(m),
            DiscoveryError::Io(m) => sr_core::Error::Io(std::io::Error::other(m)),
            DiscoveryError::Platform(m) => sr_core::Error::Platform(m),
            DiscoveryError::Other(m) => sr_core::Error::Other(m),
        }
    }
}

impl From<sr_core::Error> for DiscoveryError {
    fn from(e: sr_core::Error) -> Self {
        match e {
            sr_core::Error::InvalidArgument(m) => DiscoveryError::InvalidArgument(m),
            sr_core::Error::InvalidState(m) => DiscoveryError::InvalidState(m),
            sr_core::Error::Io(m) => DiscoveryError::Io(m.to_string()),
            sr_core::Error::Platform(m) => DiscoveryError::Platform(m),
            other => DiscoveryError::Other(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn from_io_error() {
        let e = DiscoveryError::from(io::Error::new(io::ErrorKind::NotFound, "boom"));
        assert!(matches!(e, DiscoveryError::Io(_)));
        assert!(e.to_string().contains("boom"));
    }

    #[test]
    fn from_sr_core_error_variants() {
        let d1 = DiscoveryError::from(sr_core::Error::InvalidArgument("x".into()));
        assert!(matches!(d1, DiscoveryError::InvalidArgument(_)));
        let d2 = DiscoveryError::from(sr_core::Error::InvalidState("y".into()));
        assert!(matches!(d2, DiscoveryError::InvalidState(_)));
        let d3 = DiscoveryError::from(sr_core::Error::Platform("z".into()));
        assert!(matches!(d3, DiscoveryError::Platform(_)));
        let d4 = DiscoveryError::from(sr_core::Error::Timeout);
        assert!(matches!(d4, DiscoveryError::Other(_)));
    }

    #[test]
    fn into_sr_core_error() {
        let d = DiscoveryError::InvalidArgument("bad".into());
        let c: sr_core::Error = d.into();
        assert!(c.to_string().contains("bad"));
        let d2 = DiscoveryError::DnsDecode("oops".into());
        let c2: sr_core::Error = d2.into();
        assert!(c2.to_string().contains("oops"));
    }

    #[test]
    fn display_box() {
        let e = Box::new(DiscoveryError::Other("hello".into()));
        assert_eq!(e.to_string(), "hello");
    }
}
