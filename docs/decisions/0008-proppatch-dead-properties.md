# ADR-0008: PROPPATCH and Dead Property Support

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** RFC 4918 §12 (PROPPATCH), RFC 4918 §13-15 (Properties), ADR-0003, ADR-0004

## Context

WebDAV requires `PROPPATCH` (RFC 4918 §12) for setting/removing dead properties (custom user-defined properties) and some live properties. Currently, the worker returns 501 Not Implemented for PROPPATCH.

Dead properties are arbitrary name/value pairs stored per-resource, persisted alongside the resource. They differ from live properties (e.g., `getcontentlength`, `getetag`) which are computed from filesystem metadata.

## Decision Drivers

- **RFC 4918 compliance**: PROPPATCH is required for Class 2 WebDAV servers
- **Interoperability**: Clients (cadaver, Windows, macOS Finder) use dead properties for custom metadata
- **Persistence**: Dead properties must survive server restart
- **Performance**: Property storage must not degrade filesystem operations
- **Locking**: Property modifications must respect locks (RFC 4918 §12.2)

## Options Considered

### Option A: Extended Attributes (xattr) (SELECTED for Linux)

Store dead properties as filesystem extended attributes on the resource file/directory.

**Benefits:**
- Native filesystem feature (Linux, OpenBSD, macOS)
- Atomic with file operations (rename preserves xattrs)
- No separate storage needed
- Efficient for small properties (< 64 KiB typical xattr limit)

**Costs:**
- Size limits per xattr and total per file (varies by filesystem)
- Not all filesystems support xattrs (e.g., some network FS)
- Requires `CAP_DAC_OVERRIDE` or file ownership to write
- OpenBSD xattr support differs (EA vs xattr)

### Option B: Sidecar Files (`.hearth.props`)

Store properties in a hidden JSON file alongside each resource (e.g., `file.txt.hearth.props`).

**Benefits:**
- Works on any filesystem
- No size limits (within reason)
- Portable, inspectable

**Costs:**
- Extra filesystem operations (read sidecar on every PROPFIND)
- Race conditions on concurrent access
- Rename/move must handle sidecar
- Cleanup of orphaned sidecars

### Option C: SQLite Database

Central database mapping (uid, path) → properties JSON.

**Benefits:**
- Unlimited size, querying, indexing
- ACID transactions
- Single source of truth

**Costs:**
- Extra dependency (sqlite)
- Separate persistence layer
- Migration complexity
- Overkill for typical dead property usage

### Option D: In-Memory + WAL (Like Lock Service)

Embedded in supervisor, persisted via WAL.

**Benefits:**
- Consistent with lock service architecture
- Survives worker restarts

**Costs:**
- Supervisor becomes property authority (extra IPC)
- Path mapping complexity (worker resolves paths, supervisor needs same view)
- Lock service already embedded; adding properties grows supervisor scope

## Decision

**Option A: Extended Attributes (xattr) with Sidecar Fallback**

- **Primary**: Linux `setxattr`/`getxattr`/`listxattr`/`removexattr` (namespace `user.`)
- **OpenBSD**: `extattr_set_file`/`extattr_get_file`/`extattr_list_file`/`extattr_delete_file`
- **Fallback**: If xattr fails (ENOTSUP, EPERM, ENOSPC), use sidecar file `.hearth.props` in same directory

### Property Namespace

- **Dead properties**: `user.dav.*` (Linux) / `user.dav.*` (OpenBSD extattr namespace)
- **Reserved**: `user.dav.lock.*` for lock metadata (internal)
- **Client sees**: `DAV:` namespace in PROPFIND/PROPPATCH (mapped to/from `user.dav.`)

### PROPPATCH Semantics (RFC 4918 §12)

```
PROPPATCH /resource HTTP/1.1
Content-Type: application/xml

<propertyupdate xmlns="DAV:">
  <set>
    <prop>
      <custom-prop>value</custom-prop>
    </prop>
  </set>
  <remove>
    <prop>
      <old-prop/>
    </prop>
  </remove>
</propertyupdate>
```

- **Atomic**: All set/remove operations succeed or fail together
- **Preconditions**: `If` header with ETag/lock-token (RFC 4918 §12.2)
- **Locks**: Exclusive lock required on resource (RFC 4918 §12.2)
- **Response**: 207 Multi-Status with per-property status

### Implementation

#### Worker-Side (Filesystem Operations)

```rust
// In filesystem.rs
pub fn set_dead_properties(path: &SafePath, props: &HashMap<String, String>) -> Result<(), Error>;
pub fn remove_dead_properties(path: &SafePath, names: &[String]) -> Result<(), Error>;
pub fn get_dead_properties(path: &SafePath) -> Result<HashMap<String, String>, Error>;
```

- Try xattr first (`user.dav.<name>`)
- On failure (ENOTSUP, EPERM, ENOSPC): read/write `.hearth.props` JSON sidecar
- Sidecar format: `{"props": {"custom-prop": "value", ...}}`

#### PROPPATCH Handler (Worker)

1. Parse XML body → `PropertyUpdate` (set/remove lists)
2. Resolve path → `SafePath`
3. Check lock conflict (exclusive required)
4. If `If` header: validate ETag/lock-token preconditions
5. Begin transaction:
   - Read current properties (for ETag validation)
   - Apply set/remove
   - Write new properties
6. On success: return 207 with per-property 200 OK
7. On failure: return 207 with per-property 4xx/5xx, no changes applied

#### PROPFIND Integration

- `allprop`: Return live + dead properties
- `propname`: Return names only
- `prop` with specific names: Return requested (live + dead)

### Lock Integration

- PROPPATCH requires exclusive lock on resource (RFC 4918 §12.2)
- Reuse existing lock check (`check_lock_conflict` with `LockScope::Exclusive`)
- Lock token validated via supervisor lock service

### Size Limits

- Per-property: 64 KiB (xattr typical limit)
- Total per resource: 256 KiB (configurable)
- Reject with 413 Payload Too Large if exceeded

### OpenBSD Specifics

- Use `extattr_*` syscalls with `EXTATTR_NAMESPACE_USER`
- Attribute name: `dav.<property-name>`
- Same fallback to sidecar on failure

### Validation

- Unit test: PROPPATCH set/remove round-trip
- Unit test: atomic failure (partial set rolls back)
- Unit test: lock enforcement (423 without lock, 207 with lock)
- Unit test: If header precondition (ETag match/mismatch)
- Unit test: xattr fallback to sidecar (mock ENOTSUP)
- Unit test: size limit rejection
- Integration test: PROPFIND allprop includes dead properties
- Integration test: COPY/MOVE preserves dead properties
- Test matrix: Linux (ext4, xfs, tmpfs), OpenBSD (ffs)

---

## Consequences

### Positive
- Standards-compliant PROPPATCH
- Dead properties survive server restart (xattr/sidecar on disk)
- No extra process or database
- Lock integration reuses existing infrastructure

### Negative
- xattr not universal (FAT, some NFS, container overlays)
- Sidecar fallback adds complexity
- Property size limited by filesystem

### Risks
- Concurrent PROPPATCH on same resource: serialize via worker queue
- Sidecar orphan cleanup on resource delete (must delete sidecar too)
- Cross-filesystem move (rename) may lose xattrs (mitigation: copy+delete with sidecar)

---

## Follow-up

- [ ] Add `setxattr`/`getxattr`/`removexattr`/`listxattr` wrappers in `platform` module
- [ ] Implement `filesystem::*_dead_properties` functions
- [ ] Add PROPPATCH handler in `worker/mod.rs`
- [ ] Extend PROPFIND to include dead properties
- [ ] Add xattr ↔ sidecar fallback logic
- [ ] XML parsing for `propertyupdate` body
- [ ] Integration tests