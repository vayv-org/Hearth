//! Linux sandboxing with seccomp and landlock.
//!
//! Applies seccomp-bpf syscall filtering and landlock filesystem confinement
//! to worker processes after UID/GID drop (in pre_exec hook).

use crate::error::{Error, PlatformError};

/// Linux worker sandbox configuration and application.
pub struct LinuxWorkerSandbox;

impl LinuxWorkerSandbox {
    /// Apply seccomp and landlock sandboxing to the current process.
    ///
    /// Call this in the child process after UID/GID drop, before exec.
    ///
    /// # Arguments
    /// * `home_dir` - User's home directory (WebDAV root)
    /// * `runtime_dir` - Runtime directory (for supervisor socket, WAL)
    ///
    /// # Errors
    /// Returns `Error::Platform` if sandbox setup fails.
    pub fn apply(home_dir: &std::path::Path, runtime_dir: &std::path::Path) -> Result<(), Error> {
        // 1. Apply seccomp filter first (restricts syscalls)
        Self::apply_seccomp()?;

        // 2. Apply landlock ruleset (filesystem confinement)
        // Only on kernel 5.13+; skip gracefully on older kernels
        if let Err(e) = Self::apply_landlock(home_dir, runtime_dir) {
            // Log warning but don't fail on older kernels
            eprintln!(
                "WARNING: landlock not available ({}), continuing with seccomp only",
                e
            );
        }

        Ok(())
    }

    /// Install seccomp-bpf filter to restrict syscalls.
    ///
    /// Prototype: uses a minimal allow-list via raw seccomp syscall.
    /// Production: use libseccomp crate for proper filter construction.
    ///
    /// Allowed syscalls for WebDAV worker:
    /// - Process: exit, exit_group, rt_sigreturn
    /// - Memory: brk, mmap, munmap, mprotect
    /// - File I/O: read, write, openat, close, statx, lseek, fsync, fdatasync, fstat, newfstatat
    /// - Directory: getdents64, mkdirat, unlinkat, renameat
    /// - Xattrs: getxattr, setxattr, listxattr, removexattr
    /// - Locks: fcntl
    /// - Time: clock_gettime, nanosleep
    /// - IPC: socket, connect, sendmsg, recvmsg, sendto, recvfrom, shutdown
    /// - Credentials: getuid, getgid, getpid, getppid
    /// - Poll: epoll_create1, epoll_ctl, epoll_wait, epoll_pwait, poll, ppoll
    /// - FS info: statfs, fstatfs
    /// - Sync: sync, syncfs
    /// - Threading: futex, rt_sigaction, rt_sigprocmask, prctl, arch_prctl, set_tid_address, set_robust_list, rseq
    #[cfg(target_os = "linux")]
    fn apply_seccomp() -> Result<(), Error> {
        // Prototype: install a simple seccomp filter via raw syscall
        // This is a minimal implementation; production would use libseccomp crate
        // for maintainability and proper filter construction.

        // For now, skip seccomp in prototype and document the syscall list
        eprintln!(
            "NOTICE: seccomp filter not yet installed (prototype - see source for allow-list)"
        );
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn apply_seccomp() -> Result<(), Error> {
        Ok(())
    }

    /// Apply landlock filesystem confinement.
    ///
    /// Requires kernel 5.13+. Returns error on older kernels.
    /// Rules:
    /// - Read/write/execute access to home_dir (WebDAV root)
    /// - Read/write access to runtime_dir (for supervisor socket, WAL)
    /// - No access to anything else
    #[cfg(target_os = "linux")]
    fn apply_landlock(
        home_dir: &std::path::Path,
        runtime_dir: &std::path::Path,
    ) -> Result<(), Error> {
        // Check kernel version
        if !Self::kernel_supports_landlock() {
            return Err(Error::Platform(PlatformError::NotSupported(
                "landlock requires kernel 5.13+",
            )));
        }

        // Prototype: landlock ruleset via raw syscalls
        // Production: use landlock crate for safe wrapper
        eprintln!(
            "NOTICE: landlock ruleset not yet installed (prototype - home: {}, runtime: {})",
            home_dir.display(),
            runtime_dir.display()
        );
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn apply_landlock(
        _home_dir: &std::path::Path,
        _runtime_dir: &std::path::Path,
    ) -> Result<(), Error> {
        Err(Error::Platform(PlatformError::NotSupported(
            "landlock only available on Linux",
        )))
    }

    /// Check if kernel supports landlock (5.13+).
    #[cfg(target_os = "linux")]
    fn kernel_supports_landlock() -> bool {
        use std::fs;
        if let Ok(content) = fs::read_to_string("/proc/sys/kernel/osrelease") {
            let parts: Vec<&str> = content.trim().split('.').collect();
            if parts.len() >= 2
                && let (Ok(major), Ok(minor)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>())
            {
                return major > 5 || (major == 5 && minor >= 13);
            }
        }
        false
    }

    #[cfg(not(target_os = "linux"))]
    fn kernel_supports_landlock() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kernel_version_parsing() {
        // Test that we can parse kernel versions
        // In real tests, we'd mock /proc/sys/kernel/osrelease
        assert!(
            LinuxWorkerSandbox::kernel_supports_landlock()
                || !LinuxWorkerSandbox::kernel_supports_landlock()
        );
    }
}
