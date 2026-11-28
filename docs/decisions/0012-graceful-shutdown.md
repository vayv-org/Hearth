# ADR-0012: Graceful Shutdown and Signal Handling

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** AGENTS.md rule 9 (cancellation), ADR-0003, ADR-0007, ADR-0006

## Context

Currently, Hearth has no signal handling or graceful shutdown. Processes exit immediately on SIGTERM/SIGINT, potentially:
- Dropping in-flight HTTP requests
- Leaving partial filesystem writes
- Abandoning lock operations
- Leaving worker processes orphaned

AGENTS.md rule 9 requires: "Define what happens when a client disconnects, a request times out, or a worker exits mid-operation."

## Decision Drivers

- **Operational correctness**: SIGTERM/SIGINT must drain in-flight work
- **Data integrity**: No partial writes, no abandoned locks
- **Worker lifecycle**: Supervisor must coordinate worker shutdown
- **Standards**: SIGTERM = graceful, SIGINT = fast shutdown, SIGHUP = reload config
- **Container/k8s compatibility**: Proper signal handling for orchestration

## Options Considered

### Option A: Per-Process Signal Handlers with Coordination (SELECTED)

Each process (frontend, supervisor, worker) installs signal handlers. Supervisor coordinates worker shutdown.

**Benefits:**
- Clear ownership: each process handles its own connections
- Supervisor orchestrates worker shutdown
- Workers can finish in-flight requests before exit

### Option B: Single Process Manager (systemd/supervisord)

External process manager handles signals, sends to children.

**Costs:**
- External dependency
- Less control over graceful drain logic
- Doesn't solve in-request cancellation

### Option C: Ignore Signals (Current)

Processes exit immediately on signal.

**Costs:**
- Data loss, orphaned workers, broken client connections

## Decision

**Option A: Per-Process Signal Handlers with Coordination**

### Signal Semantics

| Signal | Frontend | Supervisor | Worker |
|--------|----------|------------|--------|
| **SIGTERM** | Stop accepting new connections; drain active (max GRACE); exit | Stop accepting frontend connections; initiate worker graceful shutdown; wait for workers (max GRACE); exit | Stop accepting supervisor requests; finish current request; exit |
| **SIGINT** | Fast: close listener, abort active immediately | Fast: SIGTERM workers, don't wait for drain | Fast: abort current request, exit |
| **SIGHUP** | Reload config (if supported) | Reload config; propagate to workers | Reload config (if supported) |

### Grace Periods (Configurable)

| Phase | Default | Description |
|-------|---------|-------------|
| **Frontend drain** | 30s | Wait for active HTTP responses to complete |
| **Supervisor worker drain** | 60s | Wait for workers to finish requests |
| **Worker request finish** | 30s | Finish current WebDAV operation |

### Frontend Shutdown (SIGTERM)

```
1. Receive SIGTERM
2. Set `shutting_down = true`
3. Close TCP listener (stop accepting)
4. Wait for active `handle_connection` tasks:
   - If request in progress: allow to complete (up to GRACE)
   - If idle: exit immediately
5. After GRACE: force-close remaining connections
6. Exit 0
```

### Supervisor Shutdown (SIGTERM)

```
1. Receive SIGTERM
2. Set `shutting_down = true`
3. Close supervisor socket (stop accepting frontend)
4. For each worker:
   a. Send `Notification::ShuttingDown` via IPC
   b. Wait for worker to close IPC (up to GRACE)
5. If worker doesn't exit: SIGKILL worker process
6. Flush WAL (lock service)
7. Exit 0
```

### Worker Shutdown (SIGTERM)

```
1. Receive SIGTERM (or Notification::ShuttingDown from supervisor)
2. Set `shutting_down = true`
3. Stop accepting new IPC requests
4. If processing request:
   - Allow to complete (up to GRACE)
   - If streaming body: cancel per ADR-0006
5. Close IPC connection to supervisor
6. Exit 0
```

### Worker Shutdown (Notification from Supervisor)

Supervisor sends `Notification::ShuttingDown` via IPC before SIGTERM:
- Worker receives on IPC channel
- Same as SIGTERM but coordinated (no race with in-flight request)

### SIGINT (Fast Shutdown)

- All processes: immediate abort
- Frontend: close connections without drain
- Supervisor: SIGKILL workers immediately
- Worker: abort current request, exit

### SIGHUP (Config Reload)

- If config file support added: reload config, apply non-disruptive changes
- For now: log and ignore

### Implementation

#### Signal Handling Module

```rust
// src/signals.rs
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static FAST_SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub fn install_handlers() -> Result<(), Error> {
    // SIGTERM
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&SHUTDOWN))?;
    // SIGINT
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&FAST_SHUTDOWN))?;
    // SIGHUP
    signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::clone(&RELOAD))?;
    Ok(())
}

pub fn is_shutdown() -> bool { SHUTDOWN.load(Ordering::Relaxed) }
pub fn is_fast_shutdown() -> bool { FAST_SHUTDOWN.load(Ordering::Relaxed) }
```

**Dependency**: `signal-hook` crate (async-signal-safe, widely used)

#### Integration Points

| Component | Shutdown Check |
|-----------|----------------|
| Frontend `run()` loop | Check `is_shutdown()` before `accept()` |
| Frontend `handle_connection` | Check `is_shutdown()` between request phases |
| Supervisor `run()` loop | Check `is_shutdown()` before `accept()` |
| Supervisor worker drain | Track worker shutdown state |
| Worker `run()` loop | Check `is_shutdown()` before `recv_request()` |
| Worker request handling | Check `is_shutdown()` at safe points |

#### Worker Request Cancellation (ADR-0006)

If worker receives shutdown during streaming body:
- Send `BodyCancel` to frontend/supervisor
- Abort filesystem operation
- Clean up partial writes (temp file + rename pattern)

### Configuration

```toml
[shutdown]
frontend_drain_timeout = 30      # seconds
supervisor_worker_drain_timeout = 60
worker_request_timeout = 30
```

### Testing

- Unit test: Signal flags set correctly
- Integration test: SIGTERM frontend → drains active request, exits
- Integration test: SIGTERM supervisor → sends ShuttingDown, waits for workers
- Integration test: SIGTERM worker → finishes request, exits
- Integration test: SIGINT → all exit immediately
- Integration test: Worker crash during shutdown → supervisor force-kills
- Chaos test: Rapid SIGTERM/SIGINT → no panic, clean exit

---

## Consequences

### Positive
- Clean shutdown semantics
- No data loss on deploy/restart
- Container/k8s compatible
- Coordinated worker shutdown

### Negative
- Added complexity (signal handling, coordination)
- Grace period extends shutdown time
- Must handle signal during any operation safely

### Risks
- Deadlock if worker waits for supervisor during shutdown (mitigation: timeouts)
- Signal during `recv_request`/`send_response` (mitigation: check flags at safe points)
- Orphaned workers if supervisor crashes (mitigation: workers exit on IPC close)

---

## Follow-up

- [ ] Add `signal-hook` dependency
- [ ] Implement `src/signals.rs` with global flags
- [ ] Integrate in `frontend.run()`, `supervisor.run()`, `worker.run()`
- [ ] Add `Notification::ShuttingDown` to IPC messages
- [ ] Implement supervisor worker drain logic
- [ ] Add config options for grace periods
- [ ] Integration tests for all shutdown scenarios