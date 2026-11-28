# ADR-0004: Supervisor-embedded Lock Service

- **Status:** Accepted
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0001, ADR-0002, ADR-0003, ADR-0005; RFC 4918; docs/architecture/overview.md; docs/architecture/worker-lifecycle.md

## Context

WebDAV lock state must outlive a worker process (AGENTS.md rule 7; overview.md). A logical Lock Manager is required, but whether it is a separate process, a supervisor subsystem, or a shared service was Open (overview.md). This ADR decides where lock state lives and how it survives worker termination.

## Decision drivers

- Lock state must survive worker crash, restart, and idle termination (AGENTS.md rule 7; overview.md).
- Lock validation must be authoritative and consistent across workers for the same user (RFC 4918 Section 6.1 Lock Model statements 3–4).
- Least privilege: keep the privileged surface small; the supervisor is already the privileged component (AGENTS.md rule 4).
- Prefer the smallest architecture satisfying the requirement; do not add processes without concrete need (AGENTS.md; overview.md non-goals: no microservices).
- Portable core: persistence and crash semantics must not depend on OpenBSD-specific behavior (ADR-0001).

## Options considered

### Option A: Lock service embedded in the Supervisor process (in-memory + WAL/file persistence) (SELECTED)

Benefits:
- Smallest architecture: no new process, no extra IPC trust boundary.
- Lock state inherently outlives workers because the supervisor is long-lived.
- Single authoritative lock manager per supervisor; consistent lock compatibility checks (RFC 4918 Section 9.10.5 Lock Compatibility Table).
- Crash semantics local to one process; one WAL/file to reason about.
- Fits "supervisor is a small privileged component" (AGENTS.md rule 4): lock state is supervisor-owned, not worker-owned.

Costs and risks:
- Supervisor crash loses in-memory lock state unless WAL/file persistence is durable; supervisor restart must reconcile WAL.
- Supervisor becomes more complex (lifecycle + locking); a bug in locking can affect all users.
- If the supervisor is single-process, its availability bounds lock availability (acceptable for the local server model).

### Option B: Separate lock daemon process via IPC

Benefits:
- Decouples locking from worker lifecycle; supervisor can restart without touching locks.
- Clear trust boundary; lock daemon can be audited in isolation.

Costs and risks:
- Adds a process and an IPC channel (extra trust boundary, more peer-credential validation; AGENTS.md rule 6).
- Violates "smallest architecture" and overview.md non-goal of no microservices/extra processes without concrete need.
- Two-process failure semantics are harder (daemon crash, supervisor crash, split-brain on lock ownership).
- Higher operational complexity for marginal gain at this scale.

### Option C: Per-user worker owns locks with supervisor coordination

Benefits:
- Locks colocated with the worker that uses them.

Costs and risks:
- Directly violates AGENTS.md rule 7: lock state would exist in worker memory and be lost on worker crash/restart.
- Requires supervisor coordination and external persistence anyway to satisfy "outlives workers," recreating Option A with more moving parts.
- Cross-user lock consistency is harder when locks are scattered across workers.

## Decision

Lock service is embedded in the Supervisor process, with in-memory lock state plus a write-ahead log (WAL) / append-only file for persistence across supervisor restarts.

Implementation notes (not ADR scope but recorded for traceability):
- `supervisor::LockService` owns `Mutex<HashMap<String, Vec<LockInfo>>>` and a WAL at `<runtime_dir>/wal/locks.wal`.
- WAL entries are JSON lines: `{"type":"lock",...}` and `{"type":"unlock","token":"..."}`.
- On startup, `LockService::recover()` replays the WAL to rebuild in-memory state.
- `lock()` writes WAL entry **before** acknowledging (fsync is a follow-up durability decision).
- `unlock()` writes WAL entry after removal from memory.
- Expired locks are cleaned up periodically; expired lock removal is **not** written to WAL to avoid bloat (they simply don't recover on next startup).
- Lock compatibility follows RFC 4918 Section 9.10.5: Exclusive conflicts with everything; Shared vs Shared is compatible.
- Depth-infinity locks on collections cover descendants (RFC 4918 Section 6.1 statement 4).
- Lock tokens are opaque, unguessable identifiers (RFC 4918 Section 6.5).
- Lock timeout enforcement (RFC 4918 Section 6.6) is independent of worker lifetime.

## Consequences

### Positive
- Lock state survives worker termination (crash, restart, idle) because it is not in worker memory (AGENTS.md rule 7).
- One authoritative lock manager enforces RFC 4918 Section 6.1 Lock Model: exclusive locks conflict with any other lock on the same resource; depth-infinity collection locks indirectly lock members.
- Minimal new surface: no additional process or IPC trust boundary beyond the existing supervisor-worker channel.

### Negative / trade-offs
- Supervisor restart must recover lock state from WAL/file; unrecovered state means locks may be lost (must be explicit and tested).
- Supervisor complexity grows; lock correctness bugs affect all users.
- Single supervisor = single availability point for lock operations (acceptable for the local server model).

### Security and failure implications
- Worker crash mid-lock: lock state persists in the supervisor; the lock is not released merely because the worker exited (RFC 4918 Section 6.1 statement 6: UNLOCK deletes a lock; worker exit does not).
- Lock creator/token binding: the lock service records the authenticated principal (lock creator) and enforces that only the creator (or privileged unlocker) may modify/release the lock (RFC 4918 Section 6.4). Tokens are opaque, unguessable identifiers (RFC 4918 Section 6.5).
- Lock timeouts (RFC 4918 Section 6.6) are enforced by the lock service, independent of worker lifetime.
- Supervisor crash: in-memory locks not yet flushed to WAL may be lost; WAL must be fsynced before acknowledging LOCK to limit the loss window. This is an explicit crash-semantics trade-off to be tested.
- COPY/MOVE of locked resources must respect lock compatibility (RFC 4918 Section 7.6); the lock service validates these because it is the authoritative manager.
- No implicit worker trust: workers submit lock requests over validated IPC; the lock service authenticates the caller via peer credentials (ADR-0005), never a client-asserted principal.

## Validation

- Unit test: lock compatibility matrix (exclusive vs exclusive/shared) per RFC 4918 Section 9.10.5.
- Unit test: UNLOCK with valid token deletes the lock; worker exit does not delete it.
- Unit test: depth-infinity collection lock indirectly locks members (RFC 4918 Section 6.1 statement 4).
- Integration test: kill worker while holding a lock; lock remains listed via lockdiscovery (RFC 4918 Section 6.3 / PROPFIND) and a conflicting LOCK returns 423 Locked (Section 11.3).
- Integration test: supervisor restart recovers locks from WAL/file.
- Conformance target: lock timeout handling (RFC 4918 Section 6.6) independent of worker lifetime.

## Follow-up

- [ ] WAL `fsync` durability policy: whether to fsync on every lock/unlock or batch; to be specified in implementation.
- [ ] Options B/C revisited only if lock throughput or supervisor stability requires decoupling; would supersede this ADR.