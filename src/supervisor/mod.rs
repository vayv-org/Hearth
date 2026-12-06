//! Supervisor: worker lifecycle and per-user worker registry.
//!
//! Implements ADR-0003 (Accepted): one worker per OS user, shared by that
//! user's authenticated sessions. The supervisor is the sole spawner; it holds
//! a per-user "get-or-start" mutex so concurrent requests cannot create
//! duplicate workers.
//!
//! This module does not spawn OS processes yet (the `ProcessSpawner` trait
//! returns `NotSupported` until the platform adapter lands). It manages the
//! in-memory worker registry and state machine so the logic can be tested
//! independently of process creation.

use crate::error::{Error, PlatformError};
use crate::ipc::{
    ForwardRequest, ForwardResponse, FrameId, LockDepth, LockDiscoveryRequest,
    LockDiscoveryResponse, LockInfo, LockRequest, LockResponse, LockScope, LockToken, LockType,
    Response, SocketPath, UnlockRequest, UnlockResponse,
};
use crate::platform::{PeerCredentials, PeerGid, PeerPid, PeerUid, ProcessSpawner, SocketPeer};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

// --- Worker states ----------------------------------------------------------

/// Lifecycle state of a worker (ADR-0003, worker-lifecycle.md).
///
/// States follow the progression: Starting -> Running -> Idle <-> Busy ->
/// (Failed | Exited). A worker in `Busy` cannot be selected for idle
/// termination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    /// Worker process is being started.
    Starting,
    /// Worker is running and idle (no active operation).
    Running,
    /// Worker is processing an operation; cannot be idle-terminated.
    Busy,
    /// Worker process exited or crashed; will be restarted on next request.
    Failed,
    /// Worker has been shut down gracefully.
    Exited,
}

impl WorkerState {
    /// True if the worker can accept new work (Running or Idle).
    pub fn is_accepting(self) -> bool {
        matches!(self, WorkerState::Running | WorkerState::Busy)
    }

    /// True if the worker is eligible for idle termination.
    pub fn is_idle_terminatable(self) -> bool {
        matches!(self, WorkerState::Running)
    }
}

/// Bookkeeping for a registered worker.
#[derive(Debug)]
pub struct WorkerInfo {
    /// OS user id the worker runs as.
    pub uid: PeerUid,
    /// Current lifecycle state.
    pub state: WorkerState,
    /// Socket path for IPC to this worker (supervisor-owned).
    pub socket_path: SocketPath,
    /// Monotonic counter incremented on each state change (for tests).
    pub generation: u64,
    /// Last completed-operation timestamp (seconds since epoch) for idle
    /// accounting; `None` while no operation has completed.
    pub last_completed: Option<u64>,
    /// Active IPC connection to the worker (if connected).
    pub connection: Option<std::os::unix::net::UnixStream>,
}

// --- Lock Service (ADR-0004) ------------------------------------------------

/// Write-ahead log entry for lock persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WalEntry {
    /// Acquire a new lock.
    Lock(LockInfo),
    /// Release a lock by token.
    Unlock { token: LockToken },
}

/// Supervisor-embedded lock service (ADR-0004).
///
/// Manages WebDAV lock state with in-memory storage and WAL persistence.
/// Lock state survives worker crashes and restarts because it is owned by
/// the supervisor, not the worker.
pub struct LockService {
    /// In-memory lock state: path -> list of locks on that resource.
    locks: Mutex<HashMap<String, Vec<LockInfo>>>,
    /// WAL file for crash recovery.
    wal_path: PathBuf,
    /// WAL writer (append-only).
    wal_writer: Mutex<Option<BufWriter<File>>>,
}

impl LockService {
    /// Create a new lock service with the given WAL directory.
    pub fn new(wal_dir: PathBuf) -> Result<Self, Error> {
        std::fs::create_dir_all(&wal_dir).map_err(Error::Io)?;
        let wal_path = wal_dir.join("locks.wal");
        let wal_writer = if wal_path.exists() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&wal_path)
                .map_err(Error::Io)?;
            Some(BufWriter::new(file))
        } else {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&wal_path)
                .map_err(Error::Io)?;
            Some(BufWriter::new(file))
        };
        let service = Self {
            locks: Mutex::new(HashMap::new()),
            wal_path,
            wal_writer: Mutex::new(wal_writer),
        };
        // Recover state from WAL on startup.
        service.recover()?;
        Ok(service)
    }

    /// Recover lock state from the WAL.
    fn recover(&self) -> Result<(), Error> {
        if !self.wal_path.exists() {
            return Ok(());
        }
        let file = File::open(&self.wal_path).map_err(Error::Io)?;
        let reader = BufReader::new(file);
        let mut locks = self.locks.lock().unwrap();
        for line in reader.lines() {
            let line = line.map_err(Error::Io)?;
            if line.is_empty() {
                continue;
            }
            if let Some(entry) = Self::parse_wal_entry(&line) {
                match entry {
                    WalEntry::Lock(info) => {
                        locks.entry(info.path.clone()).or_default().push(info);
                    }
                    WalEntry::Unlock { token } => {
                        // Remove lock by token from all paths
                        for lock_list in locks.values_mut() {
                            lock_list.retain(|l| l.token != token);
                        }
                    }
                }
            }
        }
        // Clean up empty paths
        locks.retain(|_, v| !v.is_empty());
        Ok(())
    }

    /// Parse a WAL entry from a JSON line.
    fn parse_wal_entry(line: &str) -> Option<WalEntry> {
        // Simple JSON parsing for WAL entries
        // Format: {"type":"lock","token":"...","owner_uid":1000,"lock_type":1,"lock_scope":1,"depth":1,"path":"/foo","timeout_seconds":3600,"created_at":1234567890,"lock_root":"/foo"}
        // or: {"type":"unlock","token":"..."}
        if let Some(start) = line.find("\"type\":\"") {
            let type_start = start + 8;
            if let Some(type_end) = line[type_start..].find('"') {
                let entry_type = &line[type_start..type_start + type_end];
                if entry_type == "lock" {
                    // Parse lock entry - simplified, in production use serde_json
                    if let Ok(info) = Self::parse_lock_info(line) {
                        return Some(WalEntry::Lock(info));
                    }
                } else if entry_type == "unlock"
                    && let Some(token_start) = line.find("\"token\":\"")
                    && let Some(token_end) = line[token_start + 9..].find('"')
                {
                    let token =
                        LockToken(line[token_start + 9..token_start + 9 + token_end].to_string());
                    return Some(WalEntry::Unlock { token });
                }
            }
        }
        None
    }

    /// Parse LockInfo from a JSON line (simplified).
    fn parse_lock_info(line: &str) -> Result<LockInfo, Error> {
        // Very basic parsing - in production use serde_json
        let get_field = |line: &str, field: &str| -> Option<String> {
            let pattern = format!("\"{}\":\"", field);
            let start = line.find(&pattern)? + pattern.len();
            let end = line[start..].find('"')?;
            Some(line[start..start + end].to_string())
        };
        let get_u64 = |line: &str, field: &str| -> Option<u64> {
            let pattern = format!("\"{}\":", field);
            let start = line.find(&pattern)? + pattern.len();
            let end = line[start..]
                .find(',')
                .or_else(|| line[start..].find('}'))?;
            line[start..start + end].trim().parse().ok()
        };
        let get_u8 = |line: &str, field: &str| -> Option<u8> {
            let pattern = format!("\"{}\":", field);
            let start = line.find(&pattern)? + pattern.len();
            let end = line[start..]
                .find(',')
                .or_else(|| line[start..].find('}'))?;
            line[start..start + end].trim().parse().ok()
        };

        let token = LockToken(get_field(line, "token").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal token",
                reason: "missing token",
            })
        })?);
        let owner_uid = get_u64(line, "owner_uid").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal owner_uid",
                reason: "missing owner_uid",
            })
        })? as u32;
        let lock_type = LockType::try_from(get_u8(line, "lock_type").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal lock_type",
                reason: "missing lock_type",
            })
        })?)?;
        let lock_scope = LockScope::try_from(get_u8(line, "lock_scope").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal lock_scope",
                reason: "missing lock_scope",
            })
        })?)?;
        let depth = LockDepth::try_from(get_u8(line, "depth").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal depth",
                reason: "missing depth",
            })
        })?)?;
        let path = get_field(line, "path").ok_or({
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "wal path",
                reason: "missing path",
            })
        })?;
        let timeout_seconds = get_u64(line, "timeout_seconds").unwrap_or(0);
        let created_at = get_u64(line, "created_at").unwrap_or(0);
        let lock_root = get_field(line, "lock_root").unwrap_or_else(|| path.clone());

        Ok(LockInfo {
            token,
            owner_uid,
            lock_type,
            lock_scope,
            depth,
            path,
            timeout_seconds,
            created_at,
            lock_root,
        })
    }

    /// Write a WAL entry and fsync for durability.
    fn write_wal(&self, entry: &WalEntry) -> Result<(), Error> {
        let mut writer = self.wal_writer.lock().unwrap();
        if let Some(w) = writer.as_mut() {
            let json = match entry {
                WalEntry::Lock(info) => {
                    format!(
                        r#"{{"type":"lock","token":"{}","owner_uid":{},"lock_type":{},"lock_scope":{},"depth":{},"path":"{}","timeout_seconds":{},"created_at":{},"lock_root":"{}"}}"#,
                        info.token.0,
                        info.owner_uid,
                        info.lock_type as u8,
                        info.lock_scope as u8,
                        info.depth as u8,
                        info.path.escape_json(),
                        info.timeout_seconds,
                        info.created_at,
                        info.lock_root.escape_json()
                    )
                }
                WalEntry::Unlock { token } => {
                    format!(r#"{{"type":"unlock","token":"{}"}}"#, token.0.escape_json())
                }
            };
            writeln!(w, "{}", json).map_err(Error::Io)?;
            w.flush().map_err(Error::Io)?;
            // fsync for durability - ensure WAL entry is on disk before acknowledging
            w.get_mut().sync_all().map_err(Error::Io)?;
        }
        Ok(())
    }

    /// Handle a LOCK request (RFC 4918 Section 9.10).
    pub fn lock(&self, req: LockRequest) -> LockResponse {
        let now = now_seconds();
        let mut locks = self.locks.lock().unwrap();

        // Check for conflicting locks on the same resource
        if let Some(existing_locks) = locks.get(&req.path) {
            for existing in existing_locks {
                // Skip expired locks
                if existing.is_expired(now) {
                    continue;
                }
                // Check if the existing lock conflicts with the requested lock
                let requested_lock = LockInfo {
                    token: LockToken::new(),
                    owner_uid: req.owner_uid,
                    lock_type: req.lock_type,
                    lock_scope: req.lock_scope,
                    depth: req.depth,
                    path: req.path.clone(),
                    timeout_seconds: req.timeout_seconds,
                    created_at: now,
                    lock_root: req.lock_root.clone(),
                };
                if existing.conflicts_with(&requested_lock) {
                    return LockResponse {
                        correlation_id: req.correlation_id,
                        status_code: 423, // Locked
                        lock_info: None,
                        error_message: Some("Resource is locked by another principal".to_string()),
                    };
                }
            }
        }

        // Also check parent collections for depth-infinity locks (RFC 4918 Section 6.1 statement 4).
        // A depth-infinity lock on a collection covers all its members, so any lock request
        // on a descendant must check for conflicting parent locks.
        let mut parent = std::path::Path::new(&req.path).parent();
        while let Some(p) = parent {
            let parent_path = p.to_string_lossy().to_string();
            if let Some(existing_locks) = locks.get(&parent_path) {
                for existing in existing_locks {
                    if existing.is_expired(now) {
                        continue;
                    }
                    if existing.depth == LockDepth::Infinity && existing.covers_path(&req.path) {
                        let requested_lock = LockInfo {
                            token: LockToken::new(),
                            owner_uid: req.owner_uid,
                            lock_type: req.lock_type,
                            lock_scope: req.lock_scope,
                            depth: req.depth,
                            path: req.path.clone(),
                            timeout_seconds: req.timeout_seconds,
                            created_at: now,
                            lock_root: req.lock_root.clone(),
                        };
                        if existing.conflicts_with(&requested_lock) {
                            return LockResponse {
                                correlation_id: req.correlation_id,
                                status_code: 423,
                                lock_info: None,
                                error_message: Some("Parent collection is locked".to_string()),
                            };
                        }
                    }
                }
            }
            parent = p.parent();
        }

        // Create the new lock
        let lock_info = LockInfo {
            token: LockToken::new(),
            owner_uid: req.owner_uid,
            lock_type: req.lock_type,
            lock_scope: req.lock_scope,
            depth: req.depth,
            path: req.path.clone(),
            timeout_seconds: req.timeout_seconds,
            created_at: now,
            lock_root: req.lock_root.clone(),
        };

        // Write to WAL before acknowledging
        if let Err(e) = self.write_wal(&WalEntry::Lock(lock_info.clone())) {
            return LockResponse {
                correlation_id: req.correlation_id,
                status_code: 500,
                lock_info: None,
                error_message: Some(format!("Failed to persist lock: {}", e)),
            };
        }

        // Add to in-memory state
        locks.entry(req.path).or_default().push(lock_info.clone());

        LockResponse {
            correlation_id: req.correlation_id,
            status_code: 200,
            lock_info: Some(lock_info),
            error_message: None,
        }
    }

    /// Handle an UNLOCK request (RFC 4918 Section 9.11).
    pub fn unlock(&self, req: UnlockRequest) -> UnlockResponse {
        let mut locks = self.locks.lock().unwrap();
        let mut found = false;
        let mut is_owner = false;

        // Find and remove the lock by token
        for lock_list in locks.values_mut() {
            if let Some(idx) = lock_list.iter().position(|l| l.token == req.token) {
                found = true;
                let lock = &lock_list[idx];
                if lock.owner_uid == req.owner_uid {
                    is_owner = true;
                }
                lock_list.remove(idx);
                break;
            }
        }

        if !found {
            return UnlockResponse {
                correlation_id: req.correlation_id,
                status_code: 404, // Not Found
                error_message: Some("Lock token not found".to_string()),
            };
        }

        if !is_owner {
            return UnlockResponse {
                correlation_id: req.correlation_id,
                status_code: 403, // Forbidden
                error_message: Some("Lock token belongs to another principal".to_string()),
            };
        }

        // Write to WAL
        if let Err(e) = self.write_wal(&WalEntry::Unlock { token: req.token }) {
            return UnlockResponse {
                correlation_id: req.correlation_id,
                status_code: 500,
                error_message: Some(format!("Failed to persist unlock: {}", e)),
            };
        }

        UnlockResponse {
            correlation_id: req.correlation_id,
            status_code: 204, // No Content
            error_message: None,
        }
    }

    /// Handle a lock discovery request (RFC 4918 Section 9.10.3).
    pub fn discover(&self, req: LockDiscoveryRequest) -> LockDiscoveryResponse {
        let now = now_seconds();
        let locks = self.locks.lock().unwrap();
        let mut result = Vec::new();

        for (path, lock_list) in locks.iter() {
            // Check if this path matches the discovery path
            let path_matches = req.path == "*"
                || req.path == "/"
                || path == &req.path
                || (req.path.ends_with('/') && path.starts_with(&req.path));

            if !path_matches {
                continue;
            }

            for lock in lock_list {
                // Skip expired locks
                if lock.is_expired(now) {
                    continue;
                }

                // Filter by owner unless include_all_users is true (privileged)
                if !req.include_all_users && lock.owner_uid != req.owner_uid {
                    continue;
                }

                result.push(lock.clone());
            }
        }

        LockDiscoveryResponse {
            correlation_id: req.correlation_id,
            status_code: 200,
            locks: result,
            error_message: None,
        }
    }

    /// Clean up expired locks. Should be called periodically.
    pub fn cleanup_expired(&self) -> usize {
        let now = now_seconds();
        let mut locks = self.locks.lock().unwrap();
        let mut removed = 0;

        for lock_list in locks.values_mut() {
            let initial_len = lock_list.len();
            lock_list.retain(|l| !l.is_expired(now));
            removed += initial_len - lock_list.len();
        }

        // Clean up empty paths
        locks.retain(|_, v| !v.is_empty());

        // Note: We don't write WAL entries for expired lock cleanup to avoid
        // WAL bloat. The locks are simply not recovered on next startup.
        removed
    }
}

/// Helper trait for escaping strings for JSON.
trait EscapeJson {
    fn escape_json(&self) -> String;
}

impl EscapeJson for str {
    fn escape_json(&self) -> String {
        self.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    }
}

// --- Per-user startup lock --------------------------------------------------

/// Serializes worker startup for a single OS user.
///
/// Prevents duplicate workers when multiple sessions for the same user arrive
/// concurrently while no worker exists. Only the first request spawns; the
/// rest wait and reuse the same worker (ADR-0003 open issue #2).
#[derive(Default)]
struct StartupLock {
    inner: Mutex<()>,
}

// --- Supervisor -------------------------------------------------------------

/// Resolve a UID to its login name via /etc/passwd.
/// Falls back to the UID string if the user is not found.
#[cfg(target_os = "linux")]
fn username_for_uid(uid: u32) -> String {
    if let Ok(content) = std::fs::read_to_string("/etc/passwd") {
        for line in content.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 3
                && let Ok(uid_val) = parts[2].parse::<u32>()
                && uid_val == uid
            {
                return parts[0].to_string();
            }
        }
    }
    uid.to_string()
}

#[cfg(not(target_os = "linux"))]
fn username_for_uid(uid: u32) -> String {
    uid.to_string()
}

/// The supervisor: sole owner of worker lifecycle and identity.
///
/// Holds a registry keyed by authenticated principal (OS uid). Frontends ask
/// the supervisor for a principal's worker; the supervisor returns an existing
/// worker or starts a new one.
pub struct Supervisor {
    /// Workers by OS uid.
    workers: Mutex<HashMap<PeerUid, WorkerInfo>>,
    /// Active IPC connections to workers, keyed by uid.
    worker_connections: Mutex<HashMap<PeerUid, std::os::unix::net::UnixStream>>,
    /// Per-user startup locks, created lazily.
    startup_locks: Mutex<HashMap<PeerUid, Arc<StartupLock>>>,
    /// Next correlation id for outbound IPC messages.
    next_corr_id: AtomicU64,
    /// Platform spawner (for creating worker processes).
    spawner: Box<dyn ProcessSpawner>,
    /// Directory where per-worker sockets are placed.
    runtime_dir: PathBuf,
    /// Root directory for user home directories (e.g., /home).
    worker_root: PathBuf,
    /// Embedded lock service (ADR-0004).
    lock_service: LockService,
    /// Channels waiting for worker connections to be established.
    worker_connection_waiters:
        Mutex<HashMap<PeerUid, Vec<mpsc::Sender<std::os::unix::net::UnixStream>>>>,
}

use std::sync::Arc;

impl Supervisor {
    /// Create a new supervisor with the given platform spawner.
    pub fn new(
        spawner: Box<dyn ProcessSpawner>,
        runtime_dir: PathBuf,
        worker_root: PathBuf,
    ) -> Self {
        let wal_dir = runtime_dir.join("wal");
        let lock_service = LockService::new(wal_dir).expect("failed to create lock service");
        Self {
            workers: Mutex::new(HashMap::new()),
            worker_connections: Mutex::new(HashMap::new()),
            startup_locks: Mutex::new(HashMap::new()),
            next_corr_id: AtomicU64::new(1),
            spawner,
            runtime_dir,
            worker_root,
            lock_service,
            worker_connection_waiters: Mutex::new(HashMap::new()),
        }
    }

    /// Get-or-start the worker for the given authenticated principal.
    ///
    /// Serializes concurrent startup for the same user so only one worker is
    /// ever created per OS uid. Returns the worker's info (including its IPC
    /// socket path) so the frontend can route requests.
    pub fn get_or_start(&self, credentials: &PeerCredentials) -> Result<WorkerInfo, Error> {
        let uid = credentials.uid;

        // Fast path: worker already exists and can accept work (or is starting up).
        let worker_info = {
            let registry = self.workers.lock().unwrap();
            if let Some(info) = registry.get(&uid)
                && matches!(
                    info.state,
                    WorkerState::Running | WorkerState::Busy | WorkerState::Starting
                )
            {
                Some(WorkerInfo {
                    uid: info.uid,
                    state: info.state,
                    socket_path: info.socket_path.clone(),
                    generation: info.generation,
                    last_completed: info.last_completed,
                    connection: None,
                })
            } else {
                None
            }
        };
        if let Some(info) = worker_info {
            return Ok(info);
        }

        // Slow path: need to (re)start. Serialize per user.
        let startup_lock = self.startup_lock_for(uid);
        let _guard = startup_lock.inner.lock().unwrap();

        // Re-check after acquiring the per-user lock (another request may
        // have started the worker while we waited).
        let info = {
            let registry = self.workers.lock().unwrap();
            if let Some(info) = registry.get(&uid)
                && matches!(
                    info.state,
                    WorkerState::Running | WorkerState::Busy | WorkerState::Starting
                )
            {
                Some(WorkerInfo {
                    uid: info.uid,
                    state: info.state,
                    socket_path: info.socket_path.clone(),
                    generation: info.generation,
                    last_completed: info.last_completed,
                    connection: None,
                })
            } else {
                None
            }
        };
        if let Some(info) = info {
            return Ok(info);
        }

        // Spawn a new worker. If spawning is not supported yet, return a
        // worker info in `Starting` state so callers can proceed with a
        // placeholder socket path (for testing the registry logic).
        let socket_path = self.worker_socket_path(uid)?;
        let generation = self.next_generation();
        let mut info = WorkerInfo {
            uid,
            state: WorkerState::Starting,
            socket_path,
            generation,
            last_completed: None,
            connection: None,
        };

        // Build environment for the worker process.
        let worker_home = self.worker_root.join(username_for_uid(uid.0));

        // Ensure the worker's home directory exists
        std::fs::create_dir_all(&worker_home).map_err(Error::Io)?;

        let supervisor_sock_path = self.runtime_dir.join("supervisor.sock");
        let uid_str = uid.0.to_string();
        let gid_str = credentials.gid.0.to_string();
        let runtime_dir_str = self.runtime_dir.to_string_lossy().to_string();
        let env = [
            (OsStr::new("HEARTH_WORKER_UID"), OsStr::new(&uid_str)),
            (OsStr::new("HEARTH_WORKER_GID"), OsStr::new(&gid_str)),
            (OsStr::new("HEARTH_WORKER_ROOT"), worker_home.as_os_str()),
            (
                OsStr::new("HEARTH_SUPERVISOR_SOCKET"),
                supervisor_sock_path.as_os_str(),
            ),
            (
                OsStr::new("HEARTH_RUNTIME_DIR"),
                OsStr::new(&runtime_dir_str),
            ),
        ];

        // Attempt real spawn; if unsupported, keep the Starting placeholder.
        match self.spawner.spawn_worker(
            uid,
            credentials.gid,
            &[],
            std::path::Path::new("/proc/self/exe"),
            &[OsStr::new("worker")],
            &env,
        ) {
            Ok(_child) => {
                // Spawn succeeded; mark Running.
                // Extract fields needed for return value before moving info.
                let return_info = WorkerInfo {
                    uid,
                    state: WorkerState::Running,
                    socket_path: info.socket_path.clone(),
                    generation: info.generation,
                    last_completed: info.last_completed,
                    connection: None,
                };
                info.state = WorkerState::Running;
                let mut registry = self.workers.lock().unwrap();
                registry.insert(uid, info);
                Ok(return_info)
            }
            Err(Error::Platform(PlatformError::NotSupported(_))) => {
                // Spawning not implemented yet; keep Starting placeholder so
                // registry logic can be tested. The worker will not actually
                // exist until the platform adapter lands.
                let return_info = WorkerInfo {
                    uid,
                    state: WorkerState::Starting,
                    socket_path: info.socket_path.clone(),
                    generation: info.generation,
                    last_completed: info.last_completed,
                    connection: None,
                };
                let mut registry = self.workers.lock().unwrap();
                registry.insert(uid, info);
                Ok(return_info)
            }
            Err(e) => Err(e),
        }
    }

    /// Mark a worker as busy (an operation started). Only callers that hold
    /// the worker's IPC channel should transition to Busy.
    pub fn set_busy(&self, uid: PeerUid) -> Result<(), Error> {
        let mut registry = self.workers.lock().unwrap();
        let info = registry.get_mut(&uid).ok_or({
            Error::Validation(crate::error::ValidationError::MissingRequired { field: "worker" })
        })?;
        if info.state == WorkerState::Exited {
            return Err(Error::Validation(
                crate::error::ValidationError::InvalidField {
                    field: "worker state",
                    reason: "worker has exited",
                },
            ));
        }
        info.state = WorkerState::Busy;
        info.generation = self.next_generation();
        Ok(())
    }

    /// Mark a worker as idle (operation completed). Resets the idle-timer
    /// accounting (AGENTS.md rule 9: idle measured from last completed op).
    pub fn set_idle(&self, uid: PeerUid) -> Result<(), Error> {
        let now = now_seconds();
        let mut registry = self.workers.lock().unwrap();
        let info = registry.get_mut(&uid).ok_or({
            Error::Validation(crate::error::ValidationError::MissingRequired { field: "worker" })
        })?;
        info.state = WorkerState::Running;
        info.last_completed = Some(now);
        info.generation = self.next_generation();
        Ok(())
    }

    /// Mark a worker as failed (crashed or exited unexpectedly). Lock state
    /// is owned elsewhere (ADR-0004) and survives this transition.
    pub fn set_failed(&self, uid: PeerUid) -> Result<(), Error> {
        let mut registry = self.workers.lock().unwrap();
        let info = registry.get_mut(&uid).ok_or({
            Error::Validation(crate::error::ValidationError::MissingRequired { field: "worker" })
        })?;
        info.state = WorkerState::Failed;
        info.generation = self.next_generation();
        Ok(())
    }

    /// Mark a worker as exited (graceful shutdown complete).
    pub fn set_exited(&self, uid: PeerUid) -> Result<(), Error> {
        let mut registry = self.workers.lock().unwrap();
        let info = registry.get_mut(&uid).ok_or({
            Error::Validation(crate::error::ValidationError::MissingRequired { field: "worker" })
        })?;
        info.state = WorkerState::Exited;
        info.generation = self.next_generation();
        Ok(())
    }

    /// Look up a worker by uid without creating it.
    pub fn worker(&self, uid: PeerUid) -> Option<WorkerInfo> {
        self.workers
            .lock()
            .unwrap()
            .get(&uid)
            .map(|info| WorkerInfo {
                uid: info.uid,
                state: info.state,
                socket_path: info.socket_path.clone(),
                generation: info.generation,
                last_completed: info.last_completed,
                connection: None,
            })
    }

    /// All known workers (for tests and introspection).
    pub fn all_workers(&self) -> Vec<WorkerInfo> {
        self.workers
            .lock()
            .unwrap()
            .values()
            .map(|info| WorkerInfo {
                uid: info.uid,
                state: info.state,
                socket_path: info.socket_path.clone(),
                generation: info.generation,
                last_completed: info.last_completed,
                connection: None,
            })
            .collect()
    }

    /// Remove a worker from the registry (after confirmed termination).
    pub fn remove_worker(&self, uid: PeerUid) -> Option<WorkerInfo> {
        self.workers.lock().unwrap().remove(&uid)
    }

    /// Allocate the next correlation id for outbound IPC messages.
    pub fn next_correlation_id(&self) -> FrameId {
        FrameId(self.next_corr_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Next monotonic generation counter.
    fn next_generation(&self) -> u64 {
        self.next_corr_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Get-or-create the per-user startup lock.
    fn startup_lock_for(&self, uid: PeerUid) -> Arc<StartupLock> {
        let mut locks = self.startup_locks.lock().unwrap();
        match locks.entry(uid) {
            Entry::Occupied(e) => e.get().clone(),
            Entry::Vacant(e) => {
                let lock = Arc::new(StartupLock::default());
                e.insert(lock.clone());
                lock
            }
        }
    }

    /// Compute the IPC socket path for a worker.
    fn worker_socket_path(&self, uid: PeerUid) -> Result<SocketPath, Error> {
        let path = self.runtime_dir.join(format!("worker-{}.sock", uid.0));
        SocketPath::new(path)
    }

    /// Handle a LOCK request via the embedded lock service.
    pub fn handle_lock(&self, req: LockRequest) -> LockResponse {
        self.lock_service.lock(req)
    }

    /// Handle an UNLOCK request via the embedded lock service.
    pub fn handle_unlock(&self, req: UnlockRequest) -> UnlockResponse {
        self.lock_service.unlock(req)
    }

    /// Handle a lock discovery request via the embedded lock service.
    pub fn handle_lock_discovery(&self, req: LockDiscoveryRequest) -> LockDiscoveryResponse {
        self.lock_service.discover(req)
    }

    /// Clean up expired locks. Returns the number of locks removed.
    pub fn cleanup_expired_locks(&self) -> usize {
        self.lock_service.cleanup_expired()
    }

    /// Get a reference to the lock service for advanced operations.
    pub fn lock_service(&self) -> &LockService {
        &self.lock_service
    }

    /// Register a worker's IPC connection and notify any waiters.
    /// Also drains the initial Busy notification from the worker.
    pub fn register_worker_connection(
        &self,
        uid: PeerUid,
        mut stream: std::os::unix::net::UnixStream,
    ) {
        // First, drain the worker's initial Busy notification.
        // Use a short read timeout so this doesn't block when called after a
        // request/response cycle (worker is idle, no pending notification).
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .ok();
        {
            let mut ipc = crate::ipc::IpcConnection::new(stream);
            let _ = ipc.recv_frame();
            // Put the stream back
            stream = ipc.into_inner();
        }
        // Restore blocking reads for subsequent request/response
        let _ = stream.set_read_timeout(None);

        // First, notify any waiters
        let mut waiters = self.worker_connection_waiters.lock().unwrap();
        if let Some(sender_vec) = waiters.remove(&uid)
            && let Some(sender) = sender_vec.into_iter().next()
        {
            let _ = sender.send(stream);
            return;
        }
        // No waiters, store the connection
        let mut connections = self.worker_connections.lock().unwrap();
        connections.insert(uid, stream);
    }

    /// Wait for a worker's IPC connection to be established.
    /// Returns the connection when the worker connects.
    fn wait_for_worker_connection(
        &self,
        uid: PeerUid,
    ) -> Result<std::os::unix::net::UnixStream, Error> {
        let (tx, rx) = mpsc::channel();
        let tx_for_cleanup = tx.clone();

        // Register the waiter
        {
            let mut waiters = self.worker_connection_waiters.lock().unwrap();
            waiters.entry(uid).or_default().push(tx);
        }

        // A connection may have been stored between get_worker_connection()
        // returning None and registering this waiter. Check once more under
        // the waiter registration so we don't miss it.
        if let Some(s) = self.get_worker_connection(uid) {
            let mut waiters = self.worker_connection_waiters.lock().unwrap();
            if let Some(vec) = waiters.get_mut(&uid) {
                vec.retain(|s| !std::ptr::eq(s, &tx_for_cleanup));
            }
            return Ok(s);
        }

        // Wait for the connection (with timeout)
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(stream) => Ok(stream),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Clean up waiter on timeout
                let mut waiters = self.worker_connection_waiters.lock().unwrap();
                if let Some(vec) = waiters.get_mut(&uid) {
                    vec.retain(|s| !std::ptr::eq(s, &tx_for_cleanup));
                }
                Err(Error::Platform(PlatformError::NotSupported(
                    "worker connection timeout",
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Platform(
                PlatformError::NotSupported("worker connection channel closed"),
            )),
        }
    }

    /// Get a worker's IPC connection if available.
    pub fn get_worker_connection(&self, uid: PeerUid) -> Option<std::os::unix::net::UnixStream> {
        let mut connections = self.worker_connections.lock().unwrap();
        connections.remove(&uid)
    }

    /// Handle a ForwardRequest from the frontend: forward the contained Request
    /// to the appropriate worker and return the ForwardResponse.
    pub fn handle_forward_request(&self, req: ForwardRequest) -> ForwardResponse {
        // Extract the target UID
        let target_uid = PeerUid(req.target_uid);

        // Get or start the worker for this UID
        let worker_info = match self.get_or_start(&PeerCredentials {
            uid: target_uid,
            pid: PeerPid(0),
            gid: PeerGid(0),
        }) {
            Ok(info) => info,
            Err(_) => {
                return ForwardResponse {
                    correlation_id: req.correlation_id,
                    status: 1, // WorkerNotFound
                    http_status: 0,
                    flags: 0,
                    response_payload: Vec::new(),
                };
            }
        };

        // Check worker state
        if !worker_info.state.is_accepting() {
            return ForwardResponse {
                correlation_id: req.correlation_id,
                status: 2, // WorkerBusy
                http_status: 0,
                flags: 0,
                response_payload: Vec::new(),
            };
        }

        // Get the worker's IPC connection, waiting if necessary
        let stream = match self.get_worker_connection(target_uid) {
            Some(s) => s,
            None => {
                // Worker might still be starting up, wait for connection
                match self.wait_for_worker_connection(target_uid) {
                    Ok(s) => s,
                    Err(_) => {
                        return ForwardResponse {
                            correlation_id: req.correlation_id,
                            status: 4, // WorkerCrashed
                            http_status: 0,
                            flags: 0,
                            response_payload: Vec::new(),
                        };
                    }
                }
            }
        };

        // Verify peer is the worker
        let peer_creds = match stream.peer_credentials() {
            Ok(c) => c,
            Err(_) => {
                return ForwardResponse {
                    correlation_id: req.correlation_id,
                    status: 4, // WorkerCrashed
                    http_status: 0,
                    flags: 0,
                    response_payload: Vec::new(),
                };
            }
        };
        if peer_creds.uid != target_uid {
            // Connection is stale or invalid, remove it
            let _ = self.worker_connections.lock().unwrap().remove(&target_uid);
            return ForwardResponse {
                correlation_id: req.correlation_id,
                status: 4, // WorkerCrashed
                http_status: 0,
                flags: 0,
                response_payload: Vec::new(),
            };
        }

        // Mark worker as busy
        let _ = self.set_busy(target_uid);

        // Send the request to worker - the request_payload is the raw payload
        // of a Request frame. We construct a proper Frame and send it.
        // The worker's initial Busy notification was already drained by
        // `register_worker_connection`, so no drain loop is needed here.
        let mut ipc = crate::ipc::IpcConnection::new(stream);

        let request_frame = crate::ipc::Frame {
            version: crate::ipc::PROTOCOL_VERSION,
            kind: crate::ipc::FrameKind(crate::ipc::MessageKind::Request as u8),
            flags: req.flags,
            correlation_id: req.correlation_id,
            payload: req.request_payload,
        };

        // Send the request to worker
        if ipc.send_frame(&request_frame).is_err() {
            let _ = self.set_idle(target_uid);
            return ForwardResponse {
                correlation_id: req.correlation_id,
                status: 4, // WorkerCrashed
                http_status: 0,
                flags: 0,
                response_payload: Vec::new(),
            };
        }

        // Receive response from worker
        let response_frame = match ipc.recv_frame() {
            Ok(f) => f,
            Err(_) => {
                let _ = self.set_idle(target_uid);
                return ForwardResponse {
                    correlation_id: req.correlation_id,
                    status: 4, // WorkerCrashed
                    http_status: 0,
                    flags: 0,
                    response_payload: Vec::new(),
                };
            }
        };

        // Mark worker as idle
        let _ = self.set_idle(target_uid);

        // Encode response frame
        let response_payload = response_frame.payload.clone();

        // Extract HTTP status from response if possible
        let http_status = if let Ok(resp) = Response::from_frame(&response_frame) {
            resp.status_code
        } else {
            500
        };

        // Put the connection back for reuse
        self.register_worker_connection(target_uid, ipc.into_inner());

        ForwardResponse {
            correlation_id: req.correlation_id,
            status: 0, // OK
            http_status,
            flags: 0,
            response_payload,
        }
    }
}

impl Default for Supervisor {
    /// Default supervisor using the Linux spawner with sandbox paths.
    /// Only for tests and placeholder use.
    fn default() -> Self {
        use crate::platform::linux::LinuxProcessSpawner;
        let runtime_dir = std::path::PathBuf::from("/run/hearth");
        let worker_root = std::path::PathBuf::from("/home");
        let spawner = LinuxProcessSpawner::new(worker_root.clone(), runtime_dir.clone());
        Self::new(Box::new(spawner), runtime_dir, worker_root)
    }
}

// --- Seconds-since-epoch ----------------------------------------------------

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{PeerGid, PeerPid};
    use std::sync::Arc;
    use tempfile::tempdir;

    /// A spawner that records spawn attempts and succeeds.
    #[derive(Clone)]
    struct RecordingSpawner {
        calls: Arc<Mutex<Vec<PeerUid>>>,
        fail: bool,
    }

    impl RecordingSpawner {
        fn new() -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                fail: false,
            }
        }

        fn with_fail() -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                fail: true,
            }
        }

        fn calls(&self) -> Vec<PeerUid> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ProcessSpawner for RecordingSpawner {
        fn spawn_worker(
            &self,
            uid: PeerUid,
            _gid: PeerGid,
            _supplementary_gids: &[PeerGid],
            _executable: &std::path::Path,
            _args: &[&std::ffi::OsStr],
            _env: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
        ) -> Result<std::process::Child, Error> {
            self.calls.lock().unwrap().push(uid);
            if self.fail {
                return Err(Error::Platform(PlatformError::SpawnFailed(
                    std::io::Error::other("spawn failed"),
                )));
            }
            Ok(std::process::Command::new("true").spawn().unwrap())
        }
    }

    fn creds(uid: u32) -> PeerCredentials {
        PeerCredentials {
            uid: PeerUid(uid),
            pid: PeerPid(1),
            gid: PeerGid(uid),
        }
    }

    #[test]
    fn get_or_start_creates_worker() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        let info = sup.get_or_start(&creds(1000)).expect("start worker");
        assert_eq!(info.uid, PeerUid(1000));
        assert_eq!(info.state, WorkerState::Running);
        assert!(spawner.calls().contains(&PeerUid(1000)));
    }

    #[test]
    fn get_or_start_reuses_existing_worker() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        let info1 = sup.get_or_start(&creds(1000)).expect("start");
        let info2 = sup.get_or_start(&creds(1000)).expect("reuse");
        assert_eq!(info1.generation, info2.generation);
        assert_eq!(spawner.calls().len(), 1, "only one spawn for same user");
    }

    #[test]
    fn different_users_get_different_workers() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        let a = sup.get_or_start(&creds(1000)).expect("start a");
        let b = sup.get_or_start(&creds(1001)).expect("start b");
        assert_ne!(a.uid, b.uid);
        assert_eq!(spawner.calls().len(), 2);
    }

    #[test]
    fn spawn_failure_propagates() {
        let spawner = RecordingSpawner::with_fail();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        let err = sup.get_or_start(&creds(1000)).unwrap_err();
        assert!(matches!(
            err,
            Error::Platform(PlatformError::SpawnFailed(_))
        ));
    }

    #[test]
    fn busy_and_idle_transitions() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        sup.get_or_start(&creds(1000)).expect("start");

        sup.set_busy(PeerUid(1000)).expect("busy");
        assert_eq!(sup.worker(PeerUid(1000)).unwrap().state, WorkerState::Busy);

        sup.set_idle(PeerUid(1000)).expect("idle");
        let info = sup.worker(PeerUid(1000)).unwrap();
        assert_eq!(info.state, WorkerState::Running);
        assert!(info.last_completed.is_some());
    }

    #[test]
    fn failed_worker_can_be_restarted() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        sup.get_or_start(&creds(1000)).expect("start");
        sup.set_failed(PeerUid(1000)).expect("fail");
        assert_eq!(
            sup.worker(PeerUid(1000)).unwrap().state,
            WorkerState::Failed
        );

        // get_or_start should restart because state is Failed (not Exited).
        let info2 = sup.get_or_start(&creds(1000)).expect("restart");
        assert_eq!(info2.state, WorkerState::Running);
        assert_eq!(spawner.calls().len(), 2);
    }

    #[test]
    fn exited_worker_is_not_reused_without_restart() {
        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );
        sup.get_or_start(&creds(1000)).expect("start");
        sup.set_exited(PeerUid(1000)).expect("exit");
        assert_eq!(
            sup.worker(PeerUid(1000)).unwrap().state,
            WorkerState::Exited
        );

        // get_or_start on Exited should spawn a new worker.
        let info2 = sup.get_or_start(&creds(1000)).expect("restart");
        assert_eq!(info2.state, WorkerState::Running);
        assert_eq!(spawner.calls().len(), 2);
    }

    // --- Lock service tests ---

    #[test]
    fn lock_service_create_and_discover() {
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // Create a lock request
        let req = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };

        let resp = sup.handle_lock(req);
        assert_eq!(resp.status_code, 200);
        assert!(resp.lock_info.is_some());
        let lock_info = resp.lock_info.unwrap();
        assert_eq!(lock_info.owner_uid, 1000);
        assert_eq!(lock_info.lock_scope, LockScope::Exclusive);

        // Discover the lock
        let discover_req = crate::ipc::LockDiscoveryRequest {
            correlation_id: FrameId(2),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            include_all_users: false,
        };

        let discover_resp = sup.handle_lock_discovery(discover_req);
        assert_eq!(discover_resp.status_code, 200);
        assert_eq!(discover_resp.locks.len(), 1);
        assert_eq!(discover_resp.locks[0].token, lock_info.token);
    }

    #[test]
    fn lock_service_exclusive_conflicts() {
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // First lock
        let req1 = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp1 = sup.handle_lock(req1);
        assert_eq!(resp1.status_code, 200);

        // Second lock on same resource by different user should conflict
        let req2 = LockRequest {
            correlation_id: FrameId(2),
            owner_uid: 1001,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp2 = sup.handle_lock(req2);
        assert_eq!(resp2.status_code, 423); // Locked
    }

    #[test]
    fn lock_service_shared_locks_compatible() {
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // First shared lock
        let req1 = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Shared,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp1 = sup.handle_lock(req1);
        assert_eq!(resp1.status_code, 200);

        // Second shared lock on same resource should succeed
        let req2 = LockRequest {
            correlation_id: FrameId(2),
            owner_uid: 1001,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Shared,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp2 = sup.handle_lock(req2);
        assert_eq!(resp2.status_code, 200);
    }

    #[test]
    fn lock_service_unlock() {
        use crate::ipc::UnlockRequest;
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // Create a lock
        let req = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp = sup.handle_lock(req);
        assert_eq!(resp.status_code, 200);
        let token = resp.lock_info.unwrap().token;

        // Unlock with correct owner
        let unlock_req = UnlockRequest {
            correlation_id: FrameId(2),
            owner_uid: 1000,
            token: token.clone(),
        };
        let unlock_resp = sup.handle_unlock(unlock_req);
        assert_eq!(unlock_resp.status_code, 204);

        // Verify lock is gone
        let discover_req = crate::ipc::LockDiscoveryRequest {
            correlation_id: FrameId(3),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            include_all_users: false,
        };
        let discover_resp = sup.handle_lock_discovery(discover_req);
        assert_eq!(discover_resp.locks.len(), 0);
    }

    #[test]
    fn lock_service_unlock_wrong_owner_fails() {
        use crate::ipc::UnlockRequest;
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // Create a lock
        let req = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/file.txt".to_string(),
        };
        let resp = sup.handle_lock(req);
        assert_eq!(resp.status_code, 200);
        let token = resp.lock_info.unwrap().token;

        // Try to unlock with wrong owner
        let unlock_req = UnlockRequest {
            correlation_id: FrameId(2),
            owner_uid: 1001, // Different user
            token,
        };
        let unlock_resp = sup.handle_unlock(unlock_req);
        assert_eq!(unlock_resp.status_code, 403); // Forbidden
    }

    #[test]
    fn lock_service_depth_infinity_covers_children() {
        use crate::ipc::{FrameId, LockDepth, LockRequest, LockScope, LockType};

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        // Create depth-infinity lock on collection
        let req = LockRequest {
            correlation_id: FrameId(1),
            owner_uid: 1000,
            path: "/collection".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Infinity,
            timeout_seconds: 3600,
            lock_root: "/collection".to_string(),
        };
        let resp = sup.handle_lock(req);
        assert_eq!(resp.status_code, 200);

        // Try to lock a child resource - should conflict
        let req2 = LockRequest {
            correlation_id: FrameId(2),
            owner_uid: 1001,
            path: "/collection/file.txt".to_string(),
            lock_type: LockType::Write,
            lock_scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            timeout_seconds: 3600,
            lock_root: "/collection/file.txt".to_string(),
        };
        let resp2 = sup.handle_lock(req2);
        assert_eq!(resp2.status_code, 423); // Locked
    }

    // --- Worker connection management tests ---

    #[test]
    fn register_worker_connection_stores_when_no_waiter() {
        use std::os::unix::net::UnixStream;

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        let (worker_sock, _supervisor_sock) = UnixStream::pair().expect("socketpair");
        // Send a Busy notification so the drain in register_worker_connection succeeds
        let mut ipc = crate::ipc::IpcConnection::new(worker_sock);
        let frame = crate::ipc::Notification::Busy
            .into_frame(crate::ipc::FrameId(1))
            .expect("encode busy");
        ipc.send_frame(&frame).expect("send busy");
        let worker_sock = ipc.into_inner();

        let uid = crate::platform::PeerUid(1000);
        sup.register_worker_connection(uid, worker_sock);

        // Connection should be stored
        let stored = sup.get_worker_connection(uid);
        assert!(
            stored.is_some(),
            "connection should be stored when no waiter"
        );
    }

    #[test]
    fn register_worker_connection_notifies_waiter() {
        use std::os::unix::net::UnixStream;

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        let uid = crate::platform::PeerUid(1000);

        // Register a waiter first
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut waiters = sup.worker_connection_waiters.lock().unwrap();
            waiters.entry(uid).or_default().push(tx);
        }

        // Create a worker connection and send Busy notification
        let (worker_sock, _supervisor_sock) = UnixStream::pair().expect("socketpair");
        let mut ipc = crate::ipc::IpcConnection::new(worker_sock);
        let frame = crate::ipc::Notification::Busy
            .into_frame(crate::ipc::FrameId(1))
            .expect("encode busy");
        ipc.send_frame(&frame).expect("send busy");
        let worker_sock = ipc.into_inner();

        // Register the connection - should notify the waiter
        sup.register_worker_connection(uid, worker_sock);

        // Waiter should receive the stream
        let received = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(received.is_ok(), "waiter should receive the stream");
    }

    #[test]
    fn wait_for_worker_connection_finds_stored_connection() {
        use std::os::unix::net::UnixStream;

        let spawner = RecordingSpawner::new();
        let dir = tempdir().unwrap();
        let sup = Supervisor::new(
            Box::new(spawner),
            dir.path().to_path_buf(),
            dir.path().to_path_buf(),
        );

        let uid = crate::platform::PeerUid(1000);

        // Store a connection first (simulating worker connecting before waiter registers)
        let (worker_sock, _supervisor_sock) = UnixStream::pair().expect("socketpair");
        let mut ipc = crate::ipc::IpcConnection::new(worker_sock);
        let frame = crate::ipc::Notification::Busy
            .into_frame(crate::ipc::FrameId(1))
            .expect("encode busy");
        ipc.send_frame(&frame).expect("send busy");
        let worker_sock = ipc.into_inner();

        sup.register_worker_connection(uid, worker_sock);

        // Now wait_for_worker_connection should find the stored connection immediately
        let result = sup.wait_for_worker_connection(uid);
        assert!(result.is_ok(), "should find stored connection");
        let _stream = result.unwrap();
    }
}
