# ADR-0013: Configuration File (TOML)

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0001, ADR-0003, ADR-0007, ADR-0012

## Context

Currently, Hearth is configured entirely via environment variables. This is problematic for:
- **Discoverability**: No single source of truth for all options
- **Validation**: No schema validation at startup
- **Documentation**: Env vars scattered across code
- **Deployment**: Container/k8s prefer config files
- **Secrets**: No clear separation of secrets vs config

## Decision Drivers

- **Single source of truth**: All config in one file
- **Schema validation**: Reject invalid config at startup
- **Environment override**: Env vars still supported for secrets/overrides
- **Type safety**: Structured config with serde
- **Documentation**: Self-describing config with comments

## Options Considered

### Option A: TOML Config File + Env Override (SELECTED)

- Config file: `/etc/hearth/hearth.toml` (or `./hearth.toml`)
- Env vars: `HEARTH_<SECTION>_<KEY>` override file values
- Secrets: Can use env vars or external secret manager

**Benefits:**
- Human-readable, supports comments
- Rich types (arrays, tables, durations)
- Standard in Rust ecosystem (toml + serde)
- Clear precedence: defaults < file < env

### Option B: YAML

**Costs:**
- More complex parser
- Indentation-sensitive
- No significant advantage over TOML

### Option C: JSON

**Costs:**
- No comments
- Trailing comma issues
- Less readable

### Option D: Env Vars Only (Current)

**Costs:**
- No validation
- No documentation
- Hard to manage in deployment

## Decision

**Option A: TOML Config File with Environment Variable Override**

### Config File Structure

```toml
# /etc/hearth/hearth.toml
# Hearth WebDAV Server Configuration

[server]
# HTTP listener address
listen_addr = "127.0.0.1:8080"

# Maximum request body size (bytes)
max_body_size = 10_485_760  # 10 MiB

# Request timeout (seconds)
request_timeout = 30

# Enable HTTP Keep-Alive (future)
keep_alive = false

[supervisor]
# Runtime directory for sockets, WAL
runtime_dir = "/run/hearth"

# Worker root directory (per-user homes under this)
worker_root = "/home"

# Maximum concurrent workers (0 = unlimited)
max_workers = 100

# Worker idle timeout (seconds)
idle_timeout = 300  # 5 minutes

# Worker spawn timeout (seconds)
spawn_timeout = 10

[worker]
# Worker request timeout (seconds)
request_timeout = 30

# Maximum concurrent requests per worker
max_concurrent_requests = 4

# Request queue size per worker
request_queue_size = 32

[lock_service]
# WAL fsync on every write (durability)
wal_fsync = true

# Lock cleanup interval (seconds)
cleanup_interval = 60

# Maximum locks per user (0 = unlimited)
max_locks_per_user = 1000

# Maximum lock depth (0 = unlimited, 1 = no infinity)
max_lock_depth = 0

[logging]
# Log level: trace, debug, info, warn, error
level = "info"

# Log format: json, text
format = "text"

# Output: stdout, stderr, file
output = "stdout"

# File path (if output = "file")
# file_path = "/var/log/hearth.log"

[shutdown]
# Frontend drain timeout (seconds)
frontend_drain_timeout = 30

# Supervisor worker drain timeout (seconds)
supervisor_worker_drain_timeout = 60

# Worker request finish timeout (seconds)
worker_request_timeout = 30

[security]
# Enable Linux sandboxing (seccomp + landlock)
linux_sandbox = true

# OpenBSD pledge/unveil (always on OpenBSD)
openbsd_sandbox = true

# Minimum UID for workers (prevent system users)
min_worker_uid = 1000

# Maximum UID for workers
max_worker_uid = 65534
```

### Environment Variable Override

| Config Path | Env Var | Example |
|-------------|---------|---------|
| `server.listen_addr` | `HEARTH_SERVER_LISTEN_ADDR` | `0.0.0.0:8080` |
| `server.max_body_size` | `HEARTH_SERVER_MAX_BODY_SIZE` | `10485760` |
| `supervisor.runtime_dir` | `HEARTH_SUPERVISOR_RUNTIME_DIR` | `/run/hearth` |
| `supervisor.worker_root` | `HEARTH_SUPERVISOR_WORKER_ROOT` | `/home` |
| `supervisor.max_workers` | `HEARTH_SUPERVISOR_MAX_WORKERS` | `100` |
| `worker.request_timeout` | `HEARTH_WORKER_REQUEST_TIMEOUT` | `30` |
| `lock_service.wal_fsync` | `HEARTH_LOCK_SERVICE_WAL_FSYNC` | `true` |
| `logging.level` | `HEARTH_LOGGING_LEVEL` | `info` |

**Precedence**: Defaults < Config File < Environment Variables

### Implementation

#### Config Module

```rust
// src/config.rs
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    pub server: ServerConfig,
    pub supervisor: SupervisorConfig,
    pub worker: WorkerConfig,
    pub lock_service: LockServiceConfig,
    pub logging: LoggingConfig,
    pub shutdown: ShutdownConfig,
    pub security: SecurityConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    pub listen_addr: String,
    #[serde(with = "human_size")]
    pub max_body_size: usize,
    pub request_timeout: u64,
    pub keep_alive: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SupervisorConfig {
    pub runtime_dir: PathBuf,
    pub worker_root: PathBuf,
    pub max_workers: usize,
    pub idle_timeout: u64,
    pub spawn_timeout: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorkerConfig {
    pub request_timeout: u64,
    pub max_concurrent_requests: usize,
    pub request_queue_size: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LockServiceConfig {
    pub wal_fsync: bool,
    pub cleanup_interval: u64,
    pub max_locks_per_user: usize,
    pub max_lock_depth: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LoggingConfig {
    pub level: String,
    pub format: String,
    pub output: String,
    pub file_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ShutdownConfig {
    pub frontend_drain_timeout: u64,
    pub supervisor_worker_drain_timeout: u64,
    pub worker_request_timeout: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SecurityConfig {
    pub linux_sandbox: bool,
    pub openbsd_sandbox: bool,
    pub min_worker_uid: u32,
    pub max_worker_uid: u32,
}

impl Config {
    pub fn load() -> Result<Self, Error> {
        // 1. Start with defaults
        let mut config = Config::default();
        
        // 2. Load from file if exists
        let config_path = std::env::var("HEARTH_CONFIG")
            .unwrap_or_else(|_| "/etc/hearth/hearth.toml".to_string());
        if Path::new(&config_path).exists() {
            let content = std::fs::read_to_string(&config_path)?;
            let file_config: Config = toml::from_str(&content)?;
            config.merge(file_config);
        }
        
        // 3. Apply environment variable overrides
        config.apply_env_overrides();
        
        // 4. Validate
        config.validate()?;
        
        Ok(config)
    }
    
    fn merge(&mut self, other: Config) { ... }
    fn apply_env_overrides(&mut self) { ... }
    fn validate(&self) -> Result<(), Error> { ... }
}
```

#### Dependencies

- `toml` (serialization)
- `serde` (derive)
- `serde_with` (for `Duration` as human-readable strings)

### Config Discovery Order

1. `HEARTH_CONFIG` env var → exact path
2. `/etc/hearth/hearth.toml` (system)
3. `./hearth.toml` (working directory)
4. None → use defaults + env vars only

### Validation Rules

| Rule | Error |
|------|-------|
| `listen_addr` valid SocketAddr | "invalid listen address" |
| `max_body_size` > 0 | "max_body_size must be positive" |
| `runtime_dir` is absolute path | "runtime_dir must be absolute" |
| `worker_root` is absolute path | "worker_root must be absolute" |
| `idle_timeout` > 0 | "idle_timeout must be positive" |
| `max_workers` > 0 (if set) | "max_workers must be positive" |
| `logging.level` in [trace,debug,info,warn,error] | "invalid log level" |
| `logging.format` in [json,text] | "invalid log format" |
| `logging.output` in [stdout,stderr,file] | "invalid log output" |
| `min_worker_uid` < `max_worker_uid` | "invalid UID range" |

### Migration from Env Vars

| Old Env Var | New Config Path | Old Env Var Still Works? |
|-------------|-----------------|-------------------------|
| `HEARTH_LISTEN` | `server.listen_addr` | Yes (override) |
| `HEARTH_MAX_BODY` | `server.max_body_size` | Yes |
| `HEARTH_WORKER_ROOT` | `supervisor.worker_root` | Yes |
| `HEARTH_RUNTIME_DIR` | `supervisor.runtime_dir` | Yes |
| `HEARTH_MAX_WORKERS` | `supervisor.max_workers` | Yes |

### Testing

- Unit test: Config defaults
- Unit test: TOML parsing with all fields
- Unit test: Env var override precedence
- Unit test: Validation rejects invalid config
- Unit test: Config file discovery order
- Integration test: Server starts with config file
- Integration test: Env var overrides config file

---

## Consequences

### Positive
- Single source of truth
- Validation at startup
- Documentation via comments
- Type-safe access in code
- Deployment-friendly (config file + env secrets)

### Negative
- New dependency (`toml`, `serde_with`)
- Config struct must be maintained
- Migration from env vars (but backward compatible)

### Risks
- Config drift between file and env (mitigation: clear precedence docs)
- Sensitive data in config file (mitigation: use env vars for secrets)

---

## Follow-up

- [ ] Add `toml`, `serde`, `serde_with` dependencies
- [ ] Implement `src/config.rs` with all structs
- [ ] Update `main.rs` to load `Config` and pass to components
- [ ] Update `FrontendConfig`, `Supervisor` constructor to use `Config`
- [ ] Add config validation
- [ ] Add example `hearth.toml` to repo
- [ ] Update documentation