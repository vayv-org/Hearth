---
name: openbsd-platform
description: Use when implementing or reviewing OpenBSD process management, privilege separation, pledge, unveil, chroot, credentials, sockets, or filesystem behavior.
---

# OpenBSD platform engineering

Use the official OpenBSD manual pages as the source of truth:
- https://man.openbsd.org/pledge.2
- https://man.openbsd.org/unveil.2
- https://man.openbsd.org/chroot.2
- https://man.openbsd.org/getpeereid.2
- https://man.openbsd.org/daemon.3
- https://man.openbsd.org/fork.2
- https://man.openbsd.org/setuid.2
- https://man.openbsd.org/setgid.2

Verify exact availability, semantics, ordering constraints, and failure behavior on the target OpenBSD release.

## Architecture boundary

OpenBSD-specific code belongs behind platform interfaces. The protocol core must not depend on `pledge`, `unveil`, `chroot`, or OpenBSD-only types.

## Privilege separation checklist

For every process, document:
- real/effective/saved UID and GID;
- supplementary groups;
- inherited file descriptors;
- working directory and root directory;
- environment variables;
- filesystem paths visible/readable/writable;
- allowed system calls or pledge promises;
- IPC endpoints and peer verification;
- startup and shutdown behavior.

## Rules

- Do not assume `chroot` alone is a complete sandbox.
- Do not call `pledge`/`unveil` without first defining required operations and testing the resulting restrictions.
- Do not claim a worker runs as a user merely because its home path is set.
- Check process credential transitions and supplementary groups.
- Keep Linux and OpenBSD implementations separately tested.
