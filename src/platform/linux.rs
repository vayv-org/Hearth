//! Linux platform adapter.
//!
//! Only compiled on Linux. OpenBSD implementations (`pledge`/`unveil`/`chroot`,
//! `getpeereid`) are future adapter points behind the same traits in
//! [`crate::platform`].

use std::ffi::OsStr;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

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

/// Linux process spawner.
///
/// Skeleton: credential-based worker spawning is not yet implemented. The
/// trait exists so the supervisor can depend on a stable boundary; the body
/// returns `NotSupported` until the supervisor slice lands.
pub struct LinuxProcessSpawner;

impl ProcessSpawner for LinuxProcessSpawner {
    fn spawn_worker(
        &self,
        _uid: PeerUid,
        _gid: PeerGid,
        _supplementary_gids: &[PeerGid],
        _executable: &Path,
        _args: &[&OsStr],
    ) -> Result<std::process::Child, Error> {
        Err(Error::Platform(PlatformError::NotSupported(
            "credential-based worker spawning is not yet implemented",
        )))
    }
}
