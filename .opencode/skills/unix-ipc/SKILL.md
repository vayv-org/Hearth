---
name: unix-ipc
description: Use when designing or implementing Unix-domain socket IPC between Hearth's HTTP frontend, supervisor, workers, or lock service.
---

# Unix-domain socket IPC

The agreed direction is Unix-domain sockets for local internal communication. The wire protocol is not yet finalized.

## Design questions to resolve

- SOCK_STREAM versus SOCK_SEQPACKET availability and portability.
- Message framing and maximum frame size.
- Version negotiation and capability discovery.
- Request IDs and correlation.
- Authentication and peer credential checks.
- Per-message authorization and principal binding.
- Streaming payload transfer (including large PUT/GET bodies).
- Backpressure and bounded queues.
- Deadlines, cancellation, and disconnect semantics.
- Worker crash and supervisor restart behavior.
- Idempotency and retry policy.
- Descriptor passing, if needed, and its security implications.

## Required invariants

- A client cannot choose an arbitrary worker identity.
- The supervisor binds each worker to a specific OS identity and principal.
- A worker must not trust a user ID supplied in an untrusted request field.
- All lengths and enum tags are validated before allocation or dispatch.
- Every request has a defined terminal outcome.
- IPC protocol version mismatches fail closed.
- Do not retry non-idempotent operations blindly after an ambiguous failure.

## Workflow

Write a short protocol proposal and tests before implementing the IPC transport. Keep message schema independent of a particular socket API.
