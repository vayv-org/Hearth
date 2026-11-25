---
name: filesystem-security
description: Use when resolving WebDAV resources or implementing file operations, user-home isolation, symlink handling, permissions, and path safety.
---

# Filesystem security

Treat every client-controlled path, destination, property value, and filesystem entry as untrusted.

## Threats to consider

- `..` traversal and alternate path representations.
- Symlink escape and symlink replacement races.
- TOCTOU between validation and open/rename/unlink.
- Hard links and mount-point boundaries.
- Case sensitivity and Unicode normalization differences.
- Permission and ownership changes during requests.
- COPY/MOVE across users or outside the authorized root.
- Special files, devices, FIFOs, sockets, and unexpected file types.
- Resource exhaustion from recursive collection operations.

## Rules

- String normalization is not a filesystem security boundary.
- Prefer descriptor-relative operations and OS primitives that bind resolution to an already-open directory, where supported.
- Define a portable semantic contract, then implement and test platform-specific enforcement.
- Never follow a symlink outside the authorized resource root.
- Decide explicitly whether symlinks are exposed as resources, rejected, or treated specially.
- Do not expose raw host paths or sensitive OS errors in client responses.
- Test adversarial races where feasible; document residual risks where not.

## Required tests

Include traversal, encoded path variants, symlink escape, symlink swap, permission denial, special-file handling, and COPY/MOVE boundary tests.
