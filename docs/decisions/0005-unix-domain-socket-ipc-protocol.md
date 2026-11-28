# ADR-0005: IPC Protocol Details (framing, topology, peer credentials)

- **Status:** Accepted
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0002, ADR-0003, ADR-0004; docs/architecture/overview.md; docs/architecture/ipc-design.md

## Context

ADR-0002 accepted Unix-domain sockets for local IPC but left Open: `SOCK_STREAM` versus `SOCK_SEQPACKET`, message framing, streaming payload strategy, descriptor passing, socket topology/ownership, and the authentication/peer-credential protocol. This ADR proposes concrete choices consistent with the architecture overview request path and AGENTS.md rules (no implicit worker trust, validate IPC messages, bind worker identity to an authenticated principal, verify peer credentials where supported, bound resource use, cancellation as a protocol concern).

## Decision drivers

- IPC is a security boundary; every message must be validated and peer identity verified (AGENTS.md rule 6; ipc-design.md Agreed).
- Worker identity is bound to the frontend-authenticated principal, never client-asserted (overview.md: frontend must not select a worker based on an untrusted user ID).
- Large request/response bodies must stream without unbounded buffering; backpressure must propagate in both directions (AGENTS.md rule 8; ipc-design.md Agreed).
- Portable across Linux and OpenBSD; no platform socket behavior leaks into the WebDAV core (ADR-0001).
- Cancellation is a protocol concern: client disconnect, timeout, and worker exit mid-operation are defined outcomes (AGENTS.md rule 9).
- Prefer smallest architecture: no extra processes; reuse the supervisor-worker socket topology.

## Options considered

### Socket type

#### A) SOCK_STREAM (SELECTED)

Benefits:
- Supported on both Linux and OpenBSD for Unix-domain sockets.
- Byte stream is simple and universally available.

Costs and risks:
- No preserved message boundaries; requires explicit framing (this ADR supplies it).

#### B) SOCK_SEQPACKET

Benefits:
- Preserves message boundaries where supported.

Costs and risks:
- Portability across target OSes must be verified (not uniformly supported for Unix-domain sockets); adds risk without solving framing, because payload size still must be bounded.
- Not selected: SOCK_STREAM is chosen for portability; framing provides boundaries in userspace.

### Framing

Length-prefixed frames: a fixed-size header (protocol version, message kind, correlation/request ID, bounded payload length, principal/worker context) followed by a payload of the declared length. Maximum frame size bounded (metadata frames small; body chunks bounded). Every frame validated against schema and length before processing.

Header layout (16 bytes, big-endian):
| Offset | Size | Field |
|--------|------|-------|
| 0      | 2    | Protocol version (u16) |
| 2      | 1    | Message kind (u8, `MessageKind` enum) |
| 3      | 1    | Flags (reserved, currently 0) |
| 4      | 8    | Correlation ID (u64) |
| 12     | 4    | Payload length (u32) |

Constants (in `crate::ipc`):
- `PROTOCOL_VERSION = 1`
- `MAX_FRAME_SIZE = 65_536` (64 KiB)
- `HEADER_LEN = 16`
- `MAX_PAYLOAD = MAX_FRAME_SIZE - HEADER_LEN`

### Streaming payload strategy

Chunked frames with flow control for large bodies:
- Request body: frontend reads from the HTTP client and forwards bounded chunks over IPC; worker signals backpressure by not reading/acknowledging; frontend pauses the client read accordingly.
- Response body: worker streams bounded chunks back; frontend forwards to the client with backpressure.
- No unbounded buffering in either direction (AGENTS.md rule 8).
- Descriptor passing (SCM_RIGHTS) or temporary-file handoff only as a later optimization where justified; not the default path.

### Topology / ownership

Frontend → Supervisor (single supervisor socket). The supervisor brokers to per-worker sockets. One socket per worker, created and owned by the supervisor, placed in a supervised runtime directory with strict filesystem permissions. The frontend does NOT connect directly to workers; it asks the supervisor for the principal's worker and the supervisor establishes/brokers the channel (overview.md request path steps 4–6; ipc-design.md topology). This keeps the supervisor as the sole identity arbiter.

### Authentication / peer-credential protocol

- On each new IPC connection, the acceptor verifies peer credentials: `SO_PEERCRED`-equivalent (Linux) / `getpeereid` (OpenBSD) on the Unix-domain socket, mapping the connecting pid/uid to a known role (frontend or worker for user X).
- Worker identity = the frontend-authenticated principal, established during authentication and bound by the supervisor when the worker is started. The worker never asserts its own principal; the supervisor binds principal → worker → OS uid at spawn.
- All IPC messages are validated: frame length within bounds, message kind known, correlation ID tracked, principal matches the worker's bound identity.
- Malformed frames or credential mismatches close the connection and are treated as protocol errors, not retried blindly.

### Failure semantics

- Peer disconnect: in-flight operation aborted; resources released; the peer's pending requests fail.
- Malformed frame: connection closed, logged, counted as a protocol error.
- Worker crash: supervisor detects exit, marks worker `Failed`/`Exited`, restarts on next request; in-flight non-idempotent operations fail to the client (never silent success); lock state persists (ADR-0004).
- Frontend cancellation: client disconnect or timeout cancels the IPC operation; worker stops and releases locks/handles per RFC 4918 (lock timeout Section 6.6 governs lock release, not client disconnect).
- Timeout: per-operation deadline in the envelope; exceeded operations are cancelled and errored.
- Partial write: framed length allows detection; incomplete frames are not processed.
- Retry safety: idempotent reads may be retried; non-idempotent writes are not silently retried by the server (client decides).
- Graceful shutdown: grace period drains active operations; forced termination after grace.

## Decision

Accepted: SOCK_STREAM, length-prefixed framed envelope, chunked streaming with flow control, SCM_RIGHTS only as later optimization, frontend→supervisor→worker topology, peer-credential verification + supervisor-bound principal identity.

Implementation notes (not ADR scope but recorded for traceability):
- `crate::ipc::Frame` implements the framing.
- `crate::ipc::transport::{IpcListener, IpcConnection}` wraps `UnixListener`/`UnixStream` with `send_frame`/`recv_frame`.
- `crate::ipc::messages` defines `MessageKind` enum carried in the header's kind field.
- `crate::platform::SocketPeer` trait abstracts peer credential lookup (`SO_PEERCRED` on Linux, `getpeereid` on OpenBSD).
- Supervisor creates per-worker sockets in `/run/hearth/worker-<uid>.sock` with strict permissions.
- `FrameId` correlation IDs are allocated by the supervisor (`next_correlation_id`).

## Consequences

### Positive
- Single, reviewable framing and validation layer.
- Peer credentials + bound principal prevent a local process from impersonating a worker or frontend (AGENTS.md rule 6).
- Streaming with flow control bounds memory for large bodies (AGENTS.md rule 8).
- Topology keeps supervisor as the sole worker selector and identity arbiter (overview.md).
- Portable: `SOCK_STREAM` and `getpeereid`/`SO_PEERCRED` exist on both Linux and OpenBSD; platform-specific calls live behind the platform boundary adapter (ADR-0001).

### Negative / trade-offs
- `SOCK_STREAM` requires userspace framing and length validation; a bug there can desynchronize the stream.
- Flow control across frontend↔supervisor↔worker adds latency for large bodies; acceptable and bounded.
- Peer-credential APIs differ slightly between Linux and OpenBSD; the adapter must abstract them without leaking types into the core.

### Security and failure implications
- No implicit worker trust: the supervisor authenticates the worker's peer credential and binds it to the principal it issued; workers cannot choose their own identity.
- Bounded frame and queue sizes prevent memory exhaustion from a malicious or misbehaving peer (AGENTS.md rule 8).
- Cancellation paths (client disconnect, timeout, worker exit) must all release locks/resources and not convert non-idempotent ops to success (AGENTS.md rule 9; worker-lifecycle.md invariant 5).
- Socket file permissions and directory ownership restrict which local users can connect (least privilege; AGENTS.md rule 4).

## Validation

- Unit test: frame encode/decode round-trip, length-bound enforcement, malformed-frame rejection.
- Unit test: peer-credential verification maps pid/uid to expected role on Linux and OpenBSD (OpenBSD tests marked target-only).
- Integration test: large body (above buffer) streams over IPC without unbounded memory growth and backpressure stalls the sender.
- Integration test: worker crash mid-operation fails the client request, does not silently succeed, and lock state persists.
- Integration test: frontend cancellation (client disconnect) aborts the IPC operation and releases resources.
- Integration test: graceful shutdown drains active operations within the grace period.
- Test matrix: both Linux and OpenBSD where the target OS is available; otherwise marked unverified per AGENTS.md workflow.

## Follow-up

- [ ] Descriptor passing (SCM_RIGHTS) / temporary-file handoff for zero-copy large bodies: deferred; only if profiling shows chunked framing is a bottleneck.
- [ ] Version negotiation and frame-header extension: initial version fixed; backward-compatible extension in a later ADR.
- [ ] Exact WAL/file durability for lock state belongs to ADR-0004 implementation, not this IPC ADR.