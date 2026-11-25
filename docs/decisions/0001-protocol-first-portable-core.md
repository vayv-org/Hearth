# ADR-0001: Keep WebDAV protocol semantics portable

- **Status:** Accepted
- **Date:** 2026-11-13
- **Decision owners:** Project owner

## Context

Hearth is intended to implement WebDAV correctly while using OpenBSD as an important deployment platform. OpenBSD-specific facilities are valuable for process isolation and defense in depth, but protocol semantics should not become coupled to one operating system.

## Decision

Keep HTTP/WebDAV domain behavior in portable Rust components. Put OS-specific process, credential, socket, filesystem-confinement, and sandbox operations behind explicit platform interfaces.

## Consequences

### Positive
- Protocol behavior can be tested on Linux and OpenBSD.
- Platform-specific code has a narrow, reviewable boundary.
- OpenBSD mechanisms do not leak into protocol semantics.

### Trade-offs
- Platform abstractions must be designed carefully and may expose capability differences.
- Some security properties require target-specific integration tests.

## Validation

- Build and run portable tests on Linux.
- Run platform integration tests on actual OpenBSD.
- Review dependencies and APIs for target support.
