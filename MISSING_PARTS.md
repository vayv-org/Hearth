# Hearth — Missing Parts Inventory

**Generated:** 2026-11-26  
**Updated:** 2026-11-29 (after Frontend→Supervisor→Worker pipeline + Linux sandbox prototype)  
**Source:** Architecture docs (overview.md, worker-lifecycle.md, protocol/scope.md, threat-model.md), ADRs, current implementation, chat history.

---

## Legend

- ✅ **Done** — Implemented and tested
- 🟡 **Partial** — Started but incomplete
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
| PROPPATCH | ❌ | Stub returns 501 |
| LOCK | ✅ | Via supervisor lock service |
| UNLOCK | ✅ | Via supervisor lock service |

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
| Dead properties (custom) | ❌ | PROPPATCH needed |

### 1.6 WebDAV Headers
| Header | Status | Notes |
|--------|--------|-------|
| `DAV:` (OPTIONS) | ✅ | "1, 2" |
| `Lock-Token` | ✅ | `<opaquelocktoken:...>` |
| `Timeout` | ✅ | "Second-N" or "Infinity" |
| `Depth` | ✅ | 0, 1, infinity |
| `Overwrite` | ✅ | T/F |
| `Destination` | ✅ | COPY/MOVE |
| `If` | ❌ | Conditional requests |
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
| Graceful idle termination | ❌ | No idle timeout enforcement yet |
| Max workers limit | 🟡 | Config accepted but not enforced |
| Worker health checks | ❌ | |
| Supervisor restart / orphan detection | ❌ | |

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
| Linux seccomp / landlock | 🟡 | **Prototype implemented** (see linux_sandbox.rs) |
| Chroot / filesystem confinement | 🟡 | OpenBSD unveil only; Linux prototype |

### 2.3 Supervisor Binary (`hearth supervisor`)
| Feature | Status | Notes |
|---------|--------|-------|
| Runtime dir creation | ✅ | |
| WAL dir creation | ✅ | |
| Supervisor socket bind | ✅ | `/run/hearth/supervisor.sock` |
| Socket permissions (0o660) | ✅ | Linux |
| Accept frontend connections | ✅ | Verifies peer uid == 0 |
| Handle frontend requests | ✅ | **Implemented** (ForwardRequest, LockRequest, etc.) |
| Signal handling (SIGTERM, SIGINT) | ❌ | |
| Graceful shutdown | ❌ | |

---

## 3. Per-User Worker

### 3.1 Worker Binary (`hearth worker`)
| Feature | Status | Notes |
|---------|--------|-------|
| Env var config (UID, GID, root, socket) | ✅ | |
| Connect to supervisor socket | ✅ | Verifies peer uid == 0 |
| OpenBSD worker sandbox | ✅ | pledge + unveil |
| Linux worker sandbox | 🟡 | **Prototype** (calls LinuxWorkerSandbox::apply) |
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
| LOCK | ✅ | Via IPC | Exclusive only; Depth: 0/infinity |
| UNLOCK | ✅ | Via IPC | Token validation |

### 3.4 Lock Integration (IPC → Supervisor)
| Feature | Status | Notes |
|---------|--------|-------|
| LockRequest IPC | ✅ | |
| LockResponse IPC | ✅ | |
| UnlockRequest IPC | ✅ | |
| UnlockResponse IPC | ✅ | |
| LockDiscoveryRequest IPC | ✅ | |
| LockDiscoveryResponse IPC | ✅ | |
| Worker-local lock cache | ❌ | Removed; all via IPC |

---

## 4. Lock Service (Supervisor-Embedded, ADR-0004)

| Feature | Status | Notes |
|---------|--------|-------|
| In-memory lock state | ✅ | `HashMap<path, Vec<LockInfo>>` |
| WAL persistence (JSON lines) | ✅ | `locks.wal` |
| WAL recovery on startup | ✅ | Replays all entries |
| **WAL fsync on write** | ✅ | `sync_all()` after each entry |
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
| Lock scope: Shared (full) | 🟡 | Only Exclusive implemented in worker |
| Principal-based lock ownership | ✅ | |
| `If` header lock tokens | ❌ | Conditional requests |
| Lock-null resources | ❌ | Lock on non-existent resource |
| Infinite timeout (Timeout: Infinity) | ✅ | `timeout_seconds == 0` |

---

## 5. IPC Protocol (ADR-0005)

| Feature | Status | Notes |
|---------|--------|-------|
| SOCK_STREAM + framing | ✅ | 16-byte header |
| Frame header (ver, kind, flags, corr_id, len) | ✅ | Big-endian |
| Message kinds (Request/Response/Notification/Lock/Unlock/Discovery) | ✅ | |
| Max frame size (64 KiB) | ✅ | |
| Peer credential verification | ✅ | Linux SO_PEERCRED, OpenBSD getpeereid |
| Topology: Frontend → Supervisor → Worker | ✅ | Supervisor owns worker sockets |
| Request/response correlation | ✅ | |
| Notifications (worker state) | ✅ | Busy/Idle/ShuttingDown/Error |
| **Streaming body (chunked frames)** | ❌ | Currently buffers entire body |
| **Flow control / backpressure** | ❌ | |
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
| `chroot` / landlock / seccomp | 🟡 | ❌ | **Linux prototype implemented** |
| Signal handling | ❌ | ❌ | |
| `getpeereid` equivalent | ❌ | ✅ | Linux uses SO_PEERCRED |

---

## 7. Testing & Conformance

### 7.1 Unit/Integration Tests (Current)
| Area | Status |
|------|--------|
| IPC framing (encode/decode) | ✅ |
| IPC transport (real sockets) | ✅ |
| Lock service (create, conflict, unlock, discover) | ✅ |
| Supervisor lifecycle (get_or_start, states, restart) | ✅ |
| Worker methods (PUT, GET, DELETE, COPY, MOVE, MKCOL, PROPFIND, LOCK/UNLOCK) | ✅ |
| Filesystem path safety (traversal, symlinks) | ✅ |
| HTTP parsing (request, chunked, limits) | ✅ |
| Linux peer credentials | ✅ |
| **Full pipeline (Frontend→Supervisor→Worker)** | ✅ **All 60 tests pass** |

### 7.2 Missing Tests
| Test | Priority |
|------|----------|
| OpenBSD peer credentials (target-only) | High |
| OpenBSD pledge/unveil (target-only) | High |
| Worker crash mid-operation (lock persistence) | High |
| Supervisor crash / WAL recovery | High |
| Idle worker termination | Medium |
| Concurrent sessions same user | Medium |
| Large body streaming (memory bounds) | Medium |
| PROPPATCH (when implemented) | Medium |
| WebDAV conformance suite (litmus/davtest) | High |
| Interop tests (cadaver, Windows, macOS Finder) | Medium |

### 7.3 Protocol Scope Decisions (protocol/scope.md)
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
| Worker privilege escalation | 🟡 OpenBSD pledge/unveil; Linux prototype |
| Duplicate worker startup race | ✅ Per-user startup mutex |
| Worker killed during write | ✅ Lock state survives; non-idempotent fails |
| Lock state lost on worker exit | ✅ Supervisor-embedded + WAL fsync |
| XML/body resource exhaustion | ✅ Size limits at parse time |
| Slow client / stalled worker | ❌ No request deadlines / timeouts |
| Socket impersonation/access | ✅ Socket perms (0o660) + peer creds |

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
| Configuration file (TOML/YAML) | ❌ Env vars only (config.rs has TOML parser) |
| Logging (structured, levels) | ❌ eprintln only |
| Metrics (Prometheus) | ❌ |
| Health check endpoint | ❌ |
| Graceful shutdown (drain connections) | ❌ |
| Signal handling (SIGTERM, SIGINT, SIGHUP) | ❌ |
| Worker idle timeout enforcement | ❌ |
| Max concurrent workers enforcement | 🟡 Config accepted, not enforced |
| Log rotation | ❌ |
| TLS termination | ❌ (could use reverse proxy) |

---

## 10. Priority Roadmap (Suggested)

### P0 — Critical (Blockers for MVP)
1. **Worker idle timeout enforcement** — Supervisor must terminate idle workers
2. **Request deadlines / timeouts** — Prevent stalled workers from blocking
3. **Streaming body IPC** — Chunked frames with flow control (ADR-0005)
4. **Linux sandboxing** — **Prototype done**, needs libseccomp/landlock crates
5. **Supervisor request handling** — **Done** (ForwardRequest, LockRequest, etc.)
6. **Graceful shutdown** — Signal handling + drain

### P1 — High (Correctness)
7. **PROPPATCH implementation** — Dead property support
8. **Shared lock scope** — Full RFC 4918 lock compatibility
9. **WebDAV conformance testing** — litmus/davtest suite
10. **If header / conditional requests** — ETag/lock-token validation
11. **Large body memory bounds** — Streaming end-to-end

### P2 — Medium (Production Readiness)
12. **Configuration file** — **config.rs has TOML parser**, needs integration
13. **Structured logging** — JSON, levels
14. **Metrics / health checks** — Prometheus + /health
15. **Signal handling** — SIGTERM/SIGINT/SIGHUP
16. **Max workers enforcement** — Backpressure at supervisor

### P3 — Nice to Have
17. **Digest / Bearer auth** — More auth methods
18. **SCM_RIGHTS fd passing** — Zero-copy optimization
19. **HTTP/2** — If needed
20. **Database-backed user directory** — If multi-host

---

## 11. Cross-Reference: ADR Implementation Status

| ADR | Title | Status | Implemented |
|-----|-------|--------|-------------|
| 0001 | Protocol-first portable core | ✅ Accepted | ✅ |
| 0002 | Unix-domain socket IPC | ✅ Accepted | ✅ |
| 0003 | Per-user worker model | ✅ Accepted | ✅ |
| 0004 | Supervisor-embedded lock service | ✅ Accepted | ✅ |
| 0005 | IPC protocol details | ✅ Accepted | 🟡 (streaming missing) |
| 0006 | Streaming IPC Protocol | ✅ Accepted | 🟡 |
| 0007 | Supervisor Request Handling | ✅ Accepted | ✅ |
| 0008 | PROPPATCH & Dead Properties | ✅ Proposed | ❌ (stub) |
| 0009 | Shared Lock Scope | ✅ Proposed | 🟡 |
| 0010 | Linux Sandboxing (seccomp/landlock) | ✅ Proposed | 🟡 **Prototype** |
| 0011 | If Header & Conditional Requests | ✅ Proposed | ❌ |
| 0012 | Graceful Shutdown | ✅ Proposed | ❌ |
| 0013 | Configuration File | ✅ Implemented | 🟡 (parser ready) |
| 0014 | HTTP Frontend Architecture | ✅ Implemented | ✅ |

---

## 12. Files to Create / Modify (Code Map)

### New Files Needed
- `src/platform/linux_sandbox.rs` — **Created** (prototype)
- `src/supervisor/request_handler.rs` — **Not needed** (handled in supervisor/mod.rs + main.rs)
- `src/config.rs` — **Created** (TOML parser ready)
- `src/logging.rs` — Structured logging setup
- `src/signals.rs` — Signal handling
- `tests/conformance/` — litmus/davtest integration

### Key Files to Modify
- `src/supervisor/mod.rs` — **Updated** (connection management, handle_forward_request)
- `src/frontend.rs` — Streaming body, request deadlines
- `src/worker/mod.rs` — PROPPATCH, shared locks, streaming
- `src/ipc/transport.rs` — **Updated** (added into_inner for connection reuse)
- `src/main.rs` — **Updated** (supervisor main loop, worker sandbox call)
- `src/platform/mod.rs` — **Updated** (ProcessSpawner: Send + Sync)

---

*End of inventory. Update as work progresses.*