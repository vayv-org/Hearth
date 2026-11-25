//! IPC message types riding on top of the framed transport.
//!
//! Builds on the length-prefixed frame transport in [`crate::ipc`] and the
//! framing constants in [`crate::ipc`] (ADR-0005 framing is Proposed — not
//! binding; these message types follow that shape but can be reworked when
//! the wire format is finalized).
//!
//! No serialization library is used: messages are encoded manually into the
//! frame payload so the transport stays dependency-free.

use crate::error::{Error, ValidationError};
use crate::ipc::{Frame, FrameId, FrameKind, SocketPath};
use std::collections::BTreeMap;
use std::path::PathBuf;

// --- Message kinds ----------------------------------------------------------

/// Kinds of IPC message carried in a frame.
///
/// These values are placed in the frame header's `kind` field. The transport
/// does not interpret them; the application layer validates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum MessageKind {
    /// A request from the frontend (via supervisor) to a worker.
    Request = 1,
    /// A response from a worker back to the frontend.
    Response = 2,
    /// A notification (e.g., worker state change).
    Notification = 3,
    /// An error report.
    Error = 4,
}

impl From<MessageKind> for FrameKind {
    fn from(k: MessageKind) -> Self {
        FrameKind(k as u8)
    }
}

impl TryFrom<FrameKind> for MessageKind {
    type Error = Error;

    fn try_from(k: FrameKind) -> Result<Self, Error> {
        match k.0 {
            1 => Ok(MessageKind::Request),
            2 => Ok(MessageKind::Response),
            3 => Ok(MessageKind::Notification),
            4 => Ok(MessageKind::Error),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "message kind",
                reason: "unknown IPC message kind",
            })),
        }
    }
}

// --- Request ----------------------------------------------------------------

/// A WebDAV request forwarded over IPC.
///
/// The frontend authenticates the client and establishes a trusted principal;
/// the supervisor forwards the request to the correct worker. The worker never
/// sees the raw HTTP request — only this structured message (AGENTS.md rule 6:
/// no implicit worker trust).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Correlated with the response via the frame's correlation id.
    pub correlation_id: FrameId,
    /// The authenticated principal (OS uid) the worker runs as.
    pub principal_uid: u32,
    /// WebDAV/HTTP method (GET, PUT, LOCK, etc.).
    pub method: String,
    /// Request target path (resource path within the user's scope).
    pub path: String,
    /// Request headers (lowercased names).
    pub headers: BTreeMap<String, String>,
    /// Request body (bounded; empty for bodyless methods).
    pub body: Vec<u8>,
}

impl Request {
    /// Build a `Request` and encode it into a `Frame` of kind `Request`.
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_request(&self, &mut payload)?;
        Frame::new(MessageKind::Request.into(), self.correlation_id, payload)
    }

    /// Decode a `Request` from a `Frame` of kind `Request`.
    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::Request {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected Request",
            }));
        }
        decode_request(&frame.payload, frame.correlation_id)
    }
}

// --- Response ---------------------------------------------------------------

/// A WebDAV response sent from a worker over IPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Matches the `correlation_id` of the request this answers.
    pub correlation_id: FrameId,
    /// HTTP status code (200, 201, 423, etc.).
    pub status_code: u16,
    /// Response headers (lowercased names).
    pub headers: BTreeMap<String, String>,
    /// Response body (bounded).
    pub body: Vec<u8>,
}

impl Response {
    /// Build a `Response` and encode it into a `Frame` of kind `Response`.
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_response(&self, &mut payload)?;
        Frame::new(MessageKind::Response.into(), self.correlation_id, payload)
    }

    /// Decode a `Response` from a `Frame` of kind `Response`.
    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::Response {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected Response",
            }));
        }
        decode_response(&frame.payload, frame.correlation_id)
    }
}

// --- Notification -----------------------------------------------------------

/// A notification from a worker to the supervisor/frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// The worker has become idle (no active operations).
    Idle,
    /// The worker has become busy (an operation started).
    Busy,
    /// The worker is shutting down.
    ShuttingDown,
    /// The worker encountered an internal error.
    WorkerError { message: String },
}

impl Notification {
    pub fn into_frame(self, correlation_id: FrameId) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_notification(&self, &mut payload)?;
        Frame::new(MessageKind::Notification.into(), correlation_id, payload)
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::Notification {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected Notification",
            }));
        }
        decode_notification(&frame.payload)
    }
}

// --- Wire encoding ----------------------------------------------------------

// Simple manual binary encoding within the frame payload. All integers are
// big-endian. String/u8 prefixes are length-prefixed. No serde.

const MAX_HEADER_COUNT: usize = 64;
const MAX_HEADER_NAME_LEN: usize = 64;
const MAX_HEADER_VALUE_LEN: usize = 4096;

fn write_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_bytes(buf: &mut Vec<u8>, b: &[u8]) {
    write_u32(buf, b.len() as u32);
    buf.extend_from_slice(b);
}

fn read_u16(bytes: &[u8], pos: &mut usize) -> Result<u16, Error> {
    if *pos + 2 > bytes.len() {
        return Err(Error::Framing(
            crate::error::IpcFramingError::TruncatedPayload {
                expected: (*pos + 2) as u32,
                got: (bytes.len() - *pos) as u32,
            },
        ));
    }
    let v = u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, Error> {
    if *pos + 4 > bytes.len() {
        return Err(Error::Framing(
            crate::error::IpcFramingError::TruncatedPayload {
                expected: (*pos + 4) as u32,
                got: (bytes.len() - *pos) as u32,
            },
        ));
    }
    let v = u32::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]);
    *pos += 4;
    Ok(v)
}

fn read_u64(bytes: &[u8], pos: &mut usize) -> Result<u64, Error> {
    if *pos + 8 > bytes.len() {
        return Err(Error::Framing(
            crate::error::IpcFramingError::TruncatedPayload {
                expected: (*pos + 8) as u32,
                got: (bytes.len() - *pos) as u32,
            },
        ));
    }
    let v = u64::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
        bytes[*pos + 4],
        bytes[*pos + 5],
        bytes[*pos + 6],
        bytes[*pos + 7],
    ]);
    *pos += 8;
    Ok(v)
}

fn read_bytes(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, Error> {
    let len = read_u32(bytes, pos)? as usize;
    if *pos + len > bytes.len() {
        return Err(Error::Framing(
            crate::error::IpcFramingError::TruncatedPayload {
                expected: (*pos + len) as u32,
                got: (bytes.len() - *pos) as u32,
            },
        ));
    }
    let b = bytes[*pos..*pos + len].to_vec();
    *pos += len;
    Ok(b)
}

fn read_string(
    bytes: &[u8],
    pos: &mut usize,
    max_len: usize,
    what: &'static str,
) -> Result<String, Error> {
    let b = read_bytes(bytes, pos)?;
    if b.len() > max_len {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: what,
            reason: "exceeds maximum length",
        }));
    }
    String::from_utf8(b).map_err(|_| {
        Error::Validation(ValidationError::InvalidField {
            field: what,
            reason: "not valid UTF-8",
        })
    })
}

fn read_headers(bytes: &[u8], pos: &mut usize) -> Result<BTreeMap<String, String>, Error> {
    let count = read_u16(bytes, pos)? as usize;
    if count > MAX_HEADER_COUNT {
        return Err(Error::ResourceLimit(
            crate::error::ResourceLimitError::FrameTooLarge {
                actual: count,
                max: MAX_HEADER_COUNT,
            },
        ));
    }
    let mut headers = BTreeMap::new();
    for _ in 0..count {
        let name = read_string(bytes, pos, MAX_HEADER_NAME_LEN, "header name")?;
        let value = read_string(bytes, pos, MAX_HEADER_VALUE_LEN, "header value")?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn encode_request(req: &Request, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.principal_uid);
    write_bytes(buf, req.method.as_bytes());
    write_bytes(buf, req.path.as_bytes());
    write_u16(buf, req.headers.len() as u16);
    for (name, value) in &req.headers {
        write_bytes(buf, name.as_bytes());
        write_bytes(buf, value.as_bytes());
    }
    write_bytes(buf, &req.body);
    Ok(())
}

fn decode_request(bytes: &[u8], correlation_id: FrameId) -> Result<Request, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?; // already have it from the frame header
    let principal_uid = read_u32(bytes, &mut pos)?;
    let method = read_string(bytes, &mut pos, 16, "method")?;
    let path = read_string(bytes, &mut pos, 4096, "path")?;
    let headers = read_headers(bytes, &mut pos)?;
    let body = read_bytes(bytes, &mut pos)?;
    Ok(Request {
        correlation_id,
        principal_uid,
        method,
        path,
        headers,
        body,
    })
}

fn encode_response(resp: &Response, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    write_u16(buf, resp.status_code);
    write_u16(buf, resp.headers.len() as u16);
    for (name, value) in &resp.headers {
        write_bytes(buf, name.as_bytes());
        write_bytes(buf, value.as_bytes());
    }
    write_bytes(buf, &resp.body);
    Ok(())
}

fn decode_response(bytes: &[u8], correlation_id: FrameId) -> Result<Response, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let status_code = read_u16(bytes, &mut pos)?;
    let headers = read_headers(bytes, &mut pos)?;
    let body = read_bytes(bytes, &mut pos)?;
    Ok(Response {
        correlation_id,
        status_code,
        headers,
        body,
    })
}

fn encode_notification(n: &Notification, buf: &mut Vec<u8>) -> Result<(), Error> {
    match n {
        Notification::Idle => {
            buf.push(0);
        }
        Notification::Busy => {
            buf.push(1);
        }
        Notification::ShuttingDown => {
            buf.push(2);
        }
        Notification::WorkerError { message } => {
            buf.push(3);
            write_bytes(buf, message.as_bytes());
        }
    }
    Ok(())
}

fn decode_notification(bytes: &[u8]) -> Result<Notification, Error> {
    if bytes.is_empty() {
        return Err(Error::Validation(ValidationError::MissingRequired {
            field: "notification tag",
        }));
    }
    match bytes[0] {
        0 => Ok(Notification::Idle),
        1 => Ok(Notification::Busy),
        2 => Ok(Notification::ShuttingDown),
        3 => {
            let message = read_string(bytes, &mut 1usize, 4096, "error message")?;
            Ok(Notification::WorkerError { message })
        }
        _ => Err(Error::Validation(ValidationError::InvalidField {
            field: "notification tag",
            reason: "unknown notification tag",
        })),
    }
}

// --- SocketPath convenience -------------------------------------------------

/// The well-known socket path for the supervisor's listening socket.
///
/// The supervisor owns this socket; workers and frontends connect through it.
pub fn supervisor_socket_path() -> SocketPath {
    SocketPath::new("/run/hearth/supervisor.sock").expect("well-known socket path")
}

/// Runtime directory for per-worker sockets created by the supervisor.
pub fn worker_runtime_dir() -> PathBuf {
    std::path::PathBuf::from("/run/hearth")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_headers() -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("depth".to_string(), "infinity".to_string());
        m.insert("content-type".to_string(), "application/xml".to_string());
        m
    }

    #[test]
    fn request_round_trip() {
        let req = Request {
            correlation_id: FrameId(7),
            principal_uid: 1000,
            method: "PROPFIND".to_string(),
            path: "/documents/".to_string(),
            headers: test_headers(),
            body: vec![1, 2, 3],
        };
        let frame = req.clone().into_frame().expect("encode request");
        let decoded = Request::from_frame(&frame).expect("decode request");
        assert_eq!(decoded, req);
    }

    #[test]
    fn response_round_trip() {
        let resp = Response {
            correlation_id: FrameId(7),
            status_code: 207,
            headers: test_headers(),
            body: b"<response/>".to_vec(),
        };
        let frame = resp.clone().into_frame().expect("encode response");
        let decoded = Response::from_frame(&frame).expect("decode response");
        assert_eq!(decoded, resp);
    }

    #[test]
    fn notification_round_trip() {
        for n in [
            Notification::Idle,
            Notification::Busy,
            Notification::ShuttingDown,
            Notification::WorkerError {
                message: "boom".to_string(),
            },
        ] {
            let frame = n.clone().into_frame(FrameId(1)).expect("encode");
            let decoded = Notification::from_frame(&frame).expect("decode");
            assert_eq!(decoded, n);
        }
    }

    #[test]
    fn unknown_message_kind_rejected() {
        let frame = Frame::new(FrameKind(255), FrameId(1), vec![]).expect("frame");
        let err = Request::from_frame(&frame).unwrap_err();
        assert!(matches!(err, Error::Validation(_)));
    }

    #[test]
    fn oversized_headers_rejected() {
        // Build a frame with too many headers directly (bypassing Request::into_frame
        // which would just exceed MAX_PAYLOAD). Test that decode rejects it.
        let mut payload = Vec::new();
        write_u64(&mut payload, 1); // correlation_id
        write_u32(&mut payload, 1000); // principal_uid
        write_bytes(&mut payload, b"GET"); // method
        write_bytes(&mut payload, b"/"); // path
        write_u16(&mut payload, (MAX_HEADER_COUNT + 1) as u16); // too many headers
        for i in 0..MAX_HEADER_COUNT + 1 {
            write_bytes(&mut payload, format!("h{i}").as_bytes());
            write_bytes(&mut payload, b"v");
        }
        // Empty body
        write_u32(&mut payload, 0);

        let frame = Frame::new(MessageKind::Request.into(), FrameId(1), payload).expect("frame");
        let err = Request::from_frame(&frame).unwrap_err();
        assert!(matches!(
            err,
            Error::ResourceLimit(crate::error::ResourceLimitError::FrameTooLarge { .. })
        ));
    }
}
