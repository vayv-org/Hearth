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
    /// Lock request (LOCK method) from worker to supervisor lock service.
    LockRequest = 5,
    /// Lock response from supervisor lock service to worker.
    LockResponse = 6,
    /// Unlock request (UNLOCK method) from worker to supervisor lock service.
    UnlockRequest = 7,
    /// Unlock response from supervisor lock service to worker.
    UnlockResponse = 8,
    /// Lock discovery request from worker to supervisor lock service.
    LockDiscoveryRequest = 9,
    /// Lock discovery response from supervisor lock service to worker.
    LockDiscoveryResponse = 10,

    // --- ADR-0006: Streaming body frames ---
    /// Request body chunk (frontend→supervisor→worker).
    BodyChunkRequest = 11,
    /// Response body chunk (worker→supervisor→frontend).
    BodyChunkResponse = 12,
    /// Body chunk acknowledgment (flow control).
    BodyAck = 13,
    /// Cancel in-flight body transfer.
    BodyCancel = 14,

    // --- ADR-0007 / ADR-0014: Supervisor request proxy ---
    /// Forward WebDAV request from frontend to supervisor (for worker routing).
    ForwardRequest = 15,
    /// Forward worker response from supervisor to frontend.
    ForwardResponse = 16,
    /// Worker lifecycle event notification from supervisor to frontend.
    WorkerEvent = 17,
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
            5 => Ok(MessageKind::LockRequest),
            6 => Ok(MessageKind::LockResponse),
            7 => Ok(MessageKind::UnlockRequest),
            8 => Ok(MessageKind::UnlockResponse),
            9 => Ok(MessageKind::LockDiscoveryRequest),
            10 => Ok(MessageKind::LockDiscoveryResponse),
            11 => Ok(MessageKind::BodyChunkRequest),
            12 => Ok(MessageKind::BodyChunkResponse),
            13 => Ok(MessageKind::BodyAck),
            14 => Ok(MessageKind::BodyCancel),
            15 => Ok(MessageKind::ForwardRequest),
            16 => Ok(MessageKind::ForwardResponse),
            17 => Ok(MessageKind::WorkerEvent),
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

// --- Lock types -------------------------------------------------------------

/// Opaque lock token (RFC 4918 Section 6.5).
///
/// Tokens are unguessable identifiers used to reference a lock in UNLOCK,
/// refresh, and lock discovery requests.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LockToken(pub String);

impl LockToken {
    /// Generate a new cryptographically random lock token.
    pub fn new() -> Self {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        use std::time::{SystemTime, UNIX_EPOCH};

        let mut hasher = DefaultHasher::new();
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            .hash(&mut hasher);
        std::thread::current().id().hash(&mut hasher);
        let rand: u64 = rand::random();
        rand.hash(&mut hasher);
        LockToken(format!("opaquelocktoken:{:x}", hasher.finish()))
    }
}

impl Default for LockToken {
    fn default() -> Self {
        Self::new()
    }
}

/// Lock type per RFC 4918 Section 6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LockType {
    /// Write lock (exclusive).
    Write = 1,
}

impl TryFrom<u8> for LockType {
    type Error = Error;

    fn try_from(v: u8) -> Result<Self, Error> {
        match v {
            1 => Ok(LockType::Write),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "lock type",
                reason: "unknown lock type",
            })),
        }
    }
}

/// Lock scope per RFC 4918 Section 6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LockScope {
    /// Exclusive lock - only the lock owner may access.
    Exclusive = 1,
    /// Shared lock - multiple owners may hold compatible locks.
    Shared = 2,
}

impl TryFrom<u8> for LockScope {
    type Error = Error;

    fn try_from(v: u8) -> Result<Self, Error> {
        match v {
            1 => Ok(LockScope::Exclusive),
            2 => Ok(LockScope::Shared),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "lock scope",
                reason: "unknown lock scope",
            })),
        }
    }
}

/// Lock depth per RFC 4918 Section 6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LockDepth {
    /// Lock only the specified resource (Depth: 0).
    Zero = 0,
    /// Lock the resource and all its members recursively (Depth: infinity).
    Infinity = 1,
}

impl TryFrom<u8> for LockDepth {
    type Error = Error;

    fn try_from(v: u8) -> Result<Self, Error> {
        match v {
            0 => Ok(LockDepth::Zero),
            1 => Ok(LockDepth::Infinity),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "lock depth",
                reason: "unknown lock depth",
            })),
        }
    }
}

/// A WebDAV lock entry (RFC 4918 Section 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInfo {
    /// Opaque token identifying this lock.
    pub token: LockToken,
    /// The principal (OS uid) that owns this lock.
    pub owner_uid: u32,
    /// Lock type (write).
    pub lock_type: LockType,
    /// Lock scope (exclusive or shared).
    pub lock_scope: LockScope,
    /// Lock depth (zero or infinity).
    pub depth: LockDepth,
    /// Resource path this lock applies to (user-scoped).
    pub path: String,
    /// Lock timeout in seconds (0 = infinite per RFC 4918 Section 6.6).
    pub timeout_seconds: u64,
    /// Creation timestamp (seconds since epoch) for timeout enforcement.
    pub created_at: u64,
    /// Lock root (for depth-infinity locks, the collection path).
    pub lock_root: String,
}

impl LockInfo {
    /// Check if this lock has expired based on current time.
    pub fn is_expired(&self, now: u64) -> bool {
        if self.timeout_seconds == 0 {
            return false; // Infinite timeout
        }
        now.saturating_sub(self.created_at) >= self.timeout_seconds
    }

    /// Check if this lock conflicts with another lock per RFC 4918 Section 9.10.5.
    ///
    /// Returns true if the two locks cannot coexist on the same resource.
    pub fn conflicts_with(&self, other: &LockInfo) -> bool {
        // Different owners: check compatibility matrix
        if self.owner_uid != other.owner_uid {
            return self.conflicts_with_other_owner(other);
        }
        // Same owner: shared locks are compatible, exclusive conflicts with everything
        match (self.lock_scope, other.lock_scope) {
            (LockScope::Exclusive, _) | (_, LockScope::Exclusive) => true,
            (LockScope::Shared, LockScope::Shared) => false,
        }
    }

    /// Compatibility check for locks with different owners (RFC 4918 Section 9.10.5).
    fn conflicts_with_other_owner(&self, other: &LockInfo) -> bool {
        match (self.lock_scope, other.lock_scope) {
            // Exclusive conflicts with everything
            (LockScope::Exclusive, _) | (_, LockScope::Exclusive) => true,
            // Shared vs Shared: compatible
            (LockScope::Shared, LockScope::Shared) => false,
        }
    }

    /// Check if this lock covers a given path (for depth-infinity locks).
    pub fn covers_path(&self, path: &str) -> bool {
        if self.depth == LockDepth::Zero {
            return self.path == path;
        }
        // Depth infinity: lock covers the lock_root and all its members
        if path == self.lock_root {
            return true;
        }
        // Check if path is a descendant of lock_root
        let root = if self.lock_root.ends_with('/') {
            &self.lock_root
        } else {
            &format!("{}/", self.lock_root)
        };
        path.starts_with(root)
    }
}

/// Lock compatibility matrix entry (RFC 4918 Section 9.10.5).
///
/// This is a static reference for the compatibility table:
/// - Exclusive vs Exclusive: Conflict
/// - Exclusive vs Shared: Conflict
/// - Shared vs Exclusive: Conflict
/// - Shared vs Shared: Compatible
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockCompatibility {
    Compatible,
    Conflict,
}

impl LockCompatibility {
    /// Check compatibility between two lock scopes.
    pub fn check(scope1: LockScope, scope2: LockScope) -> Self {
        match (scope1, scope2) {
            (LockScope::Exclusive, _) | (_, LockScope::Exclusive) => LockCompatibility::Conflict,
            (LockScope::Shared, LockScope::Shared) => LockCompatibility::Compatible,
        }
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

// --- Lock Request/Response --------------------------------------------------

/// Lock request from worker to supervisor lock service (RFC 4918 Section 9.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRequest {
    /// Correlation ID for the response.
    pub correlation_id: FrameId,
    /// The authenticated principal (OS uid) requesting the lock.
    pub owner_uid: u32,
    /// Resource path to lock (user-scoped).
    pub path: String,
    /// Lock type (write).
    pub lock_type: LockType,
    /// Lock scope (exclusive or shared).
    pub lock_scope: LockScope,
    /// Lock depth (zero or infinity).
    pub depth: LockDepth,
    /// Requested timeout in seconds (0 = infinite).
    pub timeout_seconds: u64,
    /// Lock root for depth-infinity locks (the collection path).
    pub lock_root: String,
}

impl LockRequest {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_lock_request(&self, &mut payload)?;
        Frame::new(
            MessageKind::LockRequest.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::LockRequest {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected LockRequest",
            }));
        }
        decode_lock_request(&frame.payload, frame.correlation_id)
    }
}

/// Lock response from supervisor lock service to worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockResponse {
    /// Correlation ID matching the request.
    pub correlation_id: FrameId,
    /// HTTP status code (200, 201, 409, 423, etc.).
    pub status_code: u16,
    /// The lock info if successful.
    pub lock_info: Option<LockInfo>,
    /// Error message if failed.
    pub error_message: Option<String>,
}

impl LockResponse {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_lock_response(&self, &mut payload)?;
        Frame::new(
            MessageKind::LockResponse.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::LockResponse {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected LockResponse",
            }));
        }
        decode_lock_response(&frame.payload, frame.correlation_id)
    }
}

/// Unlock request from worker to supervisor lock service (RFC 4918 Section 9.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockRequest {
    /// Correlation ID for the response.
    pub correlation_id: FrameId,
    /// The authenticated principal (OS uid) requesting the unlock.
    pub owner_uid: u32,
    /// Lock token to release.
    pub token: LockToken,
}

impl UnlockRequest {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_unlock_request(&self, &mut payload)?;
        Frame::new(
            MessageKind::UnlockRequest.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::UnlockRequest {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected UnlockRequest",
            }));
        }
        decode_unlock_request(&frame.payload, frame.correlation_id)
    }
}

/// Unlock response from supervisor lock service to worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockResponse {
    /// Correlation ID matching the request.
    pub correlation_id: FrameId,
    /// HTTP status code (204, 403, 404, 409, etc.).
    pub status_code: u16,
    /// Error message if failed.
    pub error_message: Option<String>,
}

impl UnlockResponse {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_unlock_response(&self, &mut payload)?;
        Frame::new(
            MessageKind::UnlockResponse.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::UnlockResponse {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected UnlockResponse",
            }));
        }
        decode_unlock_response(&frame.payload, frame.correlation_id)
    }
}

/// Lock discovery request from worker to supervisor lock service (RFC 4918 Section 9.10.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockDiscoveryRequest {
    /// Correlation ID for the response.
    pub correlation_id: FrameId,
    /// The authenticated principal (OS uid) requesting discovery.
    pub owner_uid: u32,
    /// Resource path to discover locks for.
    pub path: String,
    /// Whether to include locks from all users (privileged) or only own locks.
    pub include_all_users: bool,
}

impl LockDiscoveryRequest {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_lock_discovery_request(&self, &mut payload)?;
        Frame::new(
            MessageKind::LockDiscoveryRequest.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::LockDiscoveryRequest {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected LockDiscoveryRequest",
            }));
        }
        decode_lock_discovery_request(&frame.payload, frame.correlation_id)
    }
}

/// Lock discovery response from supervisor lock service to worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockDiscoveryResponse {
    /// Correlation ID matching the request.
    pub correlation_id: FrameId,
    /// HTTP status code (200, 404, etc.).
    pub status_code: u16,
    /// List of locks matching the discovery request.
    pub locks: Vec<LockInfo>,
    /// Error message if failed.
    pub error_message: Option<String>,
}

impl LockDiscoveryResponse {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_lock_discovery_response(&self, &mut payload)?;
        Frame::new(
            MessageKind::LockDiscoveryResponse.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::LockDiscoveryResponse {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected LockDiscoveryResponse",
            }));
        }
        decode_lock_discovery_response(&frame.payload, frame.correlation_id)
    }
}

// --- ADR-0006: Streaming body frames ----------------------------------------

/// Request body chunk (frontend→supervisor→worker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyChunkRequest {
    /// Correlation ID matching the original request.
    pub correlation_id: FrameId,
    /// Chunk sequence number (0-based).
    pub sequence: u32,
    /// True if this is the last chunk.
    pub is_last: bool,
    /// Chunk payload.
    pub payload: Vec<u8>,
}

impl BodyChunkRequest {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_body_chunk_request(&self, &mut payload)?;
        Frame::new(
            MessageKind::BodyChunkRequest.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::BodyChunkRequest {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected BodyChunkRequest",
            }));
        }
        decode_body_chunk_request(&frame.payload, frame.correlation_id)
    }
}

/// Response body chunk (worker→supervisor→frontend).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyChunkResponse {
    /// Correlation ID matching the original request.
    pub correlation_id: FrameId,
    /// Chunk sequence number (0-based).
    pub sequence: u32,
    /// True if this is the last chunk.
    pub is_last: bool,
    /// Chunk payload.
    pub payload: Vec<u8>,
}

impl BodyChunkResponse {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_body_chunk_response(&self, &mut payload)?;
        Frame::new(
            MessageKind::BodyChunkResponse.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::BodyChunkResponse {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected BodyChunkResponse",
            }));
        }
        decode_body_chunk_response(&frame.payload, frame.correlation_id)
    }
}

/// Body chunk acknowledgment for flow control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyAck {
    /// Correlation ID matching the request/response.
    pub correlation_id: FrameId,
    /// Highest contiguous sequence number received.
    pub ack_sequence: u32,
}

impl BodyAck {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_body_ack(&self, &mut payload)?;
        Frame::new(MessageKind::BodyAck.into(), self.correlation_id, payload)
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::BodyAck {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected BodyAck",
            }));
        }
        decode_body_ack(&frame.payload, frame.correlation_id)
    }
}

/// Cancel in-flight body transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyCancel {
    /// Correlation ID of the transfer to cancel.
    pub correlation_id: FrameId,
    /// Reason for cancellation.
    pub reason: BodyCancelReason,
}

/// Reason for body cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum BodyCancelReason {
    /// Client disconnected.
    ClientDisconnect = 0,
    /// Request timeout exceeded.
    Timeout = 1,
    /// Worker crashed.
    WorkerCrash = 2,
    /// Server error.
    ServerError = 3,
}

impl BodyCancel {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_body_cancel(&self, &mut payload)?;
        Frame::new(MessageKind::BodyCancel.into(), self.correlation_id, payload)
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::BodyCancel {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected BodyCancel",
            }));
        }
        decode_body_cancel(&frame.payload, frame.correlation_id)
    }
}

// --- ADR-0007/ADR-0014: Supervisor request proxy ----------------------------

/// Forward WebDAV request from frontend to supervisor (for worker routing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardRequest {
    /// Frontend-generated correlation ID.
    pub correlation_id: FrameId,
    /// Target principal UID.
    pub target_uid: u32,
    /// Flags (bit 0 = HAS_BODY_STREAM).
    pub flags: u8,
    /// Encoded Request frame payload.
    pub request_payload: Vec<u8>,
}

impl ForwardRequest {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_forward_request(&self, &mut payload)?;
        Frame::new(
            MessageKind::ForwardRequest.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::ForwardRequest {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected ForwardRequest",
            }));
        }
        decode_forward_request(&frame.payload, frame.correlation_id)
    }
}

/// Forward worker response from supervisor to frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardResponse {
    /// Correlation ID matching the ForwardRequest.
    pub correlation_id: FrameId,
    /// Status code: 0=OK, 1=WorkerNotFound, 2=WorkerBusy, 3=Timeout, 4=WorkerCrashed.
    pub status: u8,
    /// Worker's HTTP status code (if status=OK).
    pub http_status: u16,
    /// Flags (bit 0 = HAS_BODY_STREAM).
    pub flags: u8,
    /// Encoded Response frame payload (if status=OK).
    pub response_payload: Vec<u8>,
}

impl ForwardResponse {
    pub fn into_frame(self) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_forward_response(&self, &mut payload)?;
        Frame::new(
            MessageKind::ForwardResponse.into(),
            self.correlation_id,
            payload,
        )
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::ForwardResponse {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected ForwardResponse",
            }));
        }
        decode_forward_response(&frame.payload, frame.correlation_id)
    }
}

/// Worker lifecycle event from supervisor to frontend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerEvent {
    /// Worker UID.
    pub uid: u32,
    /// Event type.
    pub event_type: WorkerEventType,
}

/// Worker event types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum WorkerEventType {
    /// Worker started and ready.
    WorkerStarted = 0,
    /// Worker stopped gracefully.
    WorkerStopped = 1,
    /// Worker crashed.
    WorkerCrashed = 2,
    /// Worker idle timeout.
    WorkerIdleTimeout = 3,
}

impl WorkerEvent {
    pub fn into_frame(self, correlation_id: FrameId) -> Result<Frame, Error> {
        let mut payload = Vec::new();
        encode_worker_event(&self, &mut payload)?;
        Frame::new(MessageKind::WorkerEvent.into(), correlation_id, payload)
    }

    pub fn from_frame(frame: &Frame) -> Result<Self, Error> {
        let kind: MessageKind = MessageKind::try_from(frame.kind)?;
        if kind != MessageKind::WorkerEvent {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "frame kind",
                reason: "expected WorkerEvent",
            }));
        }
        decode_worker_event(&frame.payload)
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

// --- Lock wire encoding -----------------------------------------------------

fn encode_lock_token(buf: &mut Vec<u8>, token: &LockToken) {
    write_bytes(buf, token.0.as_bytes());
}

fn decode_lock_token(bytes: &[u8], pos: &mut usize) -> Result<LockToken, Error> {
    let b = read_bytes(bytes, pos)?;
    let s = String::from_utf8(b).map_err(|_| {
        Error::Validation(ValidationError::InvalidField {
            field: "lock token",
            reason: "not valid UTF-8",
        })
    })?;
    Ok(LockToken(s))
}

fn encode_lock_info(buf: &mut Vec<u8>, info: &LockInfo) -> Result<(), Error> {
    encode_lock_token(buf, &info.token);
    write_u32(buf, info.owner_uid);
    write_u8(buf, info.lock_type as u8);
    write_u8(buf, info.lock_scope as u8);
    write_u8(buf, info.depth as u8);
    write_bytes(buf, info.path.as_bytes());
    write_u64(buf, info.timeout_seconds);
    write_u64(buf, info.created_at);
    write_bytes(buf, info.lock_root.as_bytes());
    Ok(())
}

fn decode_lock_info(bytes: &[u8], pos: &mut usize) -> Result<LockInfo, Error> {
    let token = decode_lock_token(bytes, pos)?;
    let owner_uid = read_u32(bytes, pos)?;
    let lock_type = LockType::try_from(read_u8(bytes, pos)?)?;
    let lock_scope = LockScope::try_from(read_u8(bytes, pos)?)?;
    let depth = LockDepth::try_from(read_u8(bytes, pos)?)?;
    let path = read_string(bytes, pos, 4096, "lock path")?;
    let timeout_seconds = read_u64(bytes, pos)?;
    let created_at = read_u64(bytes, pos)?;
    let lock_root = read_string(bytes, pos, 4096, "lock root")?;
    Ok(LockInfo {
        token,
        owner_uid,
        lock_type,
        lock_scope,
        depth,
        path,
        timeout_seconds,
        created_at,
        lock_root,
    })
}

fn write_u8(buf: &mut Vec<u8>, v: u8) {
    buf.push(v);
}

fn read_u8(bytes: &[u8], pos: &mut usize) -> Result<u8, Error> {
    if *pos >= bytes.len() {
        return Err(Error::Framing(
            crate::error::IpcFramingError::TruncatedPayload {
                expected: (*pos + 1) as u32,
                got: (bytes.len() - *pos) as u32,
            },
        ));
    }
    let v = bytes[*pos];
    *pos += 1;
    Ok(v)
}

fn encode_lock_request(req: &LockRequest, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.owner_uid);
    write_bytes(buf, req.path.as_bytes());
    write_u8(buf, req.lock_type as u8);
    write_u8(buf, req.lock_scope as u8);
    write_u8(buf, req.depth as u8);
    write_u64(buf, req.timeout_seconds);
    write_bytes(buf, req.lock_root.as_bytes());
    Ok(())
}

fn decode_lock_request(bytes: &[u8], correlation_id: FrameId) -> Result<LockRequest, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let owner_uid = read_u32(bytes, &mut pos)?;
    let path = read_string(bytes, &mut pos, 4096, "lock path")?;
    let lock_type = LockType::try_from(read_u8(bytes, &mut pos)?)?;
    let lock_scope = LockScope::try_from(read_u8(bytes, &mut pos)?)?;
    let depth = LockDepth::try_from(read_u8(bytes, &mut pos)?)?;
    let timeout_seconds = read_u64(bytes, &mut pos)?;
    let lock_root = read_string(bytes, &mut pos, 4096, "lock root")?;
    Ok(LockRequest {
        correlation_id,
        owner_uid,
        path,
        lock_type,
        lock_scope,
        depth,
        timeout_seconds,
        lock_root,
    })
}

fn encode_lock_response(resp: &LockResponse, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    write_u16(buf, resp.status_code);
    if let Some(lock_info) = &resp.lock_info {
        buf.push(1);
        encode_lock_info(buf, lock_info)?;
    } else {
        buf.push(0);
    }
    if let Some(msg) = &resp.error_message {
        write_bytes(buf, msg.as_bytes());
    } else {
        write_u32(buf, 0);
    }
    Ok(())
}

fn decode_lock_response(bytes: &[u8], correlation_id: FrameId) -> Result<LockResponse, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let status_code = read_u16(bytes, &mut pos)?;
    let has_lock_info = read_u8(bytes, &mut pos)? != 0;
    let lock_info = if has_lock_info {
        Some(decode_lock_info(bytes, &mut pos)?)
    } else {
        None
    };
    let error_message = {
        let b = read_bytes(bytes, &mut pos)?;
        if b.is_empty() {
            None
        } else {
            Some(String::from_utf8(b).map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "error message",
                    reason: "not valid UTF-8",
                })
            })?)
        }
    };
    Ok(LockResponse {
        correlation_id,
        status_code,
        lock_info,
        error_message,
    })
}

fn encode_unlock_request(req: &UnlockRequest, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.owner_uid);
    encode_lock_token(buf, &req.token);
    Ok(())
}

fn decode_unlock_request(bytes: &[u8], correlation_id: FrameId) -> Result<UnlockRequest, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let owner_uid = read_u32(bytes, &mut pos)?;
    let token = decode_lock_token(bytes, &mut pos)?;
    Ok(UnlockRequest {
        correlation_id,
        owner_uid,
        token,
    })
}

fn encode_unlock_response(resp: &UnlockResponse, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    write_u16(buf, resp.status_code);
    if let Some(msg) = &resp.error_message {
        write_bytes(buf, msg.as_bytes());
    } else {
        write_u32(buf, 0);
    }
    Ok(())
}

fn decode_unlock_response(bytes: &[u8], correlation_id: FrameId) -> Result<UnlockResponse, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let status_code = read_u16(bytes, &mut pos)?;
    let error_message = {
        let b = read_bytes(bytes, &mut pos)?;
        if b.is_empty() {
            None
        } else {
            Some(String::from_utf8(b).map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "error message",
                    reason: "not valid UTF-8",
                })
            })?)
        }
    };
    Ok(UnlockResponse {
        correlation_id,
        status_code,
        error_message,
    })
}

fn encode_lock_discovery_request(
    req: &LockDiscoveryRequest,
    buf: &mut Vec<u8>,
) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.owner_uid);
    write_bytes(buf, req.path.as_bytes());
    buf.push(if req.include_all_users { 1 } else { 0 });
    Ok(())
}

fn decode_lock_discovery_request(
    bytes: &[u8],
    correlation_id: FrameId,
) -> Result<LockDiscoveryRequest, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let owner_uid = read_u32(bytes, &mut pos)?;
    let path = read_string(bytes, &mut pos, 4096, "lock discovery path")?;
    let include_all_users = read_u8(bytes, &mut pos)? != 0;
    Ok(LockDiscoveryRequest {
        correlation_id,
        owner_uid,
        path,
        include_all_users,
    })
}

fn encode_lock_discovery_response(
    resp: &LockDiscoveryResponse,
    buf: &mut Vec<u8>,
) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    write_u16(buf, resp.status_code);
    write_u16(buf, resp.locks.len() as u16);
    for lock in &resp.locks {
        encode_lock_info(buf, lock)?;
    }
    if let Some(msg) = &resp.error_message {
        write_bytes(buf, msg.as_bytes());
    } else {
        write_u32(buf, 0);
    }
    Ok(())
}

fn decode_lock_discovery_response(
    bytes: &[u8],
    correlation_id: FrameId,
) -> Result<LockDiscoveryResponse, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let status_code = read_u16(bytes, &mut pos)?;
    let count = read_u16(bytes, &mut pos)? as usize;
    let mut locks = Vec::with_capacity(count);
    for _ in 0..count {
        locks.push(decode_lock_info(bytes, &mut pos)?);
    }
    let error_message = {
        let b = read_bytes(bytes, &mut pos)?;
        if b.is_empty() {
            None
        } else {
            Some(String::from_utf8(b).map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "error message",
                    reason: "not valid UTF-8",
                })
            })?)
        }
    };
    Ok(LockDiscoveryResponse {
        correlation_id,
        status_code,
        locks,
        error_message,
    })
}

// --- ADR-0006: Streaming body encoding --------------------------------------

fn encode_body_chunk_request(req: &BodyChunkRequest, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.sequence);
    buf.push(if req.is_last { 1 } else { 0 });
    write_bytes(buf, &req.payload);
    Ok(())
}

fn decode_body_chunk_request(
    bytes: &[u8],
    correlation_id: FrameId,
) -> Result<BodyChunkRequest, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let sequence = read_u32(bytes, &mut pos)?;
    let is_last = read_u8(bytes, &mut pos)? != 0;
    let payload = read_bytes(bytes, &mut pos)?;
    Ok(BodyChunkRequest {
        correlation_id,
        sequence,
        is_last,
        payload,
    })
}

fn encode_body_chunk_response(resp: &BodyChunkResponse, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    write_u32(buf, resp.sequence);
    buf.push(if resp.is_last { 1 } else { 0 });
    write_bytes(buf, &resp.payload);
    Ok(())
}

fn decode_body_chunk_response(
    bytes: &[u8],
    correlation_id: FrameId,
) -> Result<BodyChunkResponse, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let sequence = read_u32(bytes, &mut pos)?;
    let is_last = read_u8(bytes, &mut pos)? != 0;
    let payload = read_bytes(bytes, &mut pos)?;
    Ok(BodyChunkResponse {
        correlation_id,
        sequence,
        is_last,
        payload,
    })
}

fn encode_body_ack(ack: &BodyAck, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, ack.correlation_id.0);
    write_u32(buf, ack.ack_sequence);
    Ok(())
}

fn decode_body_ack(bytes: &[u8], correlation_id: FrameId) -> Result<BodyAck, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let ack_sequence = read_u32(bytes, &mut pos)?;
    Ok(BodyAck {
        correlation_id,
        ack_sequence,
    })
}

fn encode_body_cancel(cancel: &BodyCancel, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, cancel.correlation_id.0);
    buf.push(cancel.reason as u8);
    Ok(())
}

fn decode_body_cancel(bytes: &[u8], correlation_id: FrameId) -> Result<BodyCancel, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let reason = BodyCancelReason::try_from(read_u8(bytes, &mut pos)?).map_err(|_| {
        Error::Validation(ValidationError::InvalidField {
            field: "cancel reason",
            reason: "invalid cancel reason",
        })
    })?;
    Ok(BodyCancel {
        correlation_id,
        reason,
    })
}

impl TryFrom<u8> for BodyCancelReason {
    type Error = Error;

    fn try_from(v: u8) -> Result<Self, Error> {
        match v {
            0 => Ok(BodyCancelReason::ClientDisconnect),
            1 => Ok(BodyCancelReason::Timeout),
            2 => Ok(BodyCancelReason::WorkerCrash),
            3 => Ok(BodyCancelReason::ServerError),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "cancel reason",
                reason: "unknown cancel reason",
            })),
        }
    }
}

// --- ADR-0007/ADR-0014: Supervisor proxy encoding ---------------------------

fn encode_forward_request(req: &ForwardRequest, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, req.correlation_id.0);
    write_u32(buf, req.target_uid);
    buf.push(req.flags);
    write_bytes(buf, &req.request_payload);
    Ok(())
}

fn decode_forward_request(bytes: &[u8], correlation_id: FrameId) -> Result<ForwardRequest, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let target_uid = read_u32(bytes, &mut pos)?;
    let flags = read_u8(bytes, &mut pos)?;
    let request_payload = read_bytes(bytes, &mut pos)?;
    Ok(ForwardRequest {
        correlation_id,
        target_uid,
        flags,
        request_payload,
    })
}

fn encode_forward_response(resp: &ForwardResponse, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u64(buf, resp.correlation_id.0);
    buf.push(resp.status);
    write_u16(buf, resp.http_status);
    buf.push(resp.flags);
    write_bytes(buf, &resp.response_payload);
    Ok(())
}

fn decode_forward_response(
    bytes: &[u8],
    correlation_id: FrameId,
) -> Result<ForwardResponse, Error> {
    let mut pos = 0;
    let _cid = read_u64(bytes, &mut pos)?;
    let status = read_u8(bytes, &mut pos)?;
    let http_status = read_u16(bytes, &mut pos)?;
    let flags = read_u8(bytes, &mut pos)?;
    let response_payload = read_bytes(bytes, &mut pos)?;
    Ok(ForwardResponse {
        correlation_id,
        status,
        http_status,
        flags,
        response_payload,
    })
}

fn encode_worker_event(event: &WorkerEvent, buf: &mut Vec<u8>) -> Result<(), Error> {
    write_u32(buf, event.uid);
    buf.push(event.event_type as u8);
    Ok(())
}

fn decode_worker_event(bytes: &[u8]) -> Result<WorkerEvent, Error> {
    let mut pos = 0;
    let uid = read_u32(bytes, &mut pos)?;
    let event_type = WorkerEventType::try_from(read_u8(bytes, &mut pos)?).map_err(|_| {
        Error::Validation(ValidationError::InvalidField {
            field: "event type",
            reason: "invalid event type",
        })
    })?;
    Ok(WorkerEvent { uid, event_type })
}

impl TryFrom<u8> for WorkerEventType {
    type Error = Error;

    fn try_from(v: u8) -> Result<Self, Error> {
        match v {
            0 => Ok(WorkerEventType::WorkerStarted),
            1 => Ok(WorkerEventType::WorkerStopped),
            2 => Ok(WorkerEventType::WorkerCrashed),
            3 => Ok(WorkerEventType::WorkerIdleTimeout),
            _ => Err(Error::Validation(ValidationError::InvalidField {
                field: "event type",
                reason: "unknown event type",
            })),
        }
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
