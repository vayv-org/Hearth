//! Lock service (ADR-0004: Supervisor-embedded, Proposed).
//!
//! WebDAV lock state must outlive a worker process (AGENTS.md rule 7).
//! This is a stub implementation; the full WAL/file persistence and crash
//! semantics are deferred until ADR-0004 is Accepted.

use crate::error::{Error, ValidationError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

// --- Lock types -------------------------------------------------------------

/// A WebDAV lock token (opaque, unguessable identifier per RFC 4918 §6.5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockToken(pub String);

/// Lock scope (RFC 4918 §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockScope {
    Exclusive,
    Shared,
}

/// Lock type (RFC 4918 §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockType {
    Write,
}

/// Lock depth (RFC 4918 §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockDepth {
    Zero,
    Infinity,
}

/// Lock owner (RFC 4918 §6.4) - the authenticated principal who created the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockOwner(pub String);

/// A single lock entry.
#[derive(Debug, Clone)]
pub struct Lock {
    pub token: LockToken,
    pub scope: LockScope,
    pub lock_type: LockType,
    pub depth: LockDepth,
    pub owner: LockOwner,
    pub root: String,              // The locked resource path
    pub timeout: Option<Duration>, // None = infinite
    pub created_at: SystemTime,
    pub expires_at: Option<SystemTime>,
}

impl Lock {
    /// Check if this lock conflicts with another lock on the same resource.
    ///
    /// Per RFC 4918 §6.1 statements 3-4 and §9.10.5 Lock Compatibility Table:
    /// - Exclusive locks conflict with any other lock (exclusive or shared)
    /// - Shared locks conflict with exclusive locks but not other shared locks
    pub fn conflicts_with(&self, other: &Lock) -> bool {
        match (self.scope, other.scope) {
            (LockScope::Exclusive, _) => true,
            (_, LockScope::Exclusive) => true,
            (LockScope::Shared, LockScope::Shared) => false,
        }
    }

    /// Check if this lock is expired.
    pub fn is_expired(&self) -> bool {
        self.expires_at
            .map(|exp| SystemTime::now() >= exp)
            .unwrap_or(false)
    }

    /// Check if a path is covered by this lock's depth.
    pub fn covers_path(&self, path: &str) -> bool {
        match self.depth {
            LockDepth::Zero => path == self.root,
            LockDepth::Infinity => {
                path.starts_with(&self.root)
                    && (path == self.root || path.starts_with(&format!("{}/", self.root)))
            }
        }
    }
}

// --- Lock Manager -----------------------------------------------------------

/// In-memory lock manager (stub).
///
/// Per ADR-0004 (Proposed), this will be embedded in the Supervisor with
/// WAL/file persistence. For now, it's a simple in-memory store.
#[derive(Debug, Default)]
pub struct LockManager {
    locks: Arc<Mutex<HashMap<String, Vec<Lock>>>>, // resource path -> locks
}

impl LockManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new lock (RFC 4918 §9.10 LOCK).
    pub fn create_lock(
        &self,
        root: &str,
        scope: LockScope,
        lock_type: LockType,
        depth: LockDepth,
        owner: LockOwner,
        timeout: Option<Duration>,
    ) -> Result<Lock, Error> {
        let mut locks = self.locks.lock().unwrap();

        // Check for conflicting locks on the same resource (and parents for depth=infinity)
        let existing = locks.get(root).cloned().unwrap_or_default();
        let new_lock = Lock {
            token: LockToken(format!("opaquelocktoken:{}", uuid::Uuid::new_v4())),
            scope,
            lock_type,
            depth,
            owner: owner.clone(),
            root: root.to_string(),
            timeout,
            created_at: SystemTime::now(),
            expires_at: timeout.map(|t| SystemTime::now() + t),
        };

        // Check conflicts with existing locks on this resource
        for lock in &existing {
            if lock.conflicts_with(&new_lock) && !lock.is_expired() {
                return Err(Error::Validation(ValidationError::InvalidField {
                    field: "lock",
                    reason: "conflicts with existing lock",
                }));
            }
        }

        // For depth=infinity, also check parent resources for conflicting locks
        if depth == LockDepth::Infinity {
            let mut parent = root;
            while let Some(suffix) = parent.strip_suffix('/') {
                if let Some(idx) = suffix.rfind('/') {
                    let p = &suffix[..=idx];
                    if let Some(parent_locks) = locks.get(p) {
                        for lock in parent_locks {
                            if lock.conflicts_with(&new_lock) && !lock.is_expired() {
                                return Err(Error::Validation(ValidationError::InvalidField {
                                    field: "lock",
                                    reason: "conflicts with parent collection lock",
                                }));
                            }
                        }
                    }
                    parent = p;
                } else {
                    break;
                }
            }
        }

        // Add the lock
        locks
            .entry(root.to_string())
            .or_default()
            .push(new_lock.clone());
        Ok(new_lock)
    }

    /// Refresh a lock's timeout (RFC 4918 §9.10 LOCK with If header).
    pub fn refresh_lock(
        &self,
        root: &str,
        token: &LockToken,
        timeout: Duration,
    ) -> Result<Lock, Error> {
        let mut locks = self.locks.lock().unwrap();
        let resource_locks =
            locks
                .get_mut(root)
                .ok_or(Error::Validation(ValidationError::MissingRequired {
                    field: "lock",
                }))?;

        let lock = resource_locks
            .iter_mut()
            .find(|l| l.token == *token)
            .ok_or({
                Error::Validation(ValidationError::InvalidField {
                    field: "lock token",
                    reason: "not found",
                })
            })?;

        lock.timeout = Some(timeout);
        lock.expires_at = Some(SystemTime::now() + timeout);
        Ok(lock.clone())
    }

    /// Delete a lock (RFC 4918 §9.11 UNLOCK).
    pub fn delete_lock(&self, root: &str, token: &LockToken) -> Result<(), Error> {
        let mut locks = self.locks.lock().unwrap();
        let resource_locks =
            locks
                .get_mut(root)
                .ok_or(Error::Validation(ValidationError::MissingRequired {
                    field: "lock",
                }))?;

        let idx = resource_locks
            .iter()
            .position(|l| l.token == *token)
            .ok_or({
                Error::Validation(ValidationError::InvalidField {
                    field: "lock token",
                    reason: "not found",
                })
            })?;

        resource_locks.remove(idx);
        if resource_locks.is_empty() {
            locks.remove(root);
        }
        Ok(())
    }

    /// Get all locks on a resource (for lockdiscovery).
    pub fn get_locks(&self, root: &str) -> Vec<Lock> {
        let locks = self.locks.lock().unwrap();
        locks
            .get(root)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| !l.is_expired())
            .collect()
    }

    /// Get all locks covering a path (for conflict checking).
    pub fn get_locks_covering(&self, path: &str) -> Vec<Lock> {
        let locks = self.locks.lock().unwrap();
        let mut result = Vec::new();
        for resource_locks in locks.values() {
            for lock in resource_locks {
                if !lock.is_expired() && lock.covers_path(path) {
                    result.push(lock.clone());
                }
            }
        }
        result
    }

    /// Check if a path is locked in a way that conflicts with the requested access.
    pub fn check_lock_conflict(&self, path: &str, requested_scope: LockScope) -> Option<Lock> {
        self.get_locks_covering(path).into_iter().find(|lock| {
            lock.scope == LockScope::Exclusive || requested_scope == LockScope::Exclusive
        })
    }

    /// Clean up expired locks.
    pub fn cleanup_expired(&self) {
        let mut locks = self.locks.lock().unwrap();
        for resource_locks in locks.values_mut() {
            resource_locks.retain(|l| !l.is_expired());
        }
        locks.retain(|_, v| !v.is_empty());
    }
}

// UUID generation (inline to avoid dependency; replace with uuid crate later)
mod uuid {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub struct Uuid(u128);

    impl Uuid {
        pub fn new_v4() -> Self {
            // Simple counter + timestamp for testing; not cryptographically random
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let cnt = COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
            Uuid((ts << 64) | cnt)
        }
    }

    impl std::fmt::Display for Uuid {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let bytes = self.0.to_be_bytes();
            write!(
                f,
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                bytes[0],
                bytes[1],
                bytes[2],
                bytes[3],
                bytes[4],
                bytes[5],
                bytes[6],
                bytes[7],
                bytes[8],
                bytes[9],
                bytes[10],
                bytes[11],
                bytes[12],
                bytes[13],
                bytes[14],
                bytes[15]
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn owner() -> LockOwner {
        LockOwner("user:1000".to_string())
    }

    #[test]
    fn create_and_get_lock() {
        let mgr = LockManager::new();
        let lock = mgr
            .create_lock(
                "/file.txt",
                LockScope::Exclusive,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(3600)),
            )
            .unwrap();

        let locks = mgr.get_locks("/file.txt");
        assert_eq!(locks.len(), 1);
        assert_eq!(locks[0].token, lock.token);
    }

    #[test]
    fn exclusive_lock_conflicts_with_existing() {
        let mgr = LockManager::new();
        mgr.create_lock(
            "/file.txt",
            LockScope::Exclusive,
            LockType::Write,
            LockDepth::Zero,
            owner(),
            Some(Duration::from_secs(3600)),
        )
        .unwrap();

        let err = mgr
            .create_lock(
                "/file.txt",
                LockScope::Exclusive,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(3600)),
            )
            .unwrap_err();

        assert!(matches!(err, Error::Validation(_)));
    }

    #[test]
    fn shared_locks_dont_conflict() {
        let mgr = LockManager::new();
        mgr.create_lock(
            "/file.txt",
            LockScope::Shared,
            LockType::Write,
            LockDepth::Zero,
            owner(),
            Some(Duration::from_secs(3600)),
        )
        .unwrap();

        let _lock2 = mgr
            .create_lock(
                "/file.txt",
                LockScope::Shared,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(3600)),
            )
            .unwrap();

        assert_eq!(mgr.get_locks("/file.txt").len(), 2);
    }

    #[test]
    fn exclusive_conflicts_with_shared() {
        let mgr = LockManager::new();
        mgr.create_lock(
            "/file.txt",
            LockScope::Shared,
            LockType::Write,
            LockDepth::Zero,
            owner(),
            Some(Duration::from_secs(3600)),
        )
        .unwrap();

        let err = mgr
            .create_lock(
                "/file.txt",
                LockScope::Exclusive,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(3600)),
            )
            .unwrap_err();

        assert!(matches!(err, Error::Validation(_)));
    }

    #[test]
    fn depth_infinity_covers_children() {
        let mgr = LockManager::new();
        mgr.create_lock(
            "/collection",
            LockScope::Exclusive,
            LockType::Write,
            LockDepth::Infinity,
            owner(),
            Some(Duration::from_secs(3600)),
        )
        .unwrap();

        let conflicts = mgr.check_lock_conflict("/collection/file.txt", LockScope::Exclusive);
        assert!(conflicts.is_some());
    }

    #[test]
    fn unlock_removes_lock() {
        let mgr = LockManager::new();
        let lock = mgr
            .create_lock(
                "/file.txt",
                LockScope::Exclusive,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(3600)),
            )
            .unwrap();

        mgr.delete_lock("/file.txt", &lock.token).unwrap();
        assert!(mgr.get_locks("/file.txt").is_empty());
    }

    #[test]
    fn refresh_lock_updates_expiry() {
        let mgr = LockManager::new();
        let lock = mgr
            .create_lock(
                "/file.txt",
                LockScope::Exclusive,
                LockType::Write,
                LockDepth::Zero,
                owner(),
                Some(Duration::from_secs(1)),
            )
            .unwrap();

        std::thread::sleep(Duration::from_millis(50));
        let refreshed = mgr
            .refresh_lock("/file.txt", &lock.token, Duration::from_secs(3600))
            .unwrap();
        assert!(refreshed.expires_at.is_some());
        assert!(!refreshed.is_expired());
    }
}
