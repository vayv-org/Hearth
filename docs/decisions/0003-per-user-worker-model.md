# ADR-0003: Use per-user workers, shared by sessions

- **Status:** Accepted
- **Date:** 2026-11-13
- **Decision owners:** Project owner
- **Related:** ADR-0001, ADR-0002, ADR-0004, ADR-0005; docs/architecture/overview.md; docs/architecture/worker-lifecycle.md

## Context

Hearth isolates user filesystem operations by running a worker under the corresponding OS user's identity and scoped to that user's home/resources. The supervisor creates workers on demand and may terminate idle workers. WebDAV lock state must outlive a worker (AGENTS.md rule 7; overview.md), so lock ownership cannot be tied to a worker's lifetime.

## Decision (accepted)

Prefer one worker per OS user, shared by that user's authenticated sessions, rather than one worker per login/session.

## Decision drivers

- Least privilege: a worker runs under one OS user and touches only that user's resources (AGENTS.md rule 4; overview.md).
- Lock state outlives workers: a single long-lived worker per user reduces worker/lifetime transitions that must preserve lock state (AGENTS.md rule 7).
- Bound resource use: one worker per user bounds per-user process and memory consumption (AGENTS.md rule 8).
- No implicit worker trust: the supervisor, not the client or frontend, selects and authenticates the worker (AGENTS.md rule 6).

## Options considered

### Option A: One worker per OS user, shared by all of that user's sessions (SELECTED)

Benefits:
- Matches overview.md current preference ("one worker per user").
- Fewer processes; less context-switch and credential-setup overhead.
- Lock state is naturally associated with the user, not a transient session; simpler to keep lock state out of worker memory (delegated to the lock service, ADR-0004).
- Easier to enforce per-user quotas and serialize state-affecting WebDAV operations.

Costs and risks:
- Concurrent sessions for one user share one worker, so requests must be serialized inside the worker; a slow request from one session blocks another session for the same user.
- A worker crash affects all sessions of that user until restarted.
- Long-lived workers accumulate state; requires idle-timeout recycling and bounded queues.

### Option B: One worker per login/session

Benefits:
- Strong session isolation; a slow or stuck request blocks only that session.
- Simple per-session lifecycle; no cross-session serialization inside the worker.

Costs and risks:
- More processes under load; higher memory and credential-setup cost (contrary to AGENTS.md rule 8).
- Lock state would have to move between per-session workers or be externalized anyway (AGENTS.md rule 7), adding complexity.
- Per-user quota enforcement is fragmented across workers.
- Does not match overview.md preference.

## Resolution of open issues (from Proposed ADR-0003)

1. Concurrent requests and session isolation — RESOLVED.
   - One worker per user, shared by that user's sessions.
   - Session isolation is enforced at the HTTP/frontend layer: each client connection authenticates to one trusted principal, and the frontend never injects session identity into worker requests.
   - The worker serializes state-affecting WebDAV requests for that user through a single in-worker queue. RFC 4918 Section 6.1 (Lock Model) statements 3–4 require that conflicting locks on the same resource not coexist and that collection membership changes preserve indirect locking; a single worker per user makes this serializable without cross-worker lock coordination.
   - If a request would block on a lock held by the same user's other session, the worker returns 423 Locked (RFC 4918 Section 11.3) rather than deadlocking.
   - Read-only requests (GET, HEAD, PROPFIND) are idempotent and may be handled concurrently where the worker allows; state mutations are serialized.

2. Worker startup serialization and duplicate-spawn prevention — RESOLVED.
   - The supervisor is the sole spawner (overview.md); the frontend never spawns workers.
   - The supervisor holds a per-user "get-or-start" mutex. Concurrent requests for the same user while no worker exists serialize on this mutex; only the first spawns, the remainder wait and reuse the same worker.
   - Duplicate spawn is prevented by an in-supervisor registry keyed by authenticated principal / target OS uid. A worker is created only if no entry exists for that user.
   - This satisfies worker-lifecycle.md invariant: concurrent requests must not create duplicate workers for the same user.

3. Worker crash/restart behavior — RESOLVED.
   - On worker crash, the supervisor restarts that user's worker on the next request for the user.
   - Lock state is owned by the lock service outside the worker (ADR-0004), so a crash does not discard valid WebDAV lock state (overview.md; AGENTS.md rule 7; RFC 4918 Section 6.1 statement 6).
   - In-flight non-idempotent operations (PUT, POST, LOCK, UNLOCK, MKCOL, COPY, MOVE, DELETE) are never silently converted to success. On worker exit mid-operation, the supervisor reports failure to the frontend, and the frontend returns an error so the client may retry (cancellation is a protocol concern, AGENTS.md rule 9). Idempotent reads may be retried.
   - A worker crash must not convert an in-progress non-idempotent operation into success (worker-lifecycle.md invariant 5).

4. Idle timeout accounting while operations are active — RESOLVED.
   - Idle time is measured from the last completed operation, not from request arrival.
   - A worker in the `Busy` state (worker-lifecycle.md candidate states) cannot be selected for idle termination. Activity = active operation in progress and/or bytes in flight on IPC.
   - Idle termination only occurs in the `Idle` state after the configured idle timeout elapses with no active operation.
   - Graceful shutdown uses a grace period that drains active operations before forced termination (worker-lifecycle.md invariants 3–4).

5. Resource quotas and per-user worker limits — RESOLVED.
   - Maximum one worker per user (by design).
   - Supervisor enforces a global maximum concurrent workers to bound memory/CPU (AGENTS.md rule 8).
   - Per-request limits (body size, XML depth/size) are enforced at the frontend/transport layer; IPC message size bounds enforced at the IPC layer (ADR-0005).
   - Per-worker request queue is bounded; overflow returns a retryable response rather than unbounded buffering.

6. Whether the worker is long-lived or recycled — RESOLVED.
   - Long-lived per user until the idle timeout expires; not created or destroyed per request.
   - Recycled only after idle expiry, supervisor restart, or crash. This avoids per-request spawn cost and reduces the number of privileged credential transitions (least privilege).

7. How authentication principals map to local OS accounts — RESOLVED.
   - The supervisor owns a trusted server-side mapping: authenticated principal → OS uid/gid/supplementary groups/home directory.
   - The mapping is established by frontend authentication and is never client-asserted (AGENTS.md rule 6; overview.md: "frontend must not select a worker based on an untrusted user ID").
   - The worker drops to the target uid/gid/groups before filesystem operations through the platform boundary adapter (ADR-0001; overview.md platform boundary).
   - Initial provisioning is static config or a small provisioning hook; dynamic OS user creation is deferred to a follow-up.

Core tension resolved: one worker per user (Option A), shared by sessions. Rationale: overview.md expresses this preference, and it best satisfies "lock state outlives workers" and least privilege. Session isolation is preserved at the frontend; cross-session conflicts for the same user are handled by in-worker serialization and 423 Locked where appropriate.

## Consequences

### Positive
- Clear ownership: supervisor owns worker lifecycle and identity; worker owns user-scoped WebDAV/domain semantics.
- Lock state externalized per ADR-0004, surviving worker restart.
- Per-user quotas and serialization are straightforward to enforce.
- Portable: principal→OS mapping is behind the platform boundary; WebDAV semantics stay OS-independent (ADR-0001).

### Negative / trade-offs
- A slow request serializes all state mutations for that user across sessions.
- A worker crash briefly disrupts all sessions for that user until restart.
- Long-lived workers require idle-timeout recycling and state-boundedness to avoid leaks.

### Security and failure implications
- Supervisor compromise exposes all worker identities; supervisor must be the smallest privileged component (AGENTS.md rule 4).
- Worker crash mid-operation must surface as error, not silent success (non-idempotent safety).
- Idle termination must respect active operations to avoid corrupting in-flight writes.
- Peer credentials on IPC must be verified so a malicious local process cannot impersonate a worker (AGENTS.md rule 6; ADR-0005).

## Validation

- Unit test: supervisor get-or-start serializes concurrent startup for same user; no duplicate worker.
- Unit test: worker in `Busy` state is not selected for idle termination; idle timer resets only on completed operation.
- Integration test: two concurrent sessions for same user; second state mutation while first holds a write lock returns 423 Locked, no deadlock.
- Integration test: kill worker mid-PUT; client receives error, lock state persists, next request restarts worker.
- Regression test: per-user worker cap enforced; overflow rejected without unbounded buffering.
- Conformance-ish: lock survives worker restart (RFC 4918 Section 6 lock model).

## Follow-up

- [ ] Dynamic OS user provisioning (principal → OS account mapping source) is deferred; static config for initial release.
- [ ] Per-session worker model may be reconsidered if cross-session serialization becomes a bottleneck; would supersede this ADR.