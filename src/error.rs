//! Typed internal errors for Hearth.
//!
//! These model failures within Hearth's own layers (IPC transport, platform
//! adapters, validation, resource limits). Mapping to WebDAV/HTTP response
//! status codes happens at explicit protocol boundaries later; this module
//! knows nothing about HTTP or WebDAV.

use std::fmt;

/// Top-level internal error. Every variant carries enough context for the
/// protocol boundary to choose an appropriate response.
#[derive(Debug)]
pub enum Error {
    /// IPC framing or transport failure (bad version, truncated or oversized
    /// frame, malformed envelope).
    Framing(IpcFramingError),
    /// I/O or transport-layer failure.
    Io(std::io::Error),
    /// Platform adapter failure (process spawn, credential lookup, socket setup).
    Platform(PlatformError),
    /// Validation failure (malformed message content, broken invariant).
    Validation(ValidationError),
    /// A resource limit was exceeded (frame too large, queue full, etc.).
    ResourceLimit(ResourceLimitError),
    /// Protocol-layer error (reserved for the WebDAV/HTTP layer, not used yet).
    Protocol(String),
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<PlatformError> for Error {
    fn from(e: PlatformError) -> Self {
        Error::Platform(e)
    }
}

impl From<IpcFramingError> for Error {
    fn from(e: IpcFramingError) -> Self {
        Error::Framing(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Framing(e) => write!(f, "IPC framing error: {e}"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Platform(e) => write!(f, "platform error: {e}"),
            Error::Validation(e) => write!(f, "validation error: {e}"),
            Error::ResourceLimit(e) => write!(f, "resource limit error: {e}"),
            Error::Protocol(e) => write!(f, "protocol error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

// --- IPC framing -----------------------------------------------------------

/// IPC framing or transport failure.
#[derive(Debug)]
pub enum IpcFramingError {
    /// The protocol version in the frame header is not understood.
    BadVersion { got: u16, expected: u16 },
    /// A frame header was truncated (stream ended before the full header).
    TruncatedHeader,
    /// The declared payload length exceeds the configured maximum.
    OversizedPayload { actual: u32, max: u32 },
    /// The stream ended before the declared payload was fully read.
    TruncatedPayload { expected: u32, got: u32 },
    /// The peer closed the connection cleanly with no frame pending.
    ConnectionClosed,
}

impl fmt::Display for IpcFramingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadVersion { got, expected } => {
                write!(f, "unsupported frame version {got} (expected {expected})")
            }
            Self::TruncatedHeader => write!(f, "truncated frame header"),
            Self::OversizedPayload { actual, max } => {
                write!(f, "payload length {actual} exceeds maximum {max}")
            }
            Self::TruncatedPayload { expected, got } => {
                write!(f, "truncated payload: expected {expected} bytes, got {got}")
            }
            Self::ConnectionClosed => write!(f, "connection closed"),
        }
    }
}

impl std::error::Error for IpcFramingError {}

// --- Platform --------------------------------------------------------------

/// Platform adapter failure.
#[derive(Debug)]
pub enum PlatformError {
    /// The platform operation failed with an underlying I/O error.
    Io(std::io::Error),
    /// Peer credentials could not be obtained from the socket.
    CredentialsUnavailable(std::io::Error),
    /// Socket setup failed (bind, listen, etc.).
    SocketSetup(std::io::Error),
    /// Spawning a process failed.
    SpawnFailed(std::io::Error),
    /// The requested operation is not implemented on this platform.
    NotSupported(&'static str),
}

impl From<std::io::Error> for PlatformError {
    fn from(e: std::io::Error) -> Self {
        PlatformError::Io(e)
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlatformError::Io(e) => write!(f, "I/O error: {e}"),
            PlatformError::CredentialsUnavailable(e) => {
                write!(f, "peer credentials unavailable: {e}")
            }
            PlatformError::SocketSetup(e) => write!(f, "socket setup failed: {e}"),
            PlatformError::SpawnFailed(e) => write!(f, "process spawn failed: {e}"),
            PlatformError::NotSupported(op) => {
                write!(f, "operation not supported on this platform: {op}")
            }
        }
    }
}

impl std::error::Error for PlatformError {}

// --- Validation ------------------------------------------------------------

/// Validation failure.
#[derive(Debug)]
pub enum ValidationError {
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    MissingRequired {
        field: &'static str,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField { field, reason } => {
                write!(f, "invalid field '{field}': {reason}")
            }
            Self::MissingRequired { field } => {
                write!(f, "missing required field '{field}'")
            }
        }
    }
}

impl std::error::Error for ValidationError {}

// --- Resource limits -------------------------------------------------------

/// A resource limit was exceeded.
#[derive(Debug)]
pub enum ResourceLimitError {
    /// A frame exceeded the configured maximum size.
    FrameTooLarge { actual: usize, max: usize },
    /// A bounded queue is full.
    QueueFull,
}

impl fmt::Display for ResourceLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { actual, max } => {
                write!(f, "frame too large: {actual} bytes (maximum {max})")
            }
            Self::QueueFull => write!(f, "queue full"),
        }
    }
}

impl std::error::Error for ResourceLimitError {}
