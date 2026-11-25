# Hearth architecture overview

**Status:** Draft baseline  
**Last updated:** 2026-11-13

## Product direction

Hearth is a WebDAV server implemented in Rust. Its primary engineering goal is correct, interoperable protocol behavior. OpenBSD is a first-class deployment target and provides useful process-isolation and privilege-separation facilities, but the protocol core must remain portable.

## Accepted direction

- The implementation starts from a clean Rust repository; the previous OCaml prototype is not the codebase to migrate.
- Protocol behavior is independent of OpenBSD-specific APIs.
- A supervisor manages per-user worker processes.
- A worker runs under the corresponding operating-system user's identity and operates within that user's authorized home/resources.
- Internal communication uses Unix-domain sockets.
- Worker idle termination is desired.
- Worker termination must not discard valid WebDAV lock state.
- HTTP transport and per-user WebDAV execution are separate responsibilities.

## Proposed component responsibilities

### HTTP frontend

- Owns client-facing HTTP connections and TLS termination.
- Parses HTTP and enforces transport-level limits.
- Authenticates requests and establishes a trusted principal.
- Routes requests to the correct worker through the supervisor.
- Streams request and response bodies with backpressure.
- Does not directly perform user filesystem operations.

### Supervisor

- Owns worker lifecycle and process creation.
- Maps authenticated principals to worker instances.
- Prevents duplicate workers for the same user during concurrent startup.
- Establishes and brokers IPC.
- Enforces worker identity and lifecycle policy.
- Tracks activity and active operations before idle termination.

### Per-user worker

- Runs with the user's OS identity.
- Handles user-scoped WebDAV semantics and resource operations.
- Performs filesystem operations subject to OS permissions and additional confinement.
- Does not trust client-supplied identity or arbitrary host paths.
- Communicates with the frontend/supervisor through a versioned IPC protocol.

### Lock service

- WebDAV lock state must outlive a worker process.
- A logical Lock Manager is required.
- Whether it is a separate process, supervisor subsystem, or shared service is **Open**.
- Persistence technology and crash consistency are **Open**.

## Proposed request path

1. Client sends an HTTP request.
2. Frontend parses and applies transport limits.
3. Authentication produces a trusted principal.
4. Frontend asks supervisor for that principal's worker.
5. Supervisor returns or starts the worker.
6. Request metadata and a streaming body channel are passed over IPC.
7. Worker performs protocol/domain and filesystem operations.
8. Response metadata/body are returned to the frontend.
9. Activity/operation accounting is updated.

This is a conceptual flow, not a finalized IPC contract.

## Important open questions

- Does each user have one worker shared by all sessions, or are there per-session workers? Current preference: one worker per user, but this needs an explicit ADR.
- What happens when multiple sessions for one user concurrently use the worker?
- Which component owns lock validation and persistence?
- How are large bodies streamed over IPC (streamed socket frames, descriptor passing, or another design)?
- Which socket type is supported consistently across target OSes?
- What is the worker crash/restart policy during non-idempotent operations?
- How are users provisioned and mapped to OS identities?
- How are symlinks, hard links, mount points, and special files exposed?
- Which WebDAV compliance classes/extensions are in scope?
- Which HTTP versions are supported initially?
- Which async runtime and HTTP stack should be selected?

## Platform boundary

Create a narrow platform layer for:
- process creation and credential setup;
- supplementary group handling;
- Unix-domain socket setup and peer credentials;
- filesystem confinement and descriptor-relative operations;
- OpenBSD pledge/unveil/chroot integration;
- shutdown and signal handling.

Do not leak platform-specific types into protocol/domain APIs.

## Non-goals for the initial design

- Microservices.
- A database-backed user directory unless requirements demand it.
- A custom HTTP implementation.
- Claiming full WebDAV compliance before a defined conformance target and tests exist.
