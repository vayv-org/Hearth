# Hearth threat model

**Status:** Initial draft — not yet reviewed or accepted.

## Assets

- User file contents and metadata.
- User identity and authorization context.
- WebDAV lock tokens and lock state.
- Supervisor authority to create processes and assign credentials.
- IPC integrity and availability.
- Server availability and resource capacity.

## Trust boundaries

1. Internet/client ↔ HTTP frontend.
2. HTTP frontend ↔ supervisor.
3. Supervisor ↔ per-user worker.
4. Worker ↔ user filesystem.
5. Worker/frontend ↔ lock-state service/storage.
6. Portable application core ↔ OS-specific platform adapter.

## Threat actors

- Unauthenticated remote client.
- Authenticated malicious user.
- Compromised or buggy worker.
- Local unprivileged process able to reach a socket.
- Malicious or malformed filesystem contents.
- Resource-exhaustion attacker.

## Initial threat scenarios

| Scenario | Security objective |
|---|---|
| Path traversal or symlink escape | Never access resources outside authorized scope |
| Forged user identity in IPC | Bind worker selection to authenticated principal |
| Malformed/oversized IPC frame | Bound memory and reject invalid messages |
| Worker privilege escalation | Minimize worker authority and inherited capabilities |
| Duplicate worker startup race | Maintain one coherent lifecycle per user |
| Worker killed during write | Define partial-write and recovery semantics |
| Lock state lost on worker exit | Preserve valid locks according to protocol policy |
| XML/body resource exhaustion | Enforce bounded parsing and streaming |
| Slow client or stalled worker | Apply deadlines, backpressure, and cancellation |
| Socket impersonation/access | Verify peer identity and restrict socket permissions |

## Required design questions

- Which process is privileged, and for which exact operations?
- Can the HTTP frontend run unprivileged?
- Does the supervisor accept only structured, authenticated commands?
- How is the worker's OS identity verified after spawn?
- Which file descriptors and environment variables are inherited?
- What is the containment model on Linux during development and OpenBSD in deployment?
- How are lock tokens protected and persisted?
- What are the recovery semantics for interrupted COPY, MOVE, PUT, and DELETE?

## OpenBSD mechanisms

`pledge`, `unveil`, and `chroot` are candidate defense-in-depth mechanisms. Their use, ordering, promises, paths, and failure behavior must be verified against the target OpenBSD release's manual pages and integration tests. They are not substitutes for application authorization or correct filesystem resolution.

## Review status

This document is a starting inventory, not a completed security assessment. The security reviewer should update it as architecture decisions become concrete.
