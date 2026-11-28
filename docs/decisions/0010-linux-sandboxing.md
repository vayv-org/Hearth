# ADR-0010: Linux Sandboxing (seccomp/landlock)

- **Status:** Proposed
- **Date:** 2026-11-26
- **Decision owners:** Project owner
- **Related:** ADR-0001, ADR-0003, ADR-0007; OpenBSD pledge/unveil (implemented)

## Context

OpenBSD workers are sandboxed with `pledge(2)` and `unveil(2)` (ADR-0004, implemented). Linux workers currently run with no sandbox — they inherit the supervisor's privileges (minus UID/GID drop). This violates AGENTS.md rule 4 (least privilege) and the threat model (worker privilege escalation).

We need Linux sandboxing equivalent to OpenBSD's pledge/unveil:
- **System call filtering**: Restrict syscalls to minimum needed
- **Filesystem confinement**: Restrict visibility to user's home + runtime dir

## Decision Drivers

- **Parity with OpenBSD**: Same security posture on both platforms
- **Least privilege**: Worker should only access its user's resources
- **Defense in depth**: Sandbox complements (not replaces) UID separation
- **Portability**: Must work on mainstream Linux kernels (≥ 5.13 for landlock)
- **Maintainability**: Simple policy, easy to audit

## Options Considered

### Option A: seccomp-bpf (System Call Filtering) + landlock (Filesystem) (SELECTED)

- **seccomp**: Filter syscalls via BPF program (kernel ≥ 3.5, stable)
- **landlock**: Filesystem access control (kernel ≥ 5.13, stable)

**Benefits:**
- Native Linux kernel features, no dependencies
- Fine-grained control (per-syscall, per-filesystem-path)
- Composable: seccomp for syscalls, landlock for paths
- Well-documented, used by systemd, Chrome, Firefox, containers

**Costs:**
- landlock requires kernel ≥ 5.13 (RHEL 9, Debian 12, Ubuntu 22.04+)
- seccomp BPF programs are verbose (use `libseccomp` or hand-written)
- landlock ruleset inheritance: child inherits parent's rules (good for workers)

### Option B: seccomp Only (No Filesystem Confinement)

Filter syscalls but rely on UID/GID + chroot for filesystem isolation.

**Costs:**
- No path-based confinement (worker could access `/etc` if DAC allows)
- chroot requires root and is fragile (can escape via `/proc`, fd passing)
- Not equivalent to OpenBSD unveil

### Option C: Namespaces (user, mount, network)

Use `unshare(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWNET)` for full isolation.

**Costs:**
- Requires root or user namespace support (kernel config)
- Complex setup (uid/gid mapping, mount propagation)
- Overkill for per-user worker (UID separation already exists)

### Option D: gVisor / Kata Containers

Full virtualization/containerization.

**Costs:**
- Heavy dependency
- High overhead
- Not suitable for per-request worker model

## Decision

**Option A: seccomp-bpf + landlock**

### Seccomp Policy (Worker)

Allow only syscalls needed for WebDAV worker operation:

| Category | Syscalls | Rationale |
|----------|----------|-----------|
| **Process** | `exit`, `exit_group`, `rt_sigreturn` | Basic lifecycle |
| **Memory** | `brk`, `mmap`, `munmap`, `mprotect`, `mremap` | Allocator |
| **File I/O** | `openat`, `close`, `read`, `write`, `pread64`, `pwrite64`, `lseek`, `statx`, `fstat`, `fsync`, `fdatasync`, `fcntl`, `ioctl` (limited), `dup`, `dup2`, `dup3` | File operations |
| **Directory** | `getdents64`, `mkdirat`, `unlinkat`, `renameat`, `fchmodat`, `fchownat`, `utimensat`, `linkat`, `symlinkat`, `readlinkat` | Directory ops |
| **Filesystem** | `statfs`, `fstatfs` | PROPFIND metadata |
| **IPC** | `socket`, `connect`, `sendmsg`, `recvmsg`, `sendto`, `recvfrom`, `shutdown`, `socketpair`, `accept`, `bind`, `listen`, `getsockname`, `getpeername` | Unix socket to supervisor |
| **Time** | `clock_gettime`, `nanosleep` | Timeouts, timestamps |
| **Signal** | `rt_sigaction`, `rt_sigprocmask` | Signal handling |
| **Thread** | `futex`, `set_tid_address`, `clone` (if threaded allocator) | Stdlib |

**Explicitly denied**: `execve`, `fork`, `clone` (no child processes), `ptrace`, `mount`, `umount`, `pivot_root`, `chroot`, `setuid`, `setgid`, `setresuid`, `setresgid`, `capset`, `keyctl`, `bpf`, `perf_event_open`, `io_uring_*`, `process_vm_readv`, `process_vm_writev`, `kcmp`, `kcmp`, `reboot`, `kexec_load`, `init_module`, `delete_module`.

### Landlock Policy (Worker)

Ruleset applied in worker after UID/GID drop:

| Path | Access | Rationale |
|------|--------|-----------|
| User home (`/home/<uid>`) | `READ_FILE`, `WRITE_FILE`, `CREATE_FILE`, `REMOVE_FILE`, `MAKE_DIR`, `REMOVE_DIR`, `MAKE_SYM`, `MAKE_BLK`, `MAKE_CHR`, `MAKE_FIFO`, `MAKE_SOCK` | User's WebDAV tree |
| Runtime dir (`/run/hearth`) | `READ_FILE`, `WRITE_FILE` | Supervisor socket, lock service |
| `/dev/null`, `/dev/zero`, `/dev/urandom` | `READ_FILE`, `WRITE_FILE` | Stdlib needs |
| `/etc/passwd`, `/etc/group` | `READ_FILE` | `getpwuid`, `getgrgid` (if needed) |

**Default**: No access to any other path.

### Implementation

#### Platform Module Extension

```rust
// src/platform/linux_sandbox.rs
pub struct LinuxWorkerSandbox;

impl LinuxWorkerSandbox {
    pub fn apply(home_dir: &Path, runtime_dir: &Path) -> Result<(), Error> {
        // 1. Install seccomp filter (libseccomp or raw BPF)
        // 2. Create landlock ruleset
        // 3. Add rules for home_dir, runtime_dir, dev files
        // 4. Restrict self (landlock_restrict_self)
    }
}
```

**Integration in `ProcessSpawner::spawn_worker`** (in `pre_exec` hook, after UID/GID drop):
```rust
// After setresuid/setresgid:
LinuxWorkerSandbox::apply(&home_dir, &runtime_dir)?;
```

#### Kernel Version Handling

- **landlock**: Check kernel version at runtime (`uname -r` or `/proc/sys/kernel/osrelease`)
  - If < 5.13: Log warning, skip landlock (rely on seccomp + DAC)
  - If ≥ 5.13: Apply landlock ruleset
- **seccomp**: Available on all supported kernels

#### Testing

- Unit test: seccomp filter allows permitted syscalls, denies forbidden
- Unit test: landlock allows home dir access, denies `/etc/shadow`
- Integration test: Worker PUT/GET/DELETE within home dir succeeds
- Integration test: Worker `open("/etc/shadow")` fails with EACCES
- Integration test: Worker `execve("/bin/sh")` fails with EPERM
- Test matrix: Kernel 5.10 (no landlock), 5.15, 6.x

### OpenBSD Parity

| Feature | OpenBSD | Linux |
|---------|---------|-------|
| Syscall filtering | `pledge` | `seccomp` |
| Filesystem confinement | `unveil` | `landlock` |
| Network restriction | `pledge` (no inet) | `seccomp` (no socket AF_INET) |
| Process creation | `pledge` (no proc) | `seccomp` (no fork/clone) |
| Runtime dir access | `unveil` | `landlock` rule |

### Validation

- [ ] Seccomp filter compiles and loads
- [ ] Landlock ruleset applies on kernel ≥ 5.13
- [ ] Worker can read/write home directory
- [ ] Worker cannot read `/etc/shadow`
- [ ] Worker cannot `execve`
- [ ] Worker cannot `fork`/`clone`
- [ ] Worker cannot `mount`/`chroot`
- [ ] Graceful degradation on older kernels (log warning, continue)
- [ ] CI tests on kernel 5.10, 5.15, 6.x

---

## Consequences

### Positive
- Equivalent security posture to OpenBSD
- Least privilege enforced at kernel level
- Defense in depth beyond UID separation

### Negative
- landlock requires kernel ≥ 5.13 (older distros unsupported)
- seccomp BPF maintenance (syscall list must stay current)
- Slight complexity in `pre_exec` hook

### Risks
- Missing syscall breaks worker (mitigation: test thoroughly, log denied syscalls)
- landlock ruleset inheritance: if supervisor has rules, worker inherits (ensure supervisor has none)
- Path resolution: landlock uses kernel path resolution (matches `openat` semantics)

---

## Follow-up

- [ ] Add `libseccomp` dependency or hand-written BPF
- [ ] Implement `LinuxWorkerSandbox::apply()` in `src/platform/linux_sandbox.rs`
- [ ] Integrate into `LinuxProcessSpawner::spawn_worker` pre_exec
- [ ] Add kernel version detection for landlock
- [ ] Add integration tests (requires kernel ≥ 5.13)
- [ ] Document syscall allowlist rationale
- [ ] Consider `libseccomp` vs raw BPF trade-off (dependency vs maintenance)