# ADR-0009: Shared Lock Scope Implementation

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** RFC 4918 §6.1, §6.2, §9.10; ADR-0004, ADR-0008

## Context

RFC 4918 defines two lock scopes:
- **Exclusive** (default): Only the lock owner may access the resource. Conflicts with any other lock (exclusive or shared).
- **Shared**: Multiple principals may hold shared locks simultaneously. Conflicts only with exclusive locks.

Currently, the worker only implements exclusive locks (`LockScope::Exclusive`). The lock service in the supervisor already supports the full compatibility matrix (Exclusive vs Exclusive = conflict, Exclusive vs Shared = conflict, Shared vs Shared = compatible), but the worker never requests shared locks.

WebDAV clients use shared locks for collaborative editing scenarios (multiple users reading, one writing).

## Decision Drivers

- **RFC 4918 compliance**: Shared locks are part of the base specification
- **Client interoperability**: Some clients request shared locks
- **Lock service ready**: Supervisor lock service already implements compatibility matrix
- **Minimal worker change**: Only need to parse `lockscope` in LOCK request and pass to supervisor

## Options Considered

### Option A: Full Shared Lock Support (SELECTED)

Parse `lockscope` element in LOCK request body, support both `exclusive` and `shared`. Pass to supervisor lock service which already handles compatibility.

**Benefits:**
- Full RFC 4918 compliance
- Minimal code change (parser + request field)
- Lock service already correct

### Option B: Exclusive Only (Current)

Continue rejecting shared lock requests with 400 Bad Request or treating as exclusive.

**Costs:**
- Non-compliant
- Clients may fail or behave unexpectedly

### Option C: Treat Shared as Exclusive

Accept shared lock requests but internally treat as exclusive.

**Costs:**
- Violates RFC 4918 (shared locks must allow concurrent shared access)
- Breaks collaborative editing use cases

## Decision

**Option A: Full Shared Lock Support**

### LOCK Request Parsing (RFC 4918 §9.10)

Request body contains:
```xml
<lockinfo xmlns="DAV:">
  <lockscope><shared/></lockscope>  <!-- or <exclusive/> -->
  <locktype><write/></locktype>
  <owner>...</owner>
</lockinfo>
```

Worker must:
1. Parse `lockscope` element → `LockScope::Exclusive` or `LockScope::Shared`
2. Default to `Exclusive` if absent (RFC 4918 §9.10: "If no lockscope is specified, the default is exclusive")
3. Include in `LockRequest` to supervisor

### Lock Compatibility Matrix (RFC 4918 §9.10.5, ADR-0004)

| Requested \ Existing | Exclusive | Shared |
|---------------------|-----------|--------|
| **Exclusive**       | Conflict  | Conflict |
| **Shared**          | Conflict  | **Compatible** |

**Already implemented in `LockService::lock()`** — supervisor handles this correctly.

### Worker Changes

1. **LOCK request parsing**: Extract `lockscope` from XML body
2. **LockRequest**: Add `lock_scope` field (already exists in `ipc/messages.rs`)
3. **Lock response**: Return appropriate `lockscope` in `lockdiscovery` response

### Client Behavior Expectations

- **Shared lock granted**: Multiple principals can hold shared locks on same resource
- **Exclusive lock requested with existing shared**: 423 Locked (conflict)
- **Shared lock requested with existing exclusive**: 423 Locked (conflict)
- **PROPFIND with shared lock**: Allowed (shared = read access)
- **GET/HEAD with shared lock**: Allowed
- **PUT/DELETE/MKCOL/COPY/MOVE with shared lock held by another**: 423 Locked (requires exclusive)

### Depth and Shared Locks

- `Depth: 0` shared lock: locks only the resource
- `Depth: infinity` shared lock on collection: locks collection + all members (shared)
- Same indirect locking rules as exclusive (RFC 4918 §6.1 statement 4)

### Lock Discovery Response

`lockdiscovery` must include `lockscope` for each active lock:
```xml
<activelock>
  <lockscope><shared/></lockscope>
  ...
</activelock>
```

### UNLOCK

- Shared locks released with UNLOCK (same as exclusive)
- Only lock owner (or privileged principal) can unlock
- Token validation unchanged

### Validation

- Unit test: LOCK with `<shared/>` → 200, lockscope=shared in response
- Unit test: Two shared locks same resource different principals → both 200
- Unit test: Shared then exclusive same resource → 423
- Unit test: Exclusive then shared same resource → 423
- Unit test: Depth:infinity shared on collection → covers members
- Unit test: PROPFIND with shared lock held by other → 200 (read allowed)
- Unit test: PUT with shared lock held by other → 423
- Integration test: Two clients collaborative read (shared locks)

---

## Consequences

### Positive
- RFC 4918 compliant lock scopes
- Enables collaborative editing use cases
- Minimal implementation effort (lock service ready)

### Negative
- Slightly more complex lock state (already handled in supervisor)
- Clients may hold many shared locks (memory, but bounded by lock limits)

### Risks
- Lock escalation: shared → exclusive not directly supported (client must unlock shared, request exclusive)
- Deadlock potential if client holds shared and waits for exclusive (client responsibility)

---

## Follow-up

- [ ] Add `lockscope` parsing in worker `handle_lock()` (XML body)
- [ ] Pass `LockScope` in `LockRequest` to supervisor
- [ ] Verify supervisor `LockService::lock()` handles shared correctly (already does)
- [ ] Update `handle_lock` response to include `lockscope` in `lockdiscovery`
- [ ] Add unit/integration tests for shared lock scenarios