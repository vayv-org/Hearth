//! OpenBSD platform adapter.
//!
//! Only compiled on OpenBSD. Implements `SocketPeer` via `getpeereid(2)` and
//! `ProcessSpawner` via `fork`/`exec` with credential transitions and
//! `pledge`/`unveil` sandboxing.
//!
//! References:
//! - getpeereid(2): https://man.openbsd.org/getpeereid.2
//! - pledge(2): https://man.openbsd.org/pledge.2
//! - unveil(2): https://man.openbsd.org/unveil.2
//! - fork(2): https://man.openbsd.org/fork.2
//! - setuid(2): https://man.openbsd.org/setuid.2
//! - setgid(2): https://man.openbsd.org/setgid.2
//! - initgroups(3): https://man.openbsd.org/initgroups.3
//! - execve(2): https://man.openbsd.org/execve.2

use std::ffi::{CString, OsStr};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::{PeerCredentials, PeerGid, PeerPid, PeerUid, ProcessSpawner, SocketPeer};
use crate::error::{Error, PlatformError};

/// OpenBSD `getpeereid` wrapper.
///
/// Returns the effective uid and pid of the peer connected to a Unix-domain socket.
/// This is the OpenBSD equivalent of Linux's `SO_PEERCRED`.
fn getpeereid(fd: std::os::unix::io::RawFd) -> Result<(u32, u32), std::io::Error> {
    let mut uid: libc::uid_t = 0;
    let mut pid: libc::pid_t = 0;
    // SAFETY: `getpeereid` takes a valid file descriptor and two mutable pointers
    // to `uid_t` and `pid_t`. Both pointers point to valid stack variables.
    // The function returns 0 on success, -1 on error with errno set.
    let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut pid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((uid as u32, pid as u32))
}

impl SocketPeer for UnixStream {
    fn peer_credentials(&self) -> Result<PeerCredentials, Error> {
        let fd = self.as_raw_fd();
        let (uid, pid) = getpeereid(fd)
            .map_err(|e| Error::Platform(PlatformError::CredentialsUnavailable(e)))?;
        // OpenBSD's getpeereid returns only uid and pid, not gid.
        // We use the same value for gid as a reasonable default; the primary
        // trust decision is based on uid. The supervisor binds the full
        // credential set (including supplementary groups) at spawn time.
        Ok(PeerCredentials {
            uid: PeerUid(uid),
            pid: PeerPid(pid),
            gid: PeerGid(uid), // gid not available from getpeereid; use uid as proxy
        })
    }
}

/// OpenBSD process spawner with credential transitions and sandboxing.
///
/// Spawns a worker process under the target OS identity:
/// 1. fork()
/// 2. In child: setgroups/initgroups → setgid → setuid
/// 3. In child: pledge(2) promises for worker
/// 4. In child: unveil(2) allowed paths
/// 5. In child: execve the worker binary
/// 6. Parent receives Child handle with pipes for stdin/stdout/stderr
pub struct OpenBSDProcessSpawner;

impl ProcessSpawner for OpenBSDProcessSpawner {
    fn spawn_worker(
        &self,
        uid: PeerUid,
        gid: PeerGid,
        supplementary_gids: &[PeerGid],
        executable: &Path,
        args: &[&OsStr],
        env: &[(&OsStr, &OsStr)],
    ) -> Result<Child, Error> {
        // Build the command with pipes for IPC
        let mut cmd = Command::new(executable);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(env.iter().copied());

        // Copy supplementary gids and uid/gid for the 'static closure.
        let supplementary_gids_owned: Vec<PeerGid> = supplementary_gids.to_vec();
        let uid_val = uid.0;
        let gid_val = gid.0;

        // Extract unveil paths from environment (set by supervisor)
        let home_dir = env
            .iter()
            .find(|(k, _)| k == "HEARTH_WORKER_ROOT")
            .map(|(_, v)| v.to_os_string());
        let runtime_dir = env
            .iter()
            .find(|(k, _)| k == "HEARTH_RUNTIME_DIR")
            .map(|(_, v)| v.to_os_string());

        // SAFETY: We use the unsafe `pre_exec` hook to perform credential
        // transitions and sandboxing in the child process after fork but before exec.
        // This is the standard pattern for privilege separation on Unix.
        #[cfg(target_os = "openbsd")]
        unsafe {
            cmd.pre_exec(move || {
                // 1. Initialize supplementary group access list for the target user.
                //    This must happen BEFORE setgid/setuid because after setuid
                //    we lose the privilege to call setgroups/initgroups.
                let gid_val = gid_val as libc::gid_t;
                let uid_val = uid_val as libc::uid_t;

                // Build supplementary groups array (primary gid + additional)
                let mut groups: Vec<libc::gid_t> = vec![gid_val];
                for sgid in &supplementary_gids_owned {
                    groups.push(sgid.0 as libc::gid_t);
                }

                // initgroups sets the supplementary group access list.
                // It requires root privilege (we have it in the child pre-exec).
                if libc::initgroups(std::ptr::null(), gid_val) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // 2. Set effective/resaved GID.
                if libc::setresgid(gid_val, gid_val, gid_val) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // 3. Set effective/resaved UID.
                if libc::setresuid(uid_val, uid_val, uid_val) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // 4. pledge(2) - restrict system calls for the worker process.
                //    Promises chosen for a WebDAV worker:
                //    - stdio: read/write stdin/stdout/stderr
                //    - rpath: read files (user's filesystem)
                //    - wpath: write files (user's filesystem)
                //    - cpath: create files (PUT, MKCOL)
                //    - fattr: modify file attributes (chmod, utimes)
                //    - unix: Unix domain sockets (IPC to supervisor)
                //    - recvfd: receive file descriptors (if SCM_RIGHTS used later)
                //    - proc: fork/exec (not needed for worker, but harmless)
                //    - dns: not needed; omitted
                //    - inet: not needed; worker doesn't open network sockets
                let promises = c"stdio rpath wpath cpath fattr unix recvfd";
                if libc::pledge(promises.as_ptr(), std::ptr::null()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                // 5. unveil(2) - restrict filesystem visibility.
                //    The worker should only see its user's home directory.
                //    The runtime directory (for IPC sockets) is also needed.
                //    Paths are passed via environment variables by the supervisor.
                if let Some(home) = home_dir {
                    let home_c = CString::new(home.as_bytes())
                        .map_err(|_| std::io::Error::other("invalid home path"))?;
                    if libc::unveil(home_c.as_ptr(), c"rwc".as_ptr()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if let Some(runtime) = runtime_dir {
                    let runtime_c = CString::new(runtime.as_bytes())
                        .map_err(|_| std::io::Error::other("invalid runtime path"))?;
                    if libc::unveil(runtime_c.as_ptr(), c"rw".as_ptr()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                // Lock the unveil policy.
                if libc::unveil(std::ptr::null(), std::ptr::null()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }

                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .map_err(|e| Error::Platform(PlatformError::SpawnFailed(e)))?;
        Ok(child)
    }
}

/// OpenBSD-specific supervisor sandbox configuration.
///
/// The supervisor runs with elevated privileges (root) to spawn workers
/// under different uids. It should pledge/unveil to minimize its attack surface.
pub struct OpenBSDSupervisorSandbox;

impl OpenBSDSupervisorSandbox {
    /// Apply pledge/unveil for the supervisor process.
    ///
    /// Call this early in supervisor startup, after binding sockets but before
    /// entering the main loop.
    ///
    /// Promises for supervisor:
    /// - stdio: basic I/O
    /// - rpath: read config, WAL
    /// - wpath: write WAL, create worker sockets
    /// - cpath: create directories, sockets
    /// - fattr: chmod sockets
    /// - unix: accept Unix domain connections
    /// - proc: fork/exec workers
    /// - id: getpeereid (for peer credential verification)
    /// - recvfd: receive file descriptors (if SCM_RIGHTS used)
    pub fn apply(runtime_dir: &Path) -> Result<(), Error> {
        let promises = c"stdio rpath wpath cpath fattr unix proc id recvfd";
        // SAFETY: pledge is a system call that restricts the current process.
        // The string is a valid null-terminated C string.
        let rc = unsafe { libc::pledge(promises.as_ptr(), std::ptr::null()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }

        // Unveil allowed paths for supervisor.
        // - Runtime directory for worker sockets (rwc: read/write/create)
        // - WAL directory (rwc)
        // - Worker binary (x)
        // - Null terminates the unveil list.
        let runtime_c = CString::new(runtime_dir.as_os_str().as_bytes())
            .map_err(|_| Error::Platform(PlatformError::NotSupported("invalid runtime path")))?;
        let wal_dir = runtime_dir.join("wal");
        let wal_c = CString::new(wal_dir.as_os_str().as_bytes())
            .map_err(|_| Error::Platform(PlatformError::NotSupported("invalid wal path"))?);
        // Worker binary path - could be passed as parameter or use current exe
        let worker_bin = std::env::current_exe()
            .map_err(|_| Error::Platform(PlatformError::NotSupported("cannot get current exe")))?;
        let worker_bin_c = CString::new(worker_bin.as_os_str().as_bytes()).map_err(|_| {
            Error::Platform(PlatformError::NotSupported("invalid worker binary path"))?
        });

        // SAFETY: unveil restricts filesystem access. Paths are valid C strings.
        // Permissions: r=read, w=write, c=create, x=execute.
        let rc = unsafe { libc::unveil(runtime_c.as_ptr(), c"rwc".as_ptr()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }
        let rc = unsafe { libc::unveil(wal_c.as_ptr(), c"rwc".as_ptr()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }
        let rc = unsafe { libc::unveil(worker_bin_c.as_ptr(), c"x".as_ptr()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }
        // Lock the unveil policy.
        let rc = unsafe { libc::unveil(std::ptr::null(), std::ptr::null()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }

        Ok(())
    }
}

/// OpenBSD-specific worker sandbox configuration.
///
/// The worker runs under the target user's uid. It should pledge/unveil
/// to restrict its capabilities to only what's needed for WebDAV operations.
pub struct OpenBSDWorkerSandbox;

impl OpenBSDWorkerSandbox {
    /// Apply pledge/unveil for the worker process.
    ///
    /// Call this early in worker startup, after connecting to supervisor.
    ///
    /// The `home_dir` is the user's home directory (the root of their WebDAV tree).
    /// The `runtime_dir` is the supervisor's runtime directory (for IPC socket).
    pub fn apply(home_dir: &Path, runtime_dir: &Path) -> Result<(), Error> {
        let promises = c"stdio rpath wpath cpath fattr unix recvfd";
        let rc = unsafe { libc::pledge(promises.as_ptr(), std::ptr::null()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }

        // Convert paths to C strings.
        let home_c = CString::new(home_dir.as_os_str().as_bytes())
            .map_err(|_| Error::Platform(PlatformError::NotSupported("invalid home path")))?;
        let runtime_c = CString::new(runtime_dir.as_os_str().as_bytes())
            .map_err(|_| Error::Platform(PlatformError::NotSupported("invalid runtime path")))?;

        // Unveil home directory with read/write/create.
        let rc = unsafe { libc::unveil(home_c.as_ptr(), c"rwc".as_ptr()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }
        // Unveil runtime directory for IPC socket (read/write, no create).
        let rc = unsafe { libc::unveil(runtime_c.as_ptr(), c"rw".as_ptr()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }
        // Lock the unveil policy.
        let rc = unsafe { libc::unveil(std::ptr::null(), std::ptr::null()) };
        if rc != 0 {
            return Err(Error::Platform(PlatformError::Io(
                std::io::Error::last_os_error(),
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[cfg(target_os = "openbsd")]
    #[test]
    fn getpeereid_works_on_socketpair() {
        let (a, b) = UnixStream::pair().expect("socketpair");
        let creds_a = a.peer_credentials().expect("peer creds a");
        let creds_b = b.peer_credentials().expect("peer creds b");
        // Both ends are same process, so pid should match.
        assert_eq!(creds_a.pid, creds_b.pid);
        // uid should be current effective uid.
        assert!(creds_a.uid.0 > 0);
    }

    #[cfg(target_os = "openbsd")]
    #[test]
    fn pledge_unveil_supervisor_dry_run() {
        // This test only verifies the function signatures compile.
        // Actual pledge/unveil requires root and modifies process state.
        // Run manually on OpenBSD to verify.
        let _ = OpenBSDSupervisorSandbox::apply();
    }

    #[cfg(target_os = "openbsd")]
    #[test]
    fn pledge_unveil_worker_dry_run() {
        use tempfile::tempdir;
        let home = tempdir().unwrap();
        let runtime = tempdir().unwrap();
        let _ = OpenBSDWorkerSandbox::apply(home.path(), runtime.path());
    }
}
