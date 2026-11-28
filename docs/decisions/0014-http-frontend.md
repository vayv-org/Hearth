# ADR-0014: HTTP Frontend Architecture

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0001, ADR-0002, ADR-0003, ADR-0005, ADR-0006, ADR-0007, ADR-0011, ADR-0012, ADR-0013; docs/architecture/overview.md § "HTTP frontend"

## Context

The HTTP frontend is the public-facing component that terminates client connections, parses HTTP/WebDAV, authenticates requests, and routes to the supervisor. Per the architecture overview, its responsibilities are:

- Owns client-facing HTTP connections and TLS termination
- Parses HTTP and enforces transport-level limits
- Authenticates requests and establishes a trusted principal
- Routes requests to the correct worker through the supervisor
- Streams request and response bodies with backpressure
- Does not directly perform user filesystem operations

Currently, the frontend is implemented in `src/frontend.rs` but lacks a consolidated architecture decision documenting its design, protocols, and integration points.

## Decision Drivers

- **Single entry point**: All client traffic enters through frontend
- **Security boundary**: Frontend is the only internet-facing component
- **Protocol compliance**: Must implement HTTP/1.1 (RFC 9110/9112) and WebDAV (RFC 4918) correctly
- **Least privilege**: Frontend runs unprivileged; no filesystem access
- **Observability**: All requests visible for logging, metrics, audit
- **Cancellation**: Client disconnect must propagate to worker (ADR-0006, ADR-0012)

## Options Considered

### Option A: Thin HTTP Router + Supervisor Proxy (SELECTED)

Frontend parses HTTP, authenticates, then forwards structured IPC to supervisor (ADR-0007). Supervisor routes to worker. Frontend does **not** connect directly to workers.

**Benefits:**
- Supervisor is single authority for worker lifecycle, routing, policies
- Frontend stays simple (HTTP parsing, auth, IPC framing)
- All request visibility at supervisor for observability/policy
- Worker crash handling centralized at supervisor

**Costs:**
- Extra IPC hop (frontend→supervisor→worker)
- Supervisor throughput must scale

### Option B: Frontend Connects Directly to Workers (Current Partial)

Frontend calls `supervisor.get_or_start()`, gets worker socket, connects directly.

**Costs:**
- Frontend must handle worker crash/retry logic
- No central request visibility
- Idle timeout accounting broken (supervisor doesn't see request start/end)
- Duplicate worker selection logic

### Option C: Frontend Embeds Supervisor Logic

Frontend manages worker lifecycle directly.

**Costs:**
- Violates ADR-0003 (supervisor owns worker lifecycle)
- Frontend becomes privileged (needs spawn capability)
- No separation of HTTP vs lifecycle concerns

## Decision

**Option A: Thin HTTP Router + Supervisor Proxy**

The frontend is a **stateless HTTP-to-IPC translator** with authentication. All routing, lifecycle, and policy decisions live in the supervisor.

### Frontend Responsibilities

| Responsibility | Implementation |
|----------------|----------------|
| **HTTP/1.1 parsing** | `parse_request()` with limits (RFC 9110/9112) |
| **Transport limits** | Max request line, headers, body; chunked decoding |
| **Authentication** | Basic Auth (RFC 7617), `X-Forwarded-User`, `If` header parsing (ADR-0011) |
| **Request framing** | HTTP → `ForwardRequest` IPC (ADR-0007) |
| **Response framing** | `ForwardResponse` → HTTP (ADR-0007) |
| **Streaming body** | Chunked IPC frames with flow control (ADR-0006) |
| **Cancellation** | Client disconnect → `BodyCancel` / `ForwardCancel` (ADR-0006, ADR-0012) |
| **Request deadlines** | Enforce `request_timeout` (ADR-0013) |
| **Observability** | Structured logging per request (ADR-0013) |
| **Graceful shutdown** | Drain active requests on SIGTERM (ADR-0012) |

### Non-Responsibilities (Explicitly Excluded)

| Excluded | Reason |
|----------|--------|
| Worker lifecycle (spawn, stop, idle timeout) | Supervisor owns (ADR-0003) |
| Lock validation/management | Supervisor lock service (ADR-0004) |
| Filesystem operations | Worker only (ADR-0003) |
| User provisioning/UID mapping | Supervisor/config (ADR-0013) |
| TLS termination | Reverse proxy (nginx, relayd) or future ADR |
| Rate limiting / WAF | Reverse proxy or future ADR |
| Request caching | Future ADR |

### IPC Protocol (Frontend ↔ Supervisor)

Per ADR-0007, frontend sends `ForwardRequest`, receives `ForwardResponse`:

```
Frontend                          Supervisor
  │                                  │
  ├── ForwardRequest(corr, uid, req)─►│
  │                                  ├── (queue/forward to worker)
  │                                  │◄── Response/BodyChunks
  │◄── ForwardResponse(corr, resp)──┤
```

**Frame Kinds** (extend ADR-0005 `MessageKind`):
| Value | Kind | Direction |
|-------|------|-----------|
| 15 | `ForwardRequest` | Frontend→Supervisor |
| 16 | `ForwardResponse` | Supervisor→Frontend |
| 17 | `WorkerEvent` | Supervisor→Frontend |

**ForwardRequest Payload**:
- `correlation_id` (u64, frontend-generated)
- `target_uid` (u32, authenticated principal)
- `flags` (bit 0 = `HAS_BODY_STREAM`)
- `request_frame` (full encoded `Request` frame per ADR-0005)

**ForwardResponse Payload**:
- `correlation_id` (matches request)
- `status` (0=OK, 1=WorkerNotFound, 2=WorkerBusy, 3=Timeout, 4=WorkerCrashed)
- `http_status` (worker's HTTP status if OK)
- `flags` (bit 0 = `HAS_BODY_STREAM`)
- `response_frame` (encoded `Response` frame)

### Authentication

Per ADR-0011 and implementation:

| Method | Status | Notes |
|--------|--------|-------|
| HTTP Basic Auth (RFC 7617) | ✅ | Username = numeric UID |
| `X-Forwarded-User` | ✅ | Behind reverse proxy |
| `If` header parsing | ✅ | For PROPPATCH/LOCK/COPY/MOVE (ADR-0011) |
| Bearer Token / OAuth2 | ❌ | Future ADR |
| Digest Auth | ❌ | Future ADR |

**Principal → UID Mapping**: Username parsed as numeric UID. Supervisor validates UID range (ADR-0013 `min_worker_uid`/`max_worker_uid`).

### Streaming Body (ADR-0006)

| Direction | Mechanism |
|-----------|-----------|
| **Request** | HTTP chunked/Content-Length → `BodyChunkRequest` frames → Supervisor → Worker |
| **Response** | Worker → `BodyChunkResponse` → Supervisor → Frontend → HTTP chunked |
| **Flow Control** | Sliding window (8 chunks = 512 KiB), `BodyAck` per chunk |
| **Cancellation** | `BodyCancel` on client disconnect, timeout, worker crash |

### Request Deadlines (ADR-0013)

- Frontend enforces `request_timeout` (default 30s)
- Deadline included in `ForwardRequest` flags
- Supervisor/worker also enforce (defense in depth)
- On timeout: `BodyCancel` + 504 Gateway Timeout

### Graceful Shutdown (ADR-0012)

| Signal | Frontend Behavior |
|--------|-------------------|
| **SIGTERM** | Stop `accept()`, drain active requests (max `frontend_drain_timeout`), then exit |
| **SIGINT** | Immediate abort: close listener, drop active connections |
| **SIGHUP** | Reload config (if config file support) |

**Drain Logic**:
1. Set `shutting_down = true`
2. Close TCP listener
3. Track active `handle_connection` tasks
4. Allow in-flight requests to complete (up to grace period)
5. Force-close remaining after timeout

### Observability (ADR-0013)

Structured logging per request:
```json
{
  "timestamp": "2026-11-26T12:00:00Z",
  "level": "info",
  "component": "frontend",
  "correlation_id": "abc123",
  "method": "PUT",
  "path": "/file.txt",
  "uid": 1000,
  "status": 201,
  "duration_ms": 45,
  "request_bytes": 1024,
  "response_bytes": 0
}
```

**Metrics** (future): Prometheus counters for requests, errors, latency, active connections.

### Configuration (ADR-0013)

```toml
[server]
listen_addr = "127.0.0.1:8080"
max_body_size = 10_485_760
request_timeout = 30
keep_alive = false

[logging]
level = "info"
format = "json"
output = "stdout"

[shutdown]
frontend_drain_timeout = 30
```

### Error Mapping

| Condition | HTTP Status | Notes |
|-----------|-------------|-------|
| Parse error | 400 | Malformed request |
| Auth missing/invalid | 401 | WWW-Authenticate: Basic |
| Auth UID out of range | 403 | Beyond min/max worker UID |
| Request too large | 413 | `max_body_size` exceeded |
| Timeout | 504 | `request_timeout` exceeded |
| Worker not found | 502 | Supervisor status=WorkerNotFound |
| Worker busy | 503 | Supervisor status=WorkerBusy |
| Worker crashed | 502 | Supervisor status=WorkerCrashed |
| Supervisor unavailable | 503 | Connection refused |

### TLS Termination

**Decision**: Frontend does **not** terminate TLS. Deploy behind reverse proxy (nginx, relayd, haproxy) or cloud load balancer.

**Rationale**:
- Reduces frontend complexity (no cert management, no OpenSSL dependency)
- Reverse proxy provides better TLS config, OCSP stapling, HTTP/2
- Consistent with "single responsibility" for frontend

**Proxy Headers Expected**:
- `X-Forwarded-For` (client IP)
- `X-Forwarded-Proto` (https)
- `X-Forwarded-User` (authenticated user, if proxy auth)

### Testing Requirements

| Test | Priority |
|------|----------|
| HTTP/1.1 parsing (valid, limits, chunked) | Unit |
| Basic auth + X-Forwarded-User | Unit |
| If header parsing (ADR-0011) | Unit |
| ForwardRequest/Response framing | Unit |
| Streaming request body (ADR-0006) | Integration |
| Streaming response body (ADR-0006) | Integration |
| Client disconnect → BodyCancel | Integration |
| Request timeout → 504 | Integration |
| SIGTERM drain → graceful exit | Integration |
| Auth UID range enforcement | Unit |
| Error mapping table | Integration |

---

## Consequences

### Positive
- Clear separation: HTTP concerns in frontend, lifecycle/policy in supervisor
- Frontend can run unprivileged (no spawn, no filesystem)
- Supervisor has full request visibility for observability/policy
- Cancellation, streaming, deadlines work end-to-end

### Negative
- Extra IPC hop (latency ~microseconds)
- Supervisor becomes throughput bottleneck (mitigation: async I/O, frame forwarding is cheap)

### Risks
- Supervisor crash = frontend returns 503 (mitigation: supervisor restart protocol)
- Frame forwarding bugs = protocol desync (mitigation: correlation IDs, validation)

---

## Follow-up

- [ ] Update `src/frontend.rs` to send `ForwardRequest` instead of direct worker connection
- [ ] Add `ForwardRequest`/`ForwardResponse`/`WorkerEvent` to `ipc/messages.rs`
- [ ] Implement streaming body handling (ADR-0006)
- [ ] Add request deadline enforcement
- [ ] Add graceful shutdown signal handling (ADR-0012)
- [ ] Add structured logging with correlation IDs
- [ ] Add config file support (ADR-0013)
- [ ] Integration tests for all scenarios