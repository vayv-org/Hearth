# ADR-0002: Use Unix-domain sockets for local IPC

- **Status:** Accepted
- **Date:** 2026-11-13
- **Decision owners:** Project owner

## Context

The HTTP frontend, supervisor, and per-user workers are local processes. Their internal communication should not require network exposure.

## Decision

Use Unix-domain sockets as the transport for internal IPC.

This decision does not yet choose:
- `SOCK_STREAM` versus `SOCK_SEQPACKET`;
- message framing;
- streaming payload strategy;
- descriptor passing;
- socket topology or ownership;
- authentication/peer-credential protocol.

Those details require a separate IPC design proposal and tests.

## Consequences

### Positive
- No TCP listener is needed for local process communication.
- Filesystem socket permissions and peer credential facilities can contribute to access control.
- The transport is suitable for local process boundaries.

### Trade-offs
- Stream sockets require explicit message framing.
- Portability and feature differences must be checked across Linux and OpenBSD.
- Large body streaming and backpressure need deliberate design.
