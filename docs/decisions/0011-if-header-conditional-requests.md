# ADR-0011: If Header and Conditional Requests

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** RFC 4918 §10 (If Header), RFC 9110 §13 (Conditional Requests), ADR-0004, ADR-0008

## Context

RFC 4918 §10 defines the `If` header for conditional operations based on lock tokens and entity tags (ETags). This is required for:
- **PROPPATCH**: Prevent lost updates (RFC 4918 §12.2)
- **LOCK refresh**: Must include lock token in `If` (RFC 4918 §9.10)
- **COPY/MOVE/DELETE/PUT**: Can be conditioned on lock/ETag
- **Interoperability**: Clients expect `If` header support

Currently, the `If` header is parsed but ignored.

## Decision Drivers

- **RFC 4918 compliance**: `If` header is required for Class 2
- **Data integrity**: Prevent lost updates on PROPPATCH
- **Lock protocol**: LOCK refresh requires `If` with lock token
- **Client interoperability**: Windows/macOS/cadaver use `If`

## If Header Syntax (RFC 4918 §10)

```
If = "If" ":" ( If-List )+
If-List = ( "(" If-List-Content ")" | If-List-Content )
If-List-Content = ( State-Token | ETag ) *( "," ( State-Token | ETag ) )
State-Token = "<" Lock-Token ">"
Lock-Token = "opaquelocktoken:" UUID
ETag = entity-tag (RFC 9110 §8.8.3)
```

Examples:
```
If: (<opaquelocktoken:abc123>) (["etag1", "etag2"])
If: (["W/weak-etag"]) (<opaquelocktoken:def456>)
If: <opaquelocktoken:abc123>
```

**Semantics**: The request proceeds only if **all** conditions in **at least one** `If-List` match. Each `If-List` is a conjunction (AND); lists are disjunction (OR).

## Options Considered

### Option A: Full If Header Parser + Evaluation (SELECTED)

Parse `If` header into structured conditions, evaluate against resource state (locks + ETags) before method execution.

### Option B: Lock Token Only (Subset)

Only support lock tokens in `If` (for LOCK refresh), ignore ETags.

**Costs:**
- Incomplete (PROPPATCH needs ETags)
- Non-compliant

### Option C: Ignore If Header (Current)

Parse but don't evaluate.

**Costs:**
- Non-compliant
- Data loss risk on concurrent PROPPATCH

## Decision

**Option A: Full If Header Parser + Evaluation**

### Parser Implementation

```rust
// src/http/if_header.rs
#[derive(Debug, Clone, PartialEq)]
pub enum IfCondition {
    LockToken(LockToken),
    ETag(EntityTag),
}

#[derive(Debug, Clone)]
pub struct IfList(pub Vec<IfCondition>);

#[derive(Debug, Clone)]
pub struct IfHeader(pub Vec<IfList>);

impl IfHeader {
    pub fn parse(header: &str) -> Result<Self, Error>;
    pub fn evaluate(&self, resource: &ResourceState) -> bool;
}

#[derive(Debug, Clone)]
pub struct ResourceState {
    pub locks: Vec<LockInfo>,      // From lock service
    pub etag: Option<EntityTag>,   // From filesystem
}
```

### Evaluation Logic

```rust
fn evaluate(&self, resource: &ResourceState) -> bool {
    // If header absent → true (no conditions)
    // If header present → at least one IfList must match
    self.0.iter().any(|list| {
        list.0.iter().all(|cond| match cond {
            IfCondition::LockToken(token) => 
                resource.locks.iter().any(|l| l.token == *token),
            IfCondition::ETag(etag) => 
                resource.etag.as_ref() == Some(etag),
        })
    })
}
```

### Integration Points

| Method | If Header Required? | Conditions Checked |
|--------|---------------------|-------------------|
| **PROPPATCH** | Yes (RFC 4918 §12.2) | Lock token (if locked) + ETag |
| **LOCK (refresh)** | Yes (RFC 4918 §9.10) | Lock token |
| **COPY/MOVE** | Optional | Source/dest lock tokens, ETags |
| **DELETE** | Optional | Lock token, ETag |
| **PUT** | Optional | Lock token, ETag |
| **MKCOL** | Optional | Lock token |
| **GET/HEAD/PROPFIND** | No | — |

### Error Responses

| Condition | Response |
|-----------|----------|
| `If` header missing but required (PROPPATCH on locked resource) | 423 Locked |
| `If` header present but no condition matches | 412 Precondition Failed |
| Lock token in `If` not found/expired | 412 Precondition Failed |
| ETag in `If` doesn't match | 412 Precondition Failed |
| Malformed `If` header | 400 Bad Request |

### Lock Token Validation

- Lock token must exist in supervisor lock service
- Lock must not be expired
- Lock must cover the requested resource (path + depth)
- For PROPPATCH: lock must be exclusive (RFC 4918 §12.2)

### ETag Validation

- Strong ETag comparison (byte-for-byte, RFC 9110 §8.8.3)
- Weak ETags (`W/`) not supported for `If` (RFC 4918 §10: "entity-tag" not "weak entity-tag")
- ETag from `ResourceProperties::etag` (inode-size-mtime hash)

### Implementation Plan

1. **Parser**: `src/http/if_header.rs` with `IfHeader::parse()` and `evaluate()`
2. **Integration**: In worker method handlers, before lock check:
   ```rust
   if let Some(if_header) = request.headers.get("if") {
       let parsed = IfHeader::parse(if_header)?;
       let resource_state = get_resource_state(&path)?; // locks + etag
       if !parsed.evaluate(&resource_state) {
           return Err(Error::PreconditionFailed);
       }
   }
   ```
3. **Lock service**: Add `get_lock_by_token()` for token validation
4. **PROPPATCH handler**: Require `If` header if resource locked

### Validation

- Unit test: IfHeader parse (lock token, ETag, multiple lists, multiple conditions)
- Unit test: Evaluation logic (match/mismatch, OR/AND semantics)
- Unit test: PROPPATCH requires If on locked resource
- Unit test: LOCK refresh with If containing lock token
- Unit test: COPY/MOVE with If conditions
- Unit test: 412 on ETag mismatch
- Unit test: 412 on missing/expired lock token
- Unit test: Malformed If header → 400
- Integration test: Concurrent PROPPATCH (one succeeds, one 412)
- Integration test: LOCK refresh extends timeout

---

## Consequences

### Positive
- RFC 4918 compliant conditional requests
- Data integrity for PROPPATCH
- Correct lock refresh protocol

### Negative
- Additional parsing/evaluation overhead (negligible)
- Complex header syntax (but well-defined)

### Risks
- If header parsing errors → 400 (must be robust)
- Lock token validation requires supervisor IPC (already have lock discovery)

---

## Follow-up

- [ ] Implement `IfHeader` parser in `src/http/if_header.rs`
- [ ] Add `evaluate()` with `ResourceState`
- [ ] Integrate in worker method handlers (PROPPATCH, LOCK, COPY, MOVE, DELETE, PUT)
- [ ] Add lock token validation via supervisor IPC
- [ ] Update PROPPATCH handler to require `If` when locked
- [ ] Unit/integration tests