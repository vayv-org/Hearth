# ADR-0006: Streaming IPC Protocol for Large Bodies

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0002, ADR-0005, AGENTS.md rule 8 (bound resource use), AGENTS.md rule 9 (cancellation)

## Context

ADR-0005 established the basic IPC framing (length-prefixed frames, 64 KiB max frame). However, WebDAV operations can involve arbitrarily large bodies (PUT, COPY, MOVE, PROPFIND responses). The current implementation buffers the entire request/response body in memory before sending over IPC, violating AGENTS.md rule 8 (bound resource use). We need a streaming protocol extension that:

1. Allows bodies larger than `MAX_FRAME_SIZE` (64 KiB)
2. Propagates backpressure between frontend ↔ supervisor ↔ worker
3. Integrates with cancellation (client disconnect, timeout, worker crash)

## Decision Drivers

- **Bounded memory**: No component may buffer an unbounded body (AGENTS.md rule 8)
- **Backpressure**: Slow consumer must stall producer (client→frontend→supervisor→worker and reverse)
- **Cancellation**: Client disconnect / timeout / worker crash must abort in-flight transfers cleanly (AGENTS.md rule 9)
- **Compatibility**: Must work within existing frame structure (ADR-0005)
- **Portability**: No platform-specific features (ADR-0001)

## Options Considered

### Option A: Chunked Body Frames with Flow Control (SELECTED)

Extend the frame protocol with a body streaming mode:
- Request/Response frames carry `flags` bit indicating "body follows in chunks"
- Body split into `BodyChunk` frames (kind = new values)
- `BodyChunk` frames: correlation_id + chunk_sequence + is_last + payload
- Receiver acknowledges chunks via `BodyAck` frames (or implicit via read)
- Sender pauses when unacknowledged chunks exceed window (e.g., 8 chunks = 512 KiB)

**Benefits:**
- Works within existing SOCK_STREAM framing
- Explicit backpressure via ack/window
- Cancellation: sender stops on connection close or explicit cancel frame
- Compatible with existing metadata-only requests (no body chunks)

**Costs:**
- Adds frame kinds and state machine complexity
- Requires correlation between metadata frame and body chunks
- Must handle partial chunk reads/writes

### Option B: File Descriptor Passing (SCM_RIGHTS)

Pass open file descriptors over Unix socket for zero-copy transfer.

**Benefits:**
- Zero-copy for large files
- Kernel handles flow control (pipe/socket buffers)

**Costs:**
- Requires SCM_RIGHTS support (Linux: yes, OpenBSD: limited)
- Complex ownership semantics (who closes?)
- Doesn't solve streaming for generated responses (PROPFIND, LOCK discovery)
- Deferred optimization per ADR-0005 follow-up

### Option C: Temporary File Handoff

Write body to temp file, pass path over IPC.

**Benefits:**
- Simple, no protocol changes
- Bounded memory

**Costs:**
- Extra disk I/O (write + read)
- Temp file cleanup complexity
- Latency for small bodies

### Option D: Increase MAX_FRAME_SIZE

Raise limit to e.g., 10 MiB.

**Costs:**
- Violates AGENTS.md rule 8 (unbounded if client sends larger)
- No backpressure
- Doesn't solve streaming responses

## Decision

**Option A: Chunked Body Frames with Flow Control**

### Protocol Extension

#### New Frame Kinds (added to `MessageKind` enum)
| Value | Kind | Direction | Description |
|-------|------|-----------|-------------|
| 11 | `BodyChunkRequest` | Frontend→Worker | Request body chunk |
| 12 | `BodyChunkResponse` | Worker→Frontend | Response body chunk |
| 13 | `BodyAck` | Both | Acknowledge chunk receipt |
| 14 | `BodyCancel` | Both | Cancel in-flight body |

#### Extended Request/Response Frame Flags (bitmask in existing `flags` byte)
| Bit | Name | Meaning |
|-----|------|---------|
| 0 | `HAS_BODY_STREAM` | Body follows in chunk frames |
| 1 | `BODY_COMPLETE` | No body / body complete in this frame (legacy) |

#### Body Chunk Frame Payload (after standard 16-byte header)
| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | `correlation_id` (u64) — matches request/response |
| 8 | 4 | `chunk_sequence` (u32) — monotonically increasing from 0 |
| 12 | 1 | `flags` — bit 0 = `LAST_CHUNK` |
| 13 | 3 | Reserved (zero) |
| 16 | N | `payload` — chunk data (≤ MAX_PAYLOAD) |

#### Body Ack Frame Payload
| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | `correlation_id` |
| 8 | 4 | `chunk_sequence` — highest contiguous sequence received |
| 12 | 4 | Reserved |

#### Body Cancel Frame Payload
| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | `correlation_id` |
| 8 | 1 | `reason` — 0=client disconnect, 1=timeout, 2=worker crash, 3=server error |
| 9 | 7 | Reserved |

### Flow Control

- **Sliding window**: Sender may have at most `WINDOW_SIZE` unacknowledged chunks in flight.
- **Default WINDOW_SIZE**: 8 chunks (512 KiB at 64 KiB/chunk)
- **Receiver**: Sends `BodyAck` for each chunk (or cumulatively every N chunks)
- **Sender**: Pauses reading from source (HTTP client / filesystem) when window full
- **Timeout**: If ack not received within `CHUNK_ACK_TIMEOUT` (e.g., 30s), treat as failure

### Request Path (Streaming)

```
Client HTTP Request (chunked or Content-Length)
    → Frontend: parse headers, send Request frame (flags=HAS_BODY_STREAM)
    → Frontend: read HTTP body, emit BodyChunkRequest frames
    → Supervisor: forward BodyChunkRequest to Worker
    → Worker: write chunks to filesystem / process
    → Worker: send BodyAck per chunk (or cumulative)
    → Worker: send Response frame (flags=HAS_BODY_STREAM if response has body)
    → Worker: emit BodyChunkResponse frames
    → Supervisor: forward to Frontend
    → Frontend: write chunks to HTTP client
```

### Response Path (Streaming)

Symmetric: Worker sends Response frame with `HAS_BODY_STREAM`, then `BodyChunkResponse` frames.

### Cancellation

| Trigger | Action |
|---------|--------|
| Client disconnect (HTTP) | Frontend sends `BodyCancel` to worker; aborts HTTP response |
| Request deadline exceeded | Frontend sends `BodyCancel`; returns 504/408 |
| Worker crash | Supervisor detects, sends `BodyCancel` to frontend; frontend returns 502 |
| Worker timeout | Worker sends `BodyCancel` to frontend; frontend returns 504 |
| `BodyCancel` received | Stop sending chunks; release resources; close body pipes |

### Error Handling

- **Corrupted chunk** (checksum mismatch, invalid sequence): Close connection, treat as protocol error
- **Window exceeded**: Protocol violation (sender bug), close connection
- **Chunk payload > MAX_PAYLOAD**: Reject at frame decode (existing check)
- **Missing LAST_CHUNK**: Receiver times out waiting, sends cancel

### Implementation Notes

- Add `BodyChunk` variants to `ipc::messages` with encode/decode
- Extend `IpcConnection` with `send_body_chunk`, `recv_body_chunk`, `send_ack`, `send_cancel`
- Frontend: stream HTTP request body → IPC chunks (no full buffering)
- Worker: stream IPC chunks → filesystem / process → IPC chunks for response
- Supervisor: forward chunk frames transparently (no body inspection)
- Correlation ID ties metadata frame to chunk stream

### Validation

- Unit test: chunk encode/decode round-trip
- Unit test: window flow control (sender pauses when window full)
- Integration test: PUT 100 MiB file → memory stays bounded (< 10 MiB)
- Integration test: client disconnect mid-PUT → worker cancels, no partial file
- Integration test: PROPFIND large collection → streaming response, bounded memory
- Test matrix: Linux + OpenBSD

---

## Consequences

### Positive
- True streaming: memory bounded by window size, not body size
- Backpressure propagates end-to-end
- Cancellation integrated with protocol
- Works within existing ADR-0005 framing

### Negative
- Increased protocol complexity (state machine per stream)
- More frame kinds to implement/test
- Supervisor must forward chunks without blocking (async or non-blocking I/O)

### Risks
- Deadlock if ack not sent (mitigated by timeout)
- Sequence number wrap (u32, 4B chunks = 256 TiB, negligible)
- Partial write on crash: worker must handle cleanup (temp file + rename on commit)

---

## Follow-up

- [ ] Implement frame kinds and encode/decode in `ipc/messages.rs`
- [ ] Extend `IpcConnection` with streaming methods
- [ ] Update frontend `handle_connection` for streaming request/response
- [ ] Update worker `run` loop for streaming body handling
- [ ] Update supervisor to forward chunk frames (transparent)
- [ ] Add integration tests for large body streaming
- [ ] Benchmark memory usage vs body size