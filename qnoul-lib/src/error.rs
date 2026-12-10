use std::fmt;

/// Result of every fallible qnoul call.
pub type Result<T> = std::result::Result<T, Error>;

/// Failure of parsing, request building, transport or response handling.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// Input text or spec is invalid.
    Input(String),
    /// Connection, timeout or response read failed.
    Transport(String),
    /// Server answered with a non-success status.
    Http {
        /// HTTP status code.
        status: u16,
        /// Response body text.
        body: String,
    },
    /// Server reply does not match the request.
    Response(String),
    /// Retryable failures used up the retry policy.
    GaveUp {
        /// Retries made after the first attempt.
        retries: u32,
        /// Failure of the last attempt.
        last: Box<Error>,
    },
}

impl Error {
    /// True for failures worth another attempt: transport errors, 408, 429 and 5xx.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Transport(_) => true,
            Error::Http { status, .. } => crate::is_retryable_status(*status),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Input(m) | Error::Transport(m) | Error::Response(m) => f.write_str(m),
            Error::Http { status, body } => write!(f, "HTTP {status}: {body}"),
            Error::GaveUp { retries, last } => write!(f, "{last} (gave up after {retries} retries)"),
        }
    }
}

impl std::error::Error for Error {}
