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
use crate::ipc::{FrameId, SocketPath};
use crate::platform::{PeerCredentials, PeerUid, ProcessSpawner};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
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

// --- Worker info ------------------------------------------------------------

/// Bookkeeping for a registered worker.
#[derive(Debug, Clone)]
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

/// The supervisor: sole owner of worker lifecycle and identity.
///
/// Holds a registry keyed by authenticated principal (OS uid). Frontends ask
/// the supervisor for a principal's worker; the supervisor returns an existing
/// worker or starts a new one.
pub struct Supervisor {
    /// Workers by OS uid.
    workers: Mutex<HashMap<PeerUid, WorkerInfo>>,
    /// Per-user startup locks, created lazily.
    startup_locks: Mutex<HashMap<PeerUid, Arc<StartupLock>>>,
    /// Next correlation id for outbound IPC messages.
    next_corr_id: AtomicU64,
    /// Platform spawner (for creating worker processes).
    spawner: Box<dyn ProcessSpawner>,
    /// Directory where per-worker sockets are placed.
    runtime_dir: PathBuf,
}

use std::sync::Arc;

impl Supervisor {
    /// Create a new supervisor with the given platform spawner.
    pub fn new(spawner: Box<dyn ProcessSpawner>, runtime_dir: PathBuf) -> Self {
        Self {
            workers: Mutex::new(HashMap::new()),
            startup_locks: Mutex::new(HashMap::new()),
            next_corr_id: AtomicU64::new(1),
            spawner,
            runtime_dir,
        }
    }

    /// Get-or-start the worker for the given authenticated principal.
    ///
    /// Serializes concurrent startup for the same user so only one worker is
    /// ever created per OS uid. Returns the worker's info (including its IPC
    /// socket path) so the frontend can route requests.
    pub fn get_or_start(&self, credentials: &PeerCredentials) -> Result<WorkerInfo, Error> {
        let uid = credentials.uid;

        // Fast path: worker already exists and can accept work.
        {
            let registry = self.workers.lock().unwrap();
            if let Some(info) = registry.get(&uid)
                && matches!(info.state, WorkerState::Running | WorkerState::Busy)
            {
                return Ok(info.clone());
            }
        }

        // Slow path: need to (re)start. Serialize per user.
        let startup_lock = self.startup_lock_for(uid);
        let _guard = startup_lock.inner.lock().unwrap();

        // Re-check after acquiring the per-user lock (another request may
        // have started the worker while we waited).
        {
            let registry = self.workers.lock().unwrap();
            if let Some(info) = registry.get(&uid)
                && matches!(info.state, WorkerState::Running | WorkerState::Busy)
            {
                return Ok(info.clone());
            }
        }

        // Spawn a new worker. If spawning is not supported yet, return a
        // worker info in `Starting` state so callers can proceed with a
        // placeholder socket path (for testing the registry logic).
        let socket_path = self.worker_socket_path(uid)?;
        let generation = self.next_generation();
        let info = WorkerInfo {
            uid,
            state: WorkerState::Starting,
            socket_path,
            generation,
            last_completed: None,
        };

        // Attempt real spawn; if unsupported, keep the Starting placeholder.
        match self.spawner.spawn_worker(
            uid,
            credentials.gid,
            &[],
            std::path::Path::new("/proc/self/exe"),
            &[OsStr::new("hearth-worker")],
        ) {
            Ok(_child) => {
                // Spawn succeeded; mark Running.
                let mut info = info;
                info.state = WorkerState::Running;
                let mut registry = self.workers.lock().unwrap();
                registry.insert(uid, info.clone());
                Ok(info)
            }
            Err(Error::Platform(PlatformError::NotSupported(_))) => {
                // Spawning not implemented yet; keep Starting placeholder so
                // registry logic can be tested. The worker will not actually
                // exist until the platform adapter lands.
                let mut registry = self.workers.lock().unwrap();
                registry.insert(uid, info.clone());
                Ok(info)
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
        self.workers.lock().unwrap().get(&uid).cloned()
    }

    /// All known workers (for tests and introspection).
    pub fn all_workers(&self) -> Vec<WorkerInfo> {
        self.workers.lock().unwrap().values().cloned().collect()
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
}

impl Default for Supervisor {
    /// Default supervisor using the not-yet-implemented Linux spawner and a
    /// well-known runtime directory. Only for tests and placeholder use.
    fn default() -> Self {
        use crate::platform::linux::LinuxProcessSpawner;
        Self::new(
            Box::new(LinuxProcessSpawner),
            std::path::PathBuf::from("/run/hearth"),
        )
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
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
        );
        let info = sup.get_or_start(&creds(1000)).expect("start worker");
        assert_eq!(info.uid, PeerUid(1000));
        assert_eq!(info.state, WorkerState::Running);
        assert!(spawner.calls().contains(&PeerUid(1000)));
    }

    #[test]
    fn get_or_start_reuses_existing_worker() {
        let spawner = RecordingSpawner::new();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
        );
        let info1 = sup.get_or_start(&creds(1000)).expect("start");
        let info2 = sup.get_or_start(&creds(1000)).expect("reuse");
        assert_eq!(info1.generation, info2.generation);
        assert_eq!(spawner.calls().len(), 1, "only one spawn for same user");
    }

    #[test]
    fn different_users_get_different_workers() {
        let spawner = RecordingSpawner::new();
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
        );
        let a = sup.get_or_start(&creds(1000)).expect("start a");
        let b = sup.get_or_start(&creds(1001)).expect("start b");
        assert_ne!(a.uid, b.uid);
        assert_eq!(spawner.calls().len(), 2);
    }

    #[test]
    fn spawn_failure_propagates() {
        let spawner = RecordingSpawner::with_fail();
        let sup = Supervisor::new(
            Box::new(spawner),
            std::path::PathBuf::from("/tmp/hearth-test"),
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
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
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
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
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
        let sup = Supervisor::new(
            Box::new(spawner.clone()),
            std::path::PathBuf::from("/tmp/hearth-test"),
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
}
