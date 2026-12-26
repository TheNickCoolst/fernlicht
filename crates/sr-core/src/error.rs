//! Error type shared by every SuperRemote crate.

use std::fmt;

/// Convenience alias used across the workspace.
pub type Result<T> = std::result::Result<T, Error>;

/// The single error type of the SuperRemote contract.
///
/// Every crate returns `sr_core::Result<T>`. Convert platform errors and I/O
/// errors into the closest variant so callers can react without knowing the
/// platform. `Error` is `Send + Sync + 'static`, so it can cross thread
/// boundaries (for example from a capture thread to the control thread).
#[derive(Debug)]
pub enum Error {
    /// The requested operation, codec, format or feature does not exist on this
    /// platform or in this build.
    Unsupported(String),

    /// The OS denied a permission needed for the operation (screen recording,
    /// accessibility, microphone, ...). The message should tell the user what
    /// to enable.
    PermissionDenied(String),

    /// A caller passed a configuration or argument that cannot be accepted.
    InvalidArgument(String),

    /// The object is not in a state that allows the call (for example
    /// `encode` before `configure`, or `start` while already running).
    InvalidState(String),

    /// A blocking wait (`next_frame`) expired without a result. This is a
    /// normal condition when the screen is static.
    Timeout,

    /// The other side closed the channel, socket or session.
    Closed(String),

    /// The other side is there, but somebody else is connected to it.
    Busy,

    /// An underlying OS or platform API failed. The message holds the OS
    /// status code and/or description.
    Platform(String),

    /// Any other failure with a human-readable description.
    Other(String),

    /// The operation was invoked from a thread that does not own the resource
    /// (for example a codec context used from the wrong thread).
    WrongThread(String),

    /// I/O failure (sockets, files, pipes).
    Io(std::io::Error),

    /// The input device was lost or disconnected. Subsequent injections will
    /// fail until the device is recreated.
    DeviceLost,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unsupported(m) => write!(f, "unsupported: {}", m),
            Error::PermissionDenied(m) => write!(f, "permission denied: {}", m),
            Error::InvalidArgument(m) => write!(f, "invalid argument: {}", m),
            Error::InvalidState(m) => write!(f, "invalid state: {}", m),
            Error::Timeout => write!(f, "timed out"),
            Error::Closed(m) => write!(f, "closed: {}", m),
            Error::Busy => write!(f, "somebody else is connected"),
            Error::Platform(m) => write!(f, "platform error: {}", m),
            Error::Other(m) => write!(f, "{}", m),
            Error::WrongThread(m) => write!(f, "wrong thread: {}", m),
            Error::Io(e) => write!(f, "io: {}", e),
            Error::DeviceLost => write!(f, "device lost"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl Error {
    /// Create an [`Error::Unsupported`] from any string-like value.
    pub fn unsupported(msg: impl fmt::Display) -> Self {
        Error::Unsupported(msg.to_string())
    }

    /// Create an [`Error::PermissionDenied`] from any string-like value.
    pub fn permission_denied(msg: impl fmt::Display) -> Self {
        Error::PermissionDenied(msg.to_string())
    }

    /// Create an [`Error::InvalidArgument`] from any string-like value.
    pub fn invalid_argument(msg: impl fmt::Display) -> Self {
        Error::InvalidArgument(msg.to_string())
    }

    /// Create an [`Error::InvalidState`] from any string-like value.
    pub fn invalid_state(msg: impl fmt::Display) -> Self {
        Error::InvalidState(msg.to_string())
    }

    /// Create an [`Error::Closed`] from any string-like value.
    pub fn closed(msg: impl fmt::Display) -> Self {
        Error::Closed(msg.to_string())
    }

    /// Create an [`Error::Platform`] from any string-like value.
    pub fn platform(msg: impl fmt::Display) -> Self {
        Error::Platform(msg.to_string())
    }

    /// Create an [`Error::Other`] from any string-like value.
    pub fn other(msg: impl fmt::Display) -> Self {
        Error::Other(msg.to_string())
    }

    /// Build a wrong-thread error.
    pub fn wrong_thread(msg: impl fmt::Display) -> Self {
        Error::WrongThread(msg.to_string())
    }

    /// True when the error means "this is not supported here" and a fallback
    /// path may be chosen (for example software capture instead of hardware).
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Error::Unsupported(_))
    }

    /// True when the error is only a timeout and the caller may retry.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Error;
    /// assert!(Error::Timeout.is_timeout());
    /// assert!(!Error::other("x").is_timeout());
    /// ```
    pub fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }

    /// True when somebody else is connected to the other side.
    pub fn is_busy(&self) -> bool {
        matches!(self, Error::Busy)
    }

    /// True when the error is caused by missing OS permissions.
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Error::PermissionDenied(_))
    }

    /// True when the error is caused by using a resource from the wrong thread.
    pub fn is_wrong_thread(&self) -> bool {
        matches!(self, Error::WrongThread(_))
    }
}

impl From<std::string::FromUtf8Error> for Error {
    fn from(e: std::string::FromUtf8Error) -> Self {
        Error::Other(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_and_classification() {
        let e = Error::unsupported("AV1 encoder");
        assert!(e.is_unsupported());
        assert!(!e.is_timeout());
        assert!(e.to_string().contains("AV1 encoder"));
        assert!(Error::Timeout.is_timeout());
        assert!(Error::permission_denied("screen recording").is_permission_denied());
    }

    #[test]
    fn io_error_converts() {
        let e: Error = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe").into();
        assert!(matches!(e, Error::Io(_)));
        assert!(e.to_string().contains("pipe"));
    }

    #[test]
    fn error_is_send_sync_static() {
        fn assert_bounds<T: Send + Sync + 'static>() {}
        assert_bounds::<Error>();
    }

    #[test]
    fn constructors_and_display() {
        assert!(Error::invalid_argument("bad").to_string().contains("bad"));
        assert!(Error::invalid_state("state").to_string().contains("state"));
        assert!(Error::closed("c").to_string().contains("c"));
        assert!(Error::platform("p").to_string().contains("p"));
        assert!(Error::other("o").to_string().contains("o"));
        assert_eq!(Error::Timeout.to_string(), "timed out");
    }

    #[test]
    fn from_utf8_error_converts() {
        let bad = String::from_utf8(vec![0xff]).unwrap_err();
        let e: Error = bad.into();
        assert!(matches!(e, Error::Other(_)));
    }

    #[test]
    fn io_source_is_some() {
        let e = Error::Io(std::io::Error::other("x"));
        assert!(std::error::Error::source(&e).is_some());
        assert!(std::error::Error::source(&Error::Timeout).is_none());
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use std::error::Error as StdError;

    #[test]
    fn all_variants_display_nonempty() {
        let variants: Vec<Error> = vec![
            Error::Unsupported("u".into()),
            Error::PermissionDenied("p".into()),
            Error::InvalidArgument("i".into()),
            Error::InvalidState("s".into()),
            Error::Timeout,
            Error::Closed("c".into()),
            Error::Platform("pl".into()),
            Error::Other("o".into()),
            Error::WrongThread("w".into()),
            Error::Io(std::io::Error::other("io")),
            Error::DeviceLost,
        ];
        for e in &variants {
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn classification_methods() {
        assert!(Error::Unsupported("x".into()).is_unsupported());
        assert!(!Error::Timeout.is_unsupported());
        assert!(Error::Timeout.is_timeout());
        assert!(!Error::DeviceLost.is_timeout());
        assert!(Error::PermissionDenied("x".into()).is_permission_denied());
        assert!(!Error::Other("x".into()).is_permission_denied());
        assert!(Error::WrongThread("x".into()).is_wrong_thread());
        assert!(!Error::Other("x".into()).is_wrong_thread());
    }

    #[test]
    fn constructors_all() {
        assert!(Error::unsupported("m").to_string().contains("m"));
        assert!(Error::permission_denied("m").to_string().contains("m"));
        assert!(Error::invalid_argument("m").to_string().contains("m"));
        assert!(Error::invalid_state("m").to_string().contains("m"));
        assert!(Error::closed("m").to_string().contains("m"));
        assert!(Error::platform("m").to_string().contains("m"));
        assert!(Error::other("m").to_string().contains("m"));
        assert!(Error::wrong_thread("m").to_string().contains("m"));
    }

    #[test]
    fn source_only_io() {
        assert!(Error::Io(std::io::Error::other("x")).source().is_some());
        assert!(Error::Unsupported("x".into()).source().is_none());
        assert!(Error::PermissionDenied("x".into()).source().is_none());
        assert!(Error::InvalidArgument("x".into()).source().is_none());
        assert!(Error::InvalidState("x".into()).source().is_none());
        assert!(Error::Timeout.source().is_none());
        assert!(Error::Closed("x".into()).source().is_none());
        assert!(Error::Platform("x".into()).source().is_none());
        assert!(Error::Other("x".into()).source().is_none());
        assert!(Error::WrongThread("x".into()).source().is_none());
        assert!(Error::DeviceLost.source().is_none());
    }

    #[test]
    fn display_strings() {
        assert_eq!(Error::Timeout.to_string(), "timed out");
        assert_eq!(Error::DeviceLost.to_string(), "device lost");
        assert!(Error::Unsupported("u".into())
            .to_string()
            .starts_with("unsupported:"));
        assert!(Error::PermissionDenied("p".into())
            .to_string()
            .starts_with("permission denied:"));
        assert!(Error::InvalidArgument("i".into())
            .to_string()
            .starts_with("invalid argument:"));
        assert!(Error::InvalidState("s".into())
            .to_string()
            .starts_with("invalid state:"));
        assert!(Error::Closed("c".into()).to_string().starts_with("closed:"));
        assert!(Error::Platform("pl".into())
            .to_string()
            .starts_with("platform error:"));
        assert!(Error::WrongThread("w".into())
            .to_string()
            .starts_with("wrong thread:"));
    }

    #[test]
    fn from_io_error() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "nf");
        let e: Error = io.into();
        assert!(matches!(e, Error::Io(_)));
        assert!(e.to_string().contains("nf"));
    }

    #[test]
    fn from_utf8_error() {
        let bad = String::from_utf8(vec![0xff]).unwrap_err();
        let e: Error = bad.into();
        assert!(matches!(e, Error::Other(_)));
    }

    #[test]
    fn io_error_kind_preserved() {
        let io = std::io::Error::new(std::io::ErrorKind::TimedOut, "to");
        let e: Error = io.into();
        if let Error::Io(inner) = e {
            assert_eq!(inner.kind(), std::io::ErrorKind::TimedOut);
        } else {
            panic!("not io");
        }
    }

    #[test]
    fn error_is_send_sync_static() {
        fn assert_bounds<T: Send + Sync + 'static>() {}
        assert_bounds::<Error>();
    }

    #[test]
    fn unsupported_helper() {
        let e = Error::unsupported(format!("{} {}", "a", 1));
        assert!(e.is_unsupported());
        assert!(e.to_string().contains("a 1"));
    }
}
