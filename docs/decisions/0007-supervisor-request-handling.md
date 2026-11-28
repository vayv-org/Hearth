# ADR-0007: Supervisor Request Handling Protocol

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0002, ADR-0003, ADR-0005, ADR-0006

## Context

The supervisor currently only accepts frontend connections and logs them. It does not process any IPC messages from the frontend. The frontend currently connects directly to workers after calling `get_or_start()`. This architecture has a gap: the supervisor should be the central authority for request routing, worker lifecycle, and policy enforcement.

Per the architecture overview, the request path is:
1. Client → Frontend (HTTP)
2. Frontend → Supervisor (IPC): "give me worker for principal X"
3. Supervisor → Frontend: worker socket path
4. Frontend → Worker (IPC): WebDAV request

But the supervisor should also:
- Enforce per-user concurrency limits
- Track active operations for idle timeout
- Handle worker crash/restart during in-flight requests
- Enforce request deadlines
- Provide structured logging/auditing

## Decision Drivers

- **Central authority**: Supervisor owns worker lifecycle and routing (ADR-0003)
- **Security**: Frontend must not bypass supervisor for request handling
- **Observability**: All requests visible at supervisor for logging/metrics
- **Policy enforcement**: Rate limits, timeouts, quotas at single point
- **Failure handling**: Supervisor coordinates worker crash mid-request

## Options Considered

### Option A: Supervisor as Passive Registry (Current)

Frontend calls `get_or_start()`, then connects directly to worker. Supervisor only manages worker lifecycle.

**Costs:**
- No visibility into in-flight requests
- Can't enforce per-request policies
- Worker crash during request: frontend must handle retry logic
- Idle timeout accounting broken (supervisor doesn't know when operation starts/ends)

### Option B: Supervisor as Request Proxy (SELECTED)

Frontend sends all WebDAV requests to supervisor over IPC. Supervisor forwards to appropriate worker, tracks state, enforces policies.

**Benefits:**
- Single request entry point
- Supervisor tracks `Busy`/`Idle` per worker accurately
- Can enforce timeouts, concurrency limits, quotas
- Worker crash mid-request: supervisor coordinates retry/fail
- Structured request/response logging

**Costs:**
- Extra IPC hop (frontend→supervisor→worker)
- Supervisor becomes throughput bottleneck (mitigated: just forwards frames)
- More complex supervisor state machine

### Option C: Supervisor as Async Broker

Frontend registers interest, supervisor notifies when worker ready, then frontend connects directly. Like Option A but with async notification.

**Costs:**
- Still no in-flight visibility
- Adds complexity without solving core problems

## Decision

**Option B: Supervisor as Request Proxy**

All frontend IPC traffic goes through supervisor. Supervisor maintains per-worker request queues, tracks active operations, enforces policies.

### Protocol Extension

#### New IPC Message Kinds (Frontend ↔ Supervisor)

| Value | Kind | Direction | Description |
|-------|------|-----------|-------------|
| 15 | `ForwardRequest` | Frontend→Supervisor | Forward WebDAV request to worker |
| 16 | `ForwardResponse` | Supervisor→Frontend | Forward worker response to frontend |
| 17 | `WorkerEvent` | Supervisor→Frontend | Worker state change (started, stopped, crashed) |

#### ForwardRequest Frame Payload
| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | `correlation_id` (u64) — frontend-generated |
| 8 | 4 | `target_uid` (u32) — principal UID |
| 12 | 1 | `flags` — bit 0 = `HAS_BODY_STREAM` (ADR-0006) |
| 13 | 3 | Reserved |
| 16 | N | `request_frame` — full encoded Request frame (as per ADR-0005) |

#### ForwardResponse Frame Payload
| Offset | Size | Field |
|--------|------|-------|
| 0 | 8 | `correlation_id` (u64) — matches ForwardRequest |
| 8 | 2 | `status` (u16) — 0=OK, 1=WorkerNotFound, 2=WorkerBusy, 3=Timeout, 4=WorkerCrashed |
| 10 | 2 | `http_status` (u16) — if status=OK, the worker's HTTP status |
| 12 | 1 | `flags` — bit 0 = `HAS_BODY_STREAM` |
| 13 | 3 | Reserved |
| 16 | N | `response_frame` — full encoded Response frame (if status=OK) |

#### WorkerEvent Frame Payload
| Offset | Size | Field |
|--------|------|-------|
| 0 | 4 | `uid` (u32) |
| 4 | 1 | `event_type` — 0=WorkerStarted, 1=WorkerStopped, 2=WorkerCrashed, 3=WorkerIdleTimeout |
| 5 | 3 | Reserved |

### Supervisor State Machine (Per Worker)

```
WorkerState:
  - NoWorker: no worker for this UID
  - Starting: spawn in progress
  - Ready: worker running, no active requests
  - Busy: worker running, N active requests (N ≥ 1)
  - Stopping: graceful shutdown in progress
  - Failed: worker crashed
```

Transitions:
- `NoWorker` + request → `Starting` (spawn) → `Busy` (request queued)
- `Ready` + request → `Busy`
- `Busy` + request → `Busy` (queue)
- `Busy` - request complete → `Busy` (if N>1) or `Ready` (if N=1)
- `Ready` + idle_timeout → `Stopping` → `NoWorker`
- `Starting/Ready/Busy` + worker crash → `Failed` → `Starting` (on next request)
- `Failed` + request → `Starting` (retry spawn)

### Request Handling Flow

```
Frontend                          Supervisor                           Worker
  │                                  │                                  │
  ├── ForwardRequest(corr, uid, req)─►│                                  │
  │                                  ├── (queue if Busy, else forward)──►│
  │                                  │◄── Response/BodyChunks ───────────┤
  │◄── ForwardResponse(corr, resp)──┤                                  │
  │                                  │                                  │
```

### Concurrency Control

- **Per-worker request queue**: Bounded (configurable, default 32)
- **Max concurrent requests per worker**: Configurable (default 4)
- **Queue full**: Supervisor returns `ForwardResponse` with status=WorkerBusy (503)
- **Priority**: None (FIFO); could add priority for lock operations later

### Idle Timeout Enforcement

- Supervisor tracks `last_activity` per worker (request start/end)
- Background task scans workers every `IDLE_CHECK_INTERVAL` (e.g., 10s)
- If `now - last_activity > IDLE_TIMEOUT` and state=Ready → `Stopping`
- Graceful shutdown: send `Notification::ShuttingDown` to worker, wait `GRACE_PERIOD` (e.g., 30s), then SIGKILL

### Request Deadlines

- Frontend includes `deadline` (absolute timestamp) in `ForwardRequest` flags
- Supervisor enforces: if `now > deadline`, cancel request, return 504
- Worker also enforces local deadline (defense in depth)

### Worker Crash Mid-Request

1. Supervisor detects worker exit (IPC connection closed)
2. For each in-flight request:
   - If idempotent (GET, HEAD, OPTIONS, PROPFIND): requeue to new worker
   - If non-idempotent (PUT, DELETE, LOCK, UNLOCK, COPY, MOVE, MKCOL): return 502 to frontend
3. Spawn replacement worker on next request for that UID

### Implementation Notes

- New module `src/supervisor/request_handler.rs`
- `RequestHandler` struct holds worker registry, queues, timeout config
- Main loop: `select!` on frontend connections + worker connections + timers
- Frame forwarding is zero-copy where possible (pass `Vec<u8>` references)
- Correlation ID mapping: frontend_corr_id → worker_corr_id (supervisor allocates worker_corr_id)

### Validation

- Unit test: request queue bounds, backpressure
- Unit test: idle timeout triggers worker stop
- Integration test: concurrent requests same user → queued, not rejected
- Integration test: worker crash mid-GET → requeued, succeeds
- Integration test: worker crash mid-PUT → 502 to client
- Integration test: request deadline exceeded → 504
- Load test: 1000 concurrent requests → memory bounded, latency stable

---

## Consequences

### Positive
- Supervisor becomes true request authority
- Enables observability, policy enforcement, failure handling
- Idle timeout finally enforceable
- Clean worker crash semantics

### Negative
- Extra IPC hop (latency ~microseconds)
- Supervisor complexity increases
- Single-threaded supervisor may become bottleneck (mitigation: async I/O, or shard by UID later)

### Risks
- Supervisor crash = all workers orphaned (mitigation: supervisor restart protocol)
- Request queue memory growth under load (mitigation: bounded queue + backpressure)

---

## Follow-up

- [ ] Define `ForwardRequest`/`ForwardResponse`/`WorkerEvent` in `ipc/messages.rs`
- [ ] Implement `RequestHandler` in `src/supervisor/request_handler.rs`
- [ ] Update supervisor `main` loop to run `RequestHandler`
- [ ] Update frontend to send `ForwardRequest` instead of direct worker connection
- [ ] Update worker to receive forwarded requests (same `Request` frame inside)
- [ ] Add idle timeout background task
- [ ] Add request deadline enforcement
- [ ] Integration tests for all scenarios