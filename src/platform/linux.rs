//! Linux platform adapter.
//!
//! Only compiled on Linux. Implements `SocketPeer` via `SO_PEERCRED` and
//! `ProcessSpawner` via `fork`/`exec` with credential transitions.
//!
//! References:
//! - getsockopt(2) SO_PEERCRED: https://man7.org/linux/man-pages/man7/unix.7.html
//! - fork(2): https://man7.org/linux-2.man-pages/man2/fork.2.html
//! - setuid(2): https://man7.org/linux-2.man-pages/man2/setuid.2.html
//! - setgid(2): https://man7.org/linux-2.man-pages/man2/setgid.2.html
//! - initgroups(3): https://man7.org/linux-2.man-pages/man3/initgroups.3.html
//! - execve(2): https://man7.org/linux-2.man-pages/man2/execve.2.html

use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::{PeerCredentials, PeerGid, PeerPid, PeerUid, ProcessSpawner, SocketPeer};
use crate::error::{Error, PlatformError};

impl SocketPeer for UnixStream {
    fn peer_credentials(&self) -> Result<PeerCredentials, Error> {
        let fd = self.as_raw_fd();
        let mut cred: libc::ucred = unsafe {
            // SAFETY: `libc::ucred` is a plain-old-data struct of integers;
            // an all-zero bit pattern is valid, so zero-initializing it is
            // sound.
            std::mem::zeroed()
        };
        let mut len: libc::socklen_t = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut libc::ucred as *mut libc::c_void,
                &mut len,
            )
        };
        // SAFETY: `libc::getsockopt` is a C FFI call. `fd` is a live socket
        // descriptor from `UnixStream::as_raw_fd`. `&mut cred` points to a
        // valid, aligned `libc::ucred` on the stack whose layout matches the
        // Linux kernel's `struct ucred` (pid, uid, gid); `&mut len` initially
        // holds its size. Both pointers remain valid for the call, and the
        // kernel may shrink `len` on success.
        if rc != 0 {
            return Err(Error::Platform(PlatformError::CredentialsUnavailable(
                std::io::Error::last_os_error(),
            )));
        }
        Ok(PeerCredentials {
            uid: PeerUid(cred.uid as u32),
            pid: PeerPid(cred.pid as u32),
            gid: PeerGid(cred.gid as u32),
        })
    }
}

/// Linux process spawner with credential transitions and sandboxing.
///
/// Spawns a worker process under the target OS identity:
/// 1. fork()
/// 2. In child: setgroups → setgid → setuid
/// 3. In child: apply seccomp + landlock sandbox
/// 4. In child: execve the worker binary
/// 5. Parent receives Child handle with pipes for stdin/stdout/stderr
pub struct LinuxProcessSpawner {
    /// Home directory for the worker (WebDAV root)
    pub worker_home: std::path::PathBuf,
    /// Runtime directory for supervisor socket, WAL, etc.
    pub runtime_dir: std::path::PathBuf,
}

impl LinuxProcessSpawner {
    /// Create a new spawner with sandbox paths.
    pub fn new(worker_home: std::path::PathBuf, runtime_dir: std::path::PathBuf) -> Self {
        Self {
            worker_home,
            runtime_dir,
        }
    }
}

impl ProcessSpawner for LinuxProcessSpawner {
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
            .stderr(Stdio::inherit()); // Inherit stderr; parent environment is inherited by default.
        for (k, v) in env {
            cmd.env(k, v);
        }

        // Copy values for the 'static closure.
        let supplementary_gids_owned: Vec<libc::gid_t> = supplementary_gids
            .iter()
            .map(|g| g.0 as libc::gid_t)
            .collect();
        let uid_val = uid.0;
        let gid_val = gid.0;
        let worker_home = self.worker_home.clone();
        let runtime_dir = self.runtime_dir.clone();

        // SAFETY: We use the unsafe `pre_exec` hook to perform credential
        // transitions and sandboxing in the child process after fork but before exec.
        // This is the standard pattern for privilege separation on Unix.
        #[cfg(target_os = "linux")]
        unsafe {
            cmd.pre_exec(move || {
                let gid_val = gid_val as libc::gid_t;
                let uid_val = uid_val as libc::uid_t;

                // 1. Set supplementary groups.
                //    initgroups() must be called before setresgid/setresuid while
                //    we still have root privileges. It looks up the user's group
                //    membership from /etc/group. When supplementary_gids is empty
                //    we still set the primary gid as the only supplementary group.
                let mut groups: Vec<libc::gid_t> = vec![gid_val];
                groups.extend(supplementary_gids_owned.iter().copied());
                if libc::setgroups(groups.len(), groups.as_ptr()) != 0 {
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

                // 4. Apply sandbox (seccomp + landlock) after privilege drop.
                //    Must happen after UID/GID drop so landlock rules apply to
                //    the worker process.
                crate::platform::linux_sandbox::LinuxWorkerSandbox::apply(
                    &worker_home,
                    &runtime_dir,
                )
                .map_err(std::io::Error::other)?;

                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .map_err(|e| Error::Platform(PlatformError::SpawnFailed(e)))?;
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[cfg(target_os = "linux")]
    #[test]
    fn so_peercred_works_on_socketpair() {
        let (a, b) = UnixStream::pair().expect("socketpair");
        let creds_a = a.peer_credentials().expect("peer creds a");
        let creds_b = b.peer_credentials().expect("peer creds b");
        // Both ends are same process, so pid should match.
        assert_eq!(creds_a.pid, creds_b.pid);
        assert_eq!(creds_a.uid, creds_b.uid);
        assert_eq!(creds_a.gid, creds_b.gid);
        // uid should be current effective uid.
        assert!(creds_a.uid.0 > 0);
    }
}
