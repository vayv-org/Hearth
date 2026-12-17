//! IPC transport layer.
//!
//! Built on Unix-domain sockets (ADR-0002, Accepted). Framing follows the
//! length-prefixed envelope described in ADR-0005 (**Proposed — not binding**).
//! The framing constants are isolated below so they can be swapped when the
//! wire format is finalized or superseded.
//!
//! This module is portable: it knows nothing about OS-specific credentials or
//! process creation. Those live behind the `platform` traits.

pub mod messages;
mod transport;

pub use messages::{
    BodyAck, BodyCancel, BodyChunkRequest, BodyChunkResponse, ForwardRequest, ForwardResponse,
    IfCondition, IfList, LockCheckRequest, LockCheckResponse, LockCompatibility, LockDepth,
    LockDiscoveryRequest, LockDiscoveryResponse, LockInfo, LockRequest, LockResponse, LockScope,
    LockToken, LockType, MessageKind, Notification, OperationCompleteRequest,
    OperationCompleteResponse, Request, Response, UnlockRequest, UnlockResponse, WorkerEvent,
};
pub use transport::{IpcConnection, IpcListener};

use crate::error::{Error, IpcFramingError, ResourceLimitError, ValidationError};

// --- Framing constants -----------------------------------------------------

// ADR-0005 framing is Proposed. These constants are the single place to change
// when the wire format is accepted or superseded. They are intentionally not
// hidden behind a trait yet; there is only one framing in this slice.

/// IPC protocol version carried in every frame header.
pub const PROTOCOL_VERSION: u16 = 1;

/// Maximum total frame size, header plus payload, in bytes.
///
/// Bounds memory per frame (AGENTS.md rule 8). ADR-0005 (Proposed).
pub const MAX_FRAME_SIZE: usize = 65_536; // 64 KiB

/// Fixed frame-header length in bytes.
pub const HEADER_LEN: usize = 16;

/// Maximum payload length in bytes.
pub const MAX_PAYLOAD: usize = MAX_FRAME_SIZE.saturating_sub(HEADER_LEN);

// --- Domain newtypes -------------------------------------------------------

/// Correlation / request identifier carried in every frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId(pub u64);

/// Message kind carried in every frame header.
///
/// The transport does not interpret kinds; the application layer validates
/// them. This avoids coupling the transport to a message schema that ADR-0005
/// has not yet fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameKind(pub u8);

/// Payload length in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PayloadLen(pub u32);

/// Filesystem path for a Unix-domain socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketPath(std::path::PathBuf);

impl SocketPath {
    /// Create a `SocketPath`, rejecting empty paths and paths that exceed the
    /// typical Unix-domain socket path limit (108 bytes on Linux and OpenBSD).
    pub fn new(path: impl Into<std::path::PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if path.as_os_str().is_empty() {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "socket path",
                reason: "must not be empty",
            }));
        }
        if path.as_os_str().len() > 108 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "socket path",
                reason: "exceeds the typical Unix-domain socket path limit (108 bytes)",
            }));
        }
        Ok(SocketPath(path))
    }

    pub fn as_path(&self) -> &std::path::Path {
        self.0.as_path()
    }
}

impl AsRef<std::path::Path> for SocketPath {
    fn as_ref(&self) -> &std::path::Path {
        self.0.as_path()
    }
}

// --- Frame -----------------------------------------------------------------

/// A single IPC frame: fixed header (16 bytes, big-endian) plus bounded payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub version: u16,
    pub kind: FrameKind,
    pub flags: u8,
    pub correlation_id: FrameId,
    pub payload: Vec<u8>,
}

impl Frame {
    /// Build a frame, rejecting payloads that exceed [`MAX_PAYLOAD`].
    pub fn new(
        kind: FrameKind,
        correlation_id: FrameId,
        payload: impl Into<Vec<u8>>,
    ) -> Result<Self, Error> {
        let payload = payload.into();
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: payload.len(),
                max: MAX_PAYLOAD,
            }));
        }
        Ok(Self {
            version: PROTOCOL_VERSION,
            kind,
            flags: 0,
            correlation_id,
            payload,
        })
    }

    /// Encode the frame into `buf` as header (16 bytes, big-endian) + payload.
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<(), Error> {
        if self.payload.len() > MAX_PAYLOAD {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: self.payload.len(),
                max: MAX_PAYLOAD,
            }));
        }
        buf.extend_from_slice(&self.version.to_be_bytes());
        buf.push(self.kind.0);
        buf.push(self.flags);
        buf.extend_from_slice(&self.correlation_id.0.to_be_bytes());
        buf.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        buf.extend_from_slice(&self.payload);
        Ok(())
    }

    /// Parse a frame header from exactly [`HEADER_LEN`] bytes.
    ///
    /// Returns the kind, flags, correlation id, and payload length. The
    /// payload itself is read separately by the transport. The declared length
    /// is validated before any payload memory is allocated.
    fn decode_header(
        bytes: [u8; HEADER_LEN],
    ) -> Result<(FrameKind, u8, FrameId, PayloadLen), Error> {
        let version = u16::from_be_bytes([bytes[0], bytes[1]]);
        if version != PROTOCOL_VERSION {
            return Err(Error::Framing(IpcFramingError::BadVersion {
                got: version,
                expected: PROTOCOL_VERSION,
            }));
        }
        let kind = FrameKind(bytes[2]);
        let flags = bytes[3];
        let correlation_id = FrameId(u64::from_be_bytes([
            bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11],
        ]));
        let payload_len = PayloadLen(u32::from_be_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15],
        ]));
        if payload_len.0 > MAX_PAYLOAD as u32 {
            return Err(Error::Framing(IpcFramingError::OversizedPayload {
                actual: payload_len.0,
                max: MAX_PAYLOAD as u32,
            }));
        }
        Ok((kind, flags, correlation_id, payload_len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i.wrapping_rem(251)) as u8).collect()
    }

    #[test]
    fn frame_round_trip() {
        let frame = Frame::new(FrameKind(7), FrameId(42), payload(100)).expect("valid frame");
        let mut buf = Vec::new();
        frame.encode(&mut buf).expect("encode");
        assert_eq!(buf.len(), 16 + 100);

        let header: [u8; HEADER_LEN] = buf[..16].try_into().expect("header slice");
        let (kind, _flags, correlation_id, payload_len) =
            Frame::decode_header(header).expect("decode header");
        assert_eq!(kind, FrameKind(7));
        assert_eq!(correlation_id, FrameId(42));
        assert_eq!(payload_len, PayloadLen(100));

        let body = &buf[16..];
        assert_eq!(body.len(), 100);
        assert_eq!(body, &frame.payload);
    }

    #[test]
    fn oversized_payload_rejected_at_construction() {
        let too_big = vec![0u8; MAX_PAYLOAD + 1];
        let err = Frame::new(FrameKind(1), FrameId(1), too_big).unwrap_err();
        assert!(
            matches!(err, Error::ResourceLimit(ResourceLimitError::FrameTooLarge { actual, max })
                if actual == MAX_PAYLOAD + 1 && max == MAX_PAYLOAD)
        );
    }

    #[test]
    fn exactly_max_payload_accepted() {
        let frame = Frame::new(FrameKind(1), FrameId(1), payload(MAX_PAYLOAD))
            .expect("max payload is accepted");
        assert_eq!(frame.payload.len(), MAX_PAYLOAD);
    }

    #[test]
    fn bad_version_rejected() {
        let mut header = [0u8; HEADER_LEN];
        header[0] = 1; // version = 0x0101 != PROTOCOL_VERSION (1)
        let err = Frame::decode_header(header).unwrap_err();
        assert!(
            matches!(err, Error::Framing(IpcFramingError::BadVersion { got, expected })
                if expected == PROTOCOL_VERSION && got != PROTOCOL_VERSION)
        );
    }

    #[test]
    fn oversized_length_in_header_rejected_before_allocation() {
        let mut header = [0u8; HEADER_LEN];
        header[1] = 1; // valid version so the length check is reached
        header[12] = 0xFF;
        header[13] = 0xFF; // huge payload length
        let err = Frame::decode_header(header).unwrap_err();
        assert!(matches!(
            err,
            Error::Framing(IpcFramingError::OversizedPayload { .. })
        ));
    }

    #[test]
    fn socket_path_rejects_empty_and_overlong() {
        assert!(SocketPath::new("").is_err());
        assert!(SocketPath::new(&"x".repeat(109)[..]).is_err());
        assert!(SocketPath::new("/tmp/hearth-test.sock").is_ok());
    }
}
