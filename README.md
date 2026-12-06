# Hearth — A Rust WebDAV Server

Hearth is a new Rust implementation of a WebDAV server, designed to be protocol-first and portable across operating systems, with OpenBSD as a first-class deployment target.

This repository contains a working foundation slice: an HTTP/1.1 frontend, a privileged supervisor, per-user workers, a supervisor-embedded lock service with WAL persistence, and Unix-domain-socket IPC between all components.

## Project Identity

- **Language:** Rust (edition 2024)
- **Protocol:** WebDAV (RFC 4918) over HTTP/1.1 (RFC 9110/9112)
- **Primary target:** OpenBSD (pledge/unveil sandboxing); Linux is the development platform
- **Architecture:** Privileged supervisor manages per-user workers; workers run under the target OS user's identity; HTTP frontend and workers communicate over Unix-domain sockets; lock state is owned by the supervisor and survives worker restarts

## Supported Things

| Area | Supported |
|------|-----------|
| HTTP/1.1 | ✅ Request parsing, response writing, chunked request bodies, limits |
| Authentication | ✅ HTTP Basic Auth (RFC 7617), `X-Forwarded-User` behind reverse proxy, dev-mode env var |
| WebDAV methods | ✅ OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, LOCK, UNLOCK |
| WebDAV properties | ✅ `resourcetype`, `getcontentlength`, `getlastmodified`, `getetag`, `getcontenttype`, `creationdate`, `lockdiscovery` |
| WebDAV headers | ✅ `DAV:`, `Lock-Token`, `Timeout`, `Depth`, `Overwrite`, `Destination`, `Range`, `Content-Range`, `Accept-Ranges` |
| Locking | ✅ Exclusive locks, depth-infinity collection locks, lock tokens, timeout enforcement, lock discovery |
| Dead properties | 🟡 Filesystem layer (xattr + sidecar) implemented; PROPPATCH protocol handler is a 501 stub |
| IPC | ✅ Unix-domain sockets, length-prefixed framing, peer credential verification (`SO_PEERCRED` Linux / `getpeereid` OpenBSD) |
| Platform sandboxing | ✅ OpenBSD `pledge`/`unveil` for supervisor and worker; Linux seccomp/landlock is a no-op prototype |
| Process model | ✅ One worker per OS user, supervisor-owned spawning with `setuid`/`setgid`/`initgroups`, duplicate-spawn prevention |
| Testing | ✅ Unit and integration tests for IPC, lock service, supervisor lifecycle, worker methods, filesystem safety, HTTP parsing |
| Build/test platform | ✅ Linux; OpenBSD tests must run on OpenBSD |

## Unsupported Things

| Area | Status |
|------|--------|
| PROPPATCH | ❌ Stub returns 501 |
| Shared lock scope | ❌ Worker hardcodes exclusive locks |
| `If` header / conditional requests | ❌ Not implemented |
| `DAV:displayname`, `DAV:supportedlock` properties | ❌ Missing |
| Chunked response encoding | ❌ |
| Keep-Alive / connection reuse | ❌ New connection per request |
| Digest / Bearer / OAuth2 auth | ❌ |
| Request deadlines / timeouts | ❌ |
| Idle worker termination | ❌ |
| Graceful shutdown / signal handling | ❌ |
| Streaming body IPC with backpressure | ❌ Types defined but unused |
| Linux seccomp/landlock sandboxing | ❌ Prototype only (no-op) |
| Configuration file (TOML) | ❌ `config.rs` implemented but unused by `main.rs` |
| Structured logging / metrics / health checks | ❌ |
| Max workers enforcement | ❌ Config accepted, not enforced |
| WebDAV conformance suite | ❌ No litmus/davtest integration |
| HTTP/2 | ❌ Out of scope |
| TLS termination | ❌ Use a reverse proxy |

## Things Planned for Next Commits

| Item | Priority | Notes |
|------|----------|-------|
| Worker routes LOCK/UNLOCK/discovery through supervisor IPC `LockService` | P0 | Fixes lock state lost on worker exit; removes worker-local `LockManager` |
| Worker idle timeout enforcement | P0 | Supervisor terminates idle workers after `last_completed` timeout |
| Request deadlines / timeouts | P0 | Prevents stalled workers from blocking |
| Graceful shutdown + signal handling | P0 | SIGTERM/SIGINT drain, supervisor worker drain |
| Wire `config.rs` into `main.rs` | P0 | Replace raw env var reads with TOML config loader |
| Linux seccomp/landlock sandbox | P0 | Replace no-op prototype with real filtering |
| PROPPATCH implementation | P1 | Dead property support via xattr/sidecar |
| Shared lock scope | P1 | Full RFC 4918 lock compatibility matrix in worker |
| `If` header / conditional requests | P1 | ETag and lock-token validation |
| WebDAV conformance testing | P1 | litmus/davtest integration |
| Structured logging | P2 | JSON, levels |
| Max workers enforcement | P2 | Backpressure at supervisor |

## Documentation

- `AGENTS.md` — Repository engineering rules and workflow
- `docs/architecture/` — Architecture overview, IPC design, worker lifecycle
- `docs/decisions/` — Architecture Decision Records (ADR-0001 through ADR-0014)
- `docs/protocol/scope.md` — WebDAV protocol scope decisions
- `docs/security/threat-model.md` — Threat model and security questions
- `MISSING_PARTS.md` — Detailed missing-parts inventory by component

## Development

```bash
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

Platform-specific tests (OpenBSD `pledge`/`unveil`, `getpeereid`) must be run on OpenBSD or are marked unverified per `AGENTS.md`.

## License

Apache-2.0. See [`LICENSE`](./LICENSE).
