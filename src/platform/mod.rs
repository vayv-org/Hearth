//! Platform boundary abstractions.
//!
//! OS-specific process, credential, socket, and sandbox operations live behind
//! these traits. Concrete implementations are provided per target operating
//! system. Linux and OpenBSD are supported.
//!
//! No `std::os::unix` type appears in this module's public API.

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "linux")]
pub mod linux_sandbox;

#[cfg(target_os = "openbsd")]
pub mod openbsd;

// Re-export sandbox types for the current target.
#[cfg(target_os = "openbsd")]
pub use openbsd::{OpenBSDSupervisorSandbox, OpenBSDWorkerSandbox};

#[cfg(target_os = "linux")]
pub use linux_sandbox::LinuxWorkerSandbox;

use crate::error::Error;
use std::ffi::OsStr;
use std::path::Path;

// --- Identity newtypes -----------------------------------------------------

/// Operating-system user identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerUid(pub u32);

/// Operating-system process identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerPid(pub u32);

/// Operating-system group identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerGid(pub u32);

/// Credentials of the peer on the other end of a socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCredentials {
    pub uid: PeerUid,
    pub pid: PeerPid,
    pub gid: PeerGid,
}

// --- Traits ----------------------------------------------------------------

/// A connected socket that can report its peer's operating-system credentials.
///
/// This is the trust boundary through which a worker's identity is verified
/// after spawn (ADR-0003 direction). Implementations are OS-specific; the
/// trait stays portable.
pub trait SocketPeer {
    fn peer_credentials(&self) -> Result<PeerCredentials, Error>;
}

/// Spawns a worker process under a target operating-system identity.
///
/// The supervisor is the sole spawner (ADR-0003 direction). This trait is the
/// platform boundary through which that happens. Both Linux and OpenBSD
/// implementations perform credential transitions (initgroups/setgid/setuid)
/// in a pre-exec hook.
pub trait ProcessSpawner: Send + Sync {
    fn spawn_worker(
        &self,
        uid: PeerUid,
        gid: PeerGid,
        supplementary_gids: &[PeerGid],
        executable: &Path,
        args: &[&OsStr],
        env: &[(&OsStr, &OsStr)],
    ) -> Result<std::process::Child, Error>;
}
