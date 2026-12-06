# Hearth — Missing Parts Inventory

**Generated:** 2026-12-06  
**Source:** Source-code audit of `src/` against `docs/decisions/` ADRs, `AGENTS.md`, `docs/architecture/`, `docs/protocol/scope.md`, `docs/security/threat-model.md`.  
**Note:** Verified by reading every source file. Some ADRs marked "Proposed" are partially or fully implemented; some ADRs marked "Accepted" have significant gaps between the decision and the code.

---

## Legend

- ✅ **Done** — Implemented and tested
- 🟡 **Partial** — Started but incomplete (code exists but is unused, stubbed, or a no-op)
- ❌ **Missing** — Not implemented
- 🔄 **In Progress** — Currently being worked on
- ❓ **Open Question** — Needs design decision

---

## 1. HTTP Frontend (WebDAV Protocol Layer)

### 1.1 HTTP Transport & Parsing

| Feature | Status | Notes |
|---------|--------|-------|
| HTTP/1.1 request parsing | ✅ | `parse_request()` with limits |
| HTTP/1.1 response writing | ✅ | `HttpResponse::write_to()` |
| Chunked transfer encoding (request) | ✅ | `read_chunked_body()` |
| Chunked transfer encoding (response) | ❌ | Not implemented for large responses |
| Request line/header/body limits | ✅ | Configurable constants |
| Pipelining support | ❌ | Single request per connection |
| Keep-Alive / Connection reuse | ❌ | New connection per request |
| HTTP/2 support | ❌ | Out of scope per overview.md |

### 1.2 Authentication

| Feature | Status | Notes |
|---------|--------|-------|
| HTTP Basic Auth (RFC 7617) | ✅ | Username = numeric UID |
| `X-Forwarded-User` (proxy) | ✅ | For testing behind reverse proxy |
| `HEARTH_DEV_AUTH` dev mode | ✅ | Environment-variable override |
| Digest Auth (RFC 7616) | ❌ | |
| Bearer Token / OAuth2 | ❌ | |
| Session/cookie auth | ❌ | |
| Auth caching / rate limiting | ❌ | |

### 1.3 Request Routing & IPC

| Feature | Status | Notes |
|---------|--------|-------|
| Supervisor `get_or_start()` | ✅ | Returns worker socket path |
| Worker IPC connection | ✅ | UnixStream + peer creds verify |
| Request framing over IPC | ✅ | Length-prefixed frames |
| Response framing over IPC | ✅ | |
| Worker busy/idle tracking | ✅ | `set_busy`/`set_idle` |
| Request/response correlation IDs | ✅ | `FrameId` per request |
| Supervisor-as-request-proxy (`ForwardRequest`/`ForwardResponse`) | 🟡 | Implemented in `main.rs` but missing policy features (queues, deadlines, events) |
| Streaming request body (IPC) | ❌ | Currently buffers full body in frontend |
| Streaming response body (IPC) | ❌ | Currently buffers full body in worker |
| Backpressure propagation | ❌ | No flow control between frontend↔worker |

### 1.4 WebDAV Method Support (RFC 4918)

| Method | Status | Notes |
|--------|--------|-------|
| OPTIONS | ✅ | Returns DAV: 1,2 |
| GET | ✅ | Range requests supported |
| HEAD | ✅ | |
| PUT | ✅ | Creates parent dirs |
| DELETE | ✅ | Depth: infinity on collections |
| MKCOL | ✅ | |
| COPY | ✅ | Overwrite header |
| MOVE | ✅ | Overwrite header |
| PROPFIND | ✅ | Depth: 0, 1, infinity; allprop |
| PROPPATCH | ❌ | Stub returns 501 (`worker::handle_proppatch`) |
| LOCK | ✅ | But uses local in-memory `LockManager`, NOT supervisor `LockService` via IPC — see §11 |
| UNLOCK | ✅ | Same gap as LOCK |

### 1.5 WebDAV Properties (RFC 4918 §13-15)

| Property | Status | Notes |
|----------|--------|-------|
| `DAV:resourcetype` | ✅ | collection / file |
| `DAV:getcontentlength` | ✅ | Files only |
| `DAV:getlastmodified` | ✅ | RFC 1123 format |
| `DAV:getetag` | ✅ | inode-size-mtime hash |
| `DAV:getcontenttype` | ✅ | MIME from extension |
| `DAV:creationdate` | ✅ | birth time or mtime |
| `DAV:displayname` | ❌ | |
| `DAV:lockdiscovery` | ✅ | In LOCK response |
| `DAV:supportedlock` | ❌ | In OPTIONS response |
| Dead properties (custom) | 🟡 | `filesystem.rs` has xattr + sidecar implementation; PROPPATCH handler is stub (501) |

### 1.6 WebDAV Headers

| Header | Status | Notes |
|--------|--------|-------|
| `DAV:` (OPTIONS) | ✅ | "1, 2" |
| `Lock-Token` | ✅ | `<opaquelocktoken:...>` |
| `Timeout` | ✅ | "Second-N" or "Infinity" |
| `Depth` | ✅ | 0, 1, infinity |
| `Overwrite` | ✅ | T/F |
| `Destination` | ✅ | COPY/MOVE |
| `If` | ❌ | Conditional requests (ADR-0011) |
| `Range` / `Content-Range` | ✅ | GET partial content |
| `Accept-Ranges` | ✅ | "bytes" |

---

## 2. Supervisor

### 2.1 Worker Lifecycle Management

| Feature | Status | Notes |
|---------|--------|-------|
| Per-user worker registry | ✅ | `HashMap<PeerUid, WorkerInfo>` |
| Get-or-start with startup lock | ✅ | Prevents duplicate spawns |
| Worker states (Starting/Running/Busy/Idle/Failed/Exited) | ✅ | |
| Busy/idle transitions | ✅ | `set_busy`/`set_idle` |
| Failed worker restart | ✅ | On next request |
| Graceful idle termination | ❌ | Tracks `last_completed` but never enforces idle timeout |
| Max workers limit | 🟡 | Config accepted but not enforced |
| Worker health checks | ❌ | |
| Supervisor restart / orphan detection | ❌ | |
| Signal handling (SIGTERM, SIGINT, SIGHUP) | ❌ | |
| Graceful shutdown (drain connections) | ❌ | |

### 2.2 Process Spawning (Platform Adapter)

| Platform | Status | Notes |
|----------|--------|-------|
| Linux `fork` + `setuid`/`setgid`/`initgroups` | ✅ | `pre_exec` hook |
| Linux `SO_PEERCRED` | ✅ | `SocketPeer` impl |
| OpenBSD `fork` + `setuid`/`setgid`/`initgroups` | ✅ | `pre_exec` hook |
| OpenBSD `getpeereid` | ✅ | `SocketPeer` impl |
| OpenBSD `pledge` (worker) | ✅ | stdio rpath wpath cpath fattr unix recvfd |
| OpenBSD `unveil` (worker) | ✅ | Home dir (rwc) + runtime dir (rw) |
| OpenBSD `pledge` (supervisor) | ✅ | stdio rpath wpath cpath fattr unix proc id recvfd |
| OpenBSD `unveil` (supervisor) | ✅ | Runtime dir, WAL dir, worker binary |
| Linux seccomp / landlock | 🟡 | Prototype implemented — `apply_seccomp()` and `apply_landlock()` print notices and return `Ok()`; no real filtering |
| Chroot / filesystem confinement | 🟡 | OpenBSD unveil only; Linux prototype |

### 2.3 Supervisor Binary (`hearth supervisor`)

| Feature | Status | Notes |
|---------|--------|-------|
| Runtime dir creation | ✅ | |
| WAL dir creation | ✅ | |
| Supervisor socket bind | ✅ | `/run/hearth/supervisor.sock` |
| Socket permissions | ✅ | Linux (0o666) |
| Accept frontend connections | ✅ | Verifies peer uid == 0 |
| Handle frontend requests | ✅ | `ForwardRequest`, `LockRequest`, `UnlockRequest`, `LockDiscoveryRequest` |
| Signal handling | ❌ | |
| Graceful shutdown | ❌ | |

---

## 3. Per-User Worker

### 3.1 Worker Binary (`hearth worker`)

| Feature | Status | Notes |
|---------|--------|-------|
| Env var config (UID, GID, root, socket) | ✅ | |
| Connect to supervisor socket | ✅ | Verifies peer uid == 0 |
| OpenBSD worker sandbox | ✅ | pledge + unveil |
| Linux worker sandbox | 🟡 | Calls `LinuxWorkerSandbox::apply` (no-op prototype) |
| Worker event loop | ✅ | `run()` recv/handle/send |
| Notifications (Busy/Idle/ShuttingDown) | ✅ | |

### 3.2 Filesystem Operations (`filesystem.rs`)

| Feature | Status | Notes |
|---------|--------|-------|
| Path validation (`validated_path`) | ✅ | canonicalize + root containment |
| Symlink resolution + escape check | ✅ | Rejects escapes |
| Non-existent path for creation | ✅ | Finds nearest existing ancestor |
| SafePath operations (open, read_dir, create, remove, rename) | ✅ | |
| Descriptor-relative ops (openat) | ❌ | Uses path-based; TOCTOU risk |
| File metadata → WebDAV properties | ✅ | `ResourceProperties` |
| MIME type detection | 🟡 | Minimal extension map |
| Dead properties via xattr | ✅ | `user.dav.*` prefix |
| Dead properties via sidecar fallback | ✅ | `.hearth.props` JSON |

### 3.3 WebDAV Method Handlers (Worker)

| Method | Status | Lock Check | Notes |
|--------|--------|------------|-------|
| OPTIONS | ✅ | — | |
| GET/HEAD | ✅ | Shared | Range, 423 if locked |
| PUT | ✅ | Exclusive | Creates parents |
| DELETE | ✅ | Exclusive | Depth: infinity on collections |
| MKCOL | ✅ | Exclusive | |
| COPY | ✅ | Src: Shared, Dst: Exclusive | Overwrite header |
| MOVE | ✅ | Both: Exclusive | Overwrite header |
| PROPFIND | ✅ | Shared | Depth: 0/1/infinity |
| PROPPATCH | ❌ | — | Stub 501 |
| LOCK | ✅ | Via IPC* | Exclusive only; Depth: 0/infinity |
| UNLOCK | ✅ | Via IPC* | Token validation |

*\* Lock IPC is defined but NOT used — worker uses local in-memory `LockManager`. See §11.*

### 3.4 Lock Integration (IPC → Supervisor)

| Feature | Status | Notes |
|---------|--------|-------|
| LockRequest IPC type | ✅ | Defined in `messages.rs` |
| LockResponse IPC type | ✅ | Defined in `messages.rs` |
| UnlockRequest IPC type | ✅ | Defined in `messages.rs` |
| UnlockResponse IPC type | ✅ | Defined in `messages.rs` |
| LockDiscoveryRequest IPC type | ✅ | Defined in `messages.rs` |
| LockDiscoveryResponse IPC type | ✅ | Defined in `messages.rs` |
| Worker sends Lock IPC to supervisor | ❌ | Worker uses local `LockManager` instead |
| Supervisor `LockService` receives lock IPC | ❌ | No worker sends lock IPC to it |
| Worker-local lock cache | ✅ | In-memory `LockManager` — **should be removed** |

---

## 4. Lock Service (Supervisor-Embedded, ADR-0004)

| Feature | Status | Notes |
|---------|--------|-------|
| In-memory lock state | ✅ | `HashMap<path, Vec<LockInfo>>` |
| WAL persistence (JSON lines) | ✅ | `locks.wal` |
| WAL recovery on startup | ✅ | Replays all entries |
| WAL fsync on write | ✅ | `sync_all()` after each entry |
| Lock compatibility matrix | ✅ | Exclusive vs all; Shared vs Shared OK |
| Depth-infinity collection locks | ✅ | Covers descendants |
| Lock timeout enforcement | ✅ | `is_expired()` check |
| Lock token (opaquelocktoken) | ✅ | UUID-based |
| Lock owner binding | ✅ | `owner_uid` |
| Lock refresh (timeout extension) | ✅ | `refresh_lock()` |
| Lock discovery (PROPFIND) | ✅ | `get_locks_covering()` |
| Expired lock cleanup | ✅ | Periodic; not WAL-logged |
| Cross-user lock conflicts | ✅ | 423 Locked |

### Lock Service Gaps

| Feature | Status | Notes |
|---------|--------|-------|
| Lock scope: Shared (full) | 🟡 | Only Exclusive implemented in worker path |
| Principal-based lock ownership | ✅ | |
| `If` header lock tokens | ❌ | Conditional requests |
| Lock-null resources | ❌ | Lock on non-existent resource |
| Infinite timeout (Timeout: Infinity) | ✅ | `timeout_seconds == 0` |
| **Used by worker** | ❌ | **Critical gap — worker bypasses this entirely** |

---

## 5. IPC Protocol (ADR-0005 / ADR-0006)

| Feature | Status | Notes |
|---------|--------|-------|
| SOCK_STREAM + framing | ✅ | 16-byte header |
| Frame header (ver, kind, flags, corr_id, len) | ✅ | Big-endian |
| Message kinds (Request/Response/Notification/Lock/Unlock/Discovery) | ✅ | |
| Streaming kinds (BodyChunk*/BodyAck/BodyCancel) | 🟡 | Defined but unused |
| Max frame size (64 KiB) | ✅ | |
| Peer credential verification | ✅ | Linux SO_PEERCRED, OpenBSD getpeereid |
| Topology: Frontend → Supervisor → Worker | ✅ | Supervisor owns worker sockets |
| Request/response correlation | ✅ | |
| Notifications (worker state) | ✅ | Busy/Idle/ShuttingDown/Error |
| Streaming body (chunked frames) | ❌ | Types exist; not wired into frontend/worker |
| Flow control / backpressure | ❌ | `BodyAck` defined but unused |
| SCM_RIGHTS (fd passing) | ❌ | Deferred optimization |
| Version negotiation | ❌ | Fixed v1 |

---

## 6. Platform Boundary (ADR-0001)

| Component | Linux | OpenBSD | Notes |
|-----------|-------|---------|-------|
| `SocketPeer` (peer creds) | ✅ | ✅ | |
| `ProcessSpawner` (cred transitions) | ✅ | ✅ | |
| `pledge` | ❌ | ✅ | |
| `unveil` | ❌ | ✅ | |
| `chroot` / landlock / seccomp | 🟡 | ❌ | **Linux prototype (no-op)** |
| Signal handling | ❌ | ❌ | |
| `getpeereid` equivalent | ❌ | ✅ | Linux uses SO_PEERCRED |

---

## 7. Testing & Conformance

### 7.1 Unit/Integration Tests (Current)

| Area | Status |
|------|--------|
| IPC framing (encode/decode) | ✅ |
| IPC transport (real sockets) | ✅ |
| Lock service (create, conflict, unlock, discover) | ✅ (supervisor `LockService`) |
| Worker local `LockManager` tests | ✅ (`lock_service.rs` tests) |
| Supervisor lifecycle (get_or_start, states, restart) | ✅ |
| Worker methods (PUT, GET, DELETE, COPY, MOVE, MKCOL, PROPFIND, LOCK/UNLOCK) | ✅ |
| Filesystem path safety (traversal, symlinks) | ✅ |
| HTTP parsing (request, chunked, limits) | ✅ |
| Linux peer credentials | ✅ |
| Full pipeline (Frontend→Supervisor→Worker) | ✅ All 60 tests pass |
| **Worker uses supervisor `LockService` via IPC** | ❌ Not tested; not implemented |

### 7.2 Missing Tests

| Test | Priority |
|------|----------|
| OpenBSD peer credentials (target-only) | High |
| OpenBSD pledge/unveil (target-only) | High |
| Worker crash mid-operation (lock persistence via supervisor WAL) | High |
| Supervisor crash / WAL recovery | High |
| Idle worker termination enforcement | High |
| Concurrent sessions same user | Medium |
| Large body streaming (memory bounds) | Medium |
| PROPPATCH (when implemented) | Medium |
| WebDAV conformance suite (litmus/davtest) | High |
| Interop tests (cadaver, Windows, macOS Finder) | Medium |
| Worker → supervisor lock IPC integration | High |

### 7.3 Protocol Scope Decisions (`protocol/scope.md`)

| Decision | Status |
|----------|--------|
| WebDAV compliance class | ❓ Open |
| HTTP versions (1.1 only?) | ❓ Open |
| Live/dead property behavior | ❓ Open |
| Depth: infinity support | ✅ Yes |
| Lock scope (exclusive/shared) | 🟡 Exclusive only |
| Extensions (ACL, calendar, etc.) | ❓ Open |
| Max request/XML/body sizes | 🟡 Hardcoded limits |
| Conformance suite | ❓ Open |

---

## 8. Security (threat-model.md)

| Threat Scenario | Mitigation Status |
|-----------------|-------------------|
| Path traversal / symlink escape | ✅ `validated_path` + canonicalize |
| Forged user identity in IPC | ✅ Peer creds + supervisor-bound principal |
| Malformed/oversized IPC frame | ✅ Frame size bounds + validation |
| Worker privilege escalation | 🟡 OpenBSD pledge/unveil; Linux prototype (no-op) |
| Duplicate worker startup race | ✅ Per-user startup mutex |
| Worker killed during write | ⚠️ Non-idempotent fails; no graceful shutdown |
| Lock state lost on worker exit | ❌ **Worker uses local `LockManager` — lock state IS lost on worker exit** |
| XML/body resource exhaustion | ✅ Size limits at parse time |
| Slow client / stalled worker | ❌ No request deadlines / timeouts |
| Socket impersonation/access | ✅ Socket perms (0o660/0o666) + peer creds |

### Open Security Questions

- [ ] Frontend runs unprivileged? (Currently runs as user starting it)
- [ ] Supervisor accepts only structured, authenticated commands?
- [ ] Worker OS identity verified after spawn?
- [ ] FD/env inheritance minimized?
- [ ] Linux containment model (seccomp/landlock)?
- [ ] Lock token protection (unguessable)?
- [ ] Recovery semantics for interrupted COPY/MOVE/PUT/DELETE?

---

## 9. Operational / Production Readiness

| Feature | Status |
|---------|--------|
| Configuration file (TOML/YAML) | 🟡 `config.rs` fully implemented but **unused** by `main.rs` (env vars only) |
| Logging (structured, levels) | ❌ `eprintln!` only |
| Metrics (Prometheus) | ❌ |
| Health check endpoint | ❌ |
| Graceful shutdown (drain connections) | ❌ |
| Signal handling (SIGTERM, SIGINT, SIGHUP) | ❌ |
| Worker idle timeout enforcement | ❌ |
| Max concurrent workers enforcement | 🟡 Config accepted, not enforced |
| Log rotation | ❌ |
| TLS termination | ❌ (could use reverse proxy) |

---

## 10. ADR Status Cross-Reference

| ADR | Title | Doc Status | Implemented in Code? | Gap |
|-----|-------|------------|---------------------|-----|
| 0001 | Protocol-first portable core | Accepted | ✅ | None |
| 0002 | Unix-domain socket IPC | Accepted | ✅ | None |
| 0003 | Per-user worker model | Accepted | ✅ | Idle timeout not enforced; max workers not enforced |
| 0004 | Supervisor-embedded lock service | Accepted | ❌ | Worker bypasses supervisor `LockService`; uses local `LockManager` |
| 0005 | Unix-domain socket IPC protocol | Accepted | ✅ | Streaming frame kinds defined but unused |
| 0006 | Streaming IPC Protocol | Proposed | 🟡 | Types exist; not wired into frontend/worker/supervisor |
| 0007 | Supervisor Request Handling | Proposed | ✅ | `ForwardRequest`/`ForwardResponse` implemented; policy features (queues, deadlines, events) missing |
| 0008 | PROPPATCH & Dead Properties | Proposed | 🟡 | `filesystem.rs` dead properties done; worker handler is 501 stub |
| 0009 | Shared Lock Scope | Proposed | ❌ | Worker hardcodes `LockScope::Exclusive` |
| 0010 | Linux Sandboxing (seccomp/landlock) | Proposed | 🟡 | Prototype is a no-op |
| 0011 | If Header & Conditional Requests | Proposed | ❌ | Not implemented |
| 0012 | Graceful Shutdown | Proposed | ❌ | Not implemented |
| 0013 | Configuration File | Proposed | 🟡 | `config.rs` complete but unused |
| 0014 | HTTP Frontend Architecture | Proposed | 🟡 | Frontend exists; streaming/deadlines/shutdown/logging missing |

---

## 11. Known Architectural Inconsistencies (Critical)

These were found by reading source code against ADRs:

### Inconsistency A: Two lock services; worker uses the wrong one (Critical)

**ADR-0004 (Accepted)** mandates: lock state must outlive workers, owned by supervisor, persisted via WAL.

**Reality:** There are two lock implementations:
1. `supervisor::LockService` — WAL + fsync + recovery, owned by supervisor (the ADR-0004 implementation).
2. `lock_service::LockManager` — pure in-memory `HashMap`, no persistence.

**The worker** (`worker/mod.rs`) uses #2 (`self.lock_manager`), calling `create_lock`, `check_lock_conflict`, `delete_lock` locally. It **never** sends `LockRequest`/`UnlockRequest`/`LockDiscoveryRequest` IPC to the supervisor.

**Consequence:** Lock state is lost when a worker exits or restarts — directly violating AGENTS.md rule 7 ("Lock state outlives workers") and ADR-0004's core purpose. The supervisor's WAL persistence is effectively dead code for the current request path.

**Fix:** Route LOCK/UNLOCK/discovery through supervisor IPC; remove or deprecate the worker's local `LockManager`.

### Inconsistency B: ADR-0007 is "Proposed" but already implemented (incompletely)

The supervisor-as-request-proxy (`ForwardRequest`/`ForwardResponse`) IS implemented in `main.rs` `handle_frontend_connection` and `Supervisor::handle_forward_request`, despite ADR-0007 being Proposed. However, the policy features ADR-0007 describes (bounded queues, max concurrent requests, idle-timeout enforcement, request deadlines, `WorkerEvent` notifications) are **not** implemented. The supervisor is a passive forwarder, not an active authority.

### Inconsistency C: ADR-0013 config is fully implemented but unused

`config.rs` has a complete TOML config loader with env overrides and validation, but `main.rs` ignores it entirely and reads environment variables directly (`HEARTH_LISTEN`, `HEARTH_MAX_BODY`, etc.).

### Inconsistency D: ADR-0010 Linux sandbox is a no-op prototype

`linux_sandbox.rs` `apply_seccomp()` and `apply_landlock()` print notices and return `Ok()`. OpenBSD `pledge`/`unveil` IS fully implemented.

---

## 12. Priority Roadmap (Suggested)

### P0 — Critical (Blockers for MVP)

1. **Worker must route lock IPC to supervisor `LockService`** — Fixes AGENTS.md rule 7 / ADR-0004 violation. Remove local `LockManager` from worker.
2. **Worker idle timeout enforcement** — Supervisor must terminate idle workers.
3. **Request deadlines / timeouts** — Prevent stalled workers from blocking.
4. **Graceful shutdown** — Signal handling + drain connections.
5. **Linux sandboxing** — Replace no-op prototype with real seccomp/landlock.
6. **Wire config.rs into main.rs** — Stop using raw env vars.

### P1 — High (Correctness)

7. **PROPPATCH implementation** — Dead property support.
8. **Shared lock scope** — Full RFC 4918 lock compatibility in worker.
9. **WebDAV conformance testing** — litmus/davtest suite.
10. **`If` header / conditional requests** — ETag/lock-token validation.
11. **Large body memory bounds** — Streaming end-to-end (ADR-0006).

### P2 — Medium (Production Readiness)

12. **Structured logging** — JSON, levels.
13. **Metrics / health checks** — Prometheus + `/health`.
14. **Max workers enforcement** — Backpressure at supervisor.
15. **Signal handling** — SIGTERM/SIGINT/SIGHUP.

### P3 — Nice to Have

16. **Digest / Bearer auth** — More auth methods.
17. **SCM_RIGHTS fd passing** — Zero-copy optimization.
18. **HTTP/2** — If needed.
19. **Database-backed user directory** — If multi-host.

---

## 13. Files to Create / Modify

### New Files Needed
- `src/logging.rs` — Structured logging setup
- `src/signals.rs` — Signal handling
- `tests/conformance/` — litmus/davtest integration

### Key Files to Modify
- `src/main.rs` — Wire `Config::load()`, add signal handling, supervisor drain
- `src/supervisor/mod.rs` — Idle timeout enforcement, max workers, request deadlines, `WorkerEvent` notifications
- `src/worker/mod.rs` — PROPPATCH, shared locks, route lock IPC to supervisor, remove local `LockManager`
- `src/frontend.rs` — Streaming body, request deadlines, structured logging
- `src/ipc/transport.rs` — Wire `BodyChunk*` streaming methods into send/recv paths
- `src/platform/linux_sandbox.rs` — Real seccomp-bpf + landlock (replace no-op)
- `src/config.rs` — Already complete; just needs to be called from `main.rs`

---

*End of inventory. Update as work progresses.*