# IPC design workspace

**Status:** Open — no wire protocol selected.

## Agreed

- Local internal transport uses Unix-domain sockets.
- The supervisor owns worker lifecycle.
- The frontend must not select a worker based on an untrusted user ID.
- Large request/response bodies must be streamed or transferred without unbounded buffering.
- IPC is a security boundary and requires validation and peer authentication.

## Questions to answer

### Topology
- Does frontend connect to supervisor, which brokers to workers?
- Does frontend connect directly to worker sockets after supervisor authorization?
- Is there one socket per worker or a multiplexed supervisor socket?

### Socket type
- `SOCK_STREAM`: broad support, requires framing.
- `SOCK_SEQPACKET`: preserves message boundaries where supported; portability must be verified.

### Message envelope
Candidate fields:
- protocol version;
- message kind;
- request/correlation ID;
- bounded payload length;
- principal/worker context (must be supervisor-authenticated, not client asserted);
- deadline or timeout budget.

### Streaming
Evaluate:
- chunked frames with flow control;
- temporary-file handoff;
- descriptor passing where available and justified.

### Failure semantics
Define:
- peer disconnect;
- malformed frame;
- worker crash;
- frontend cancellation;
- timeout;
- partial write;
- retry safety;
- graceful shutdown.

## Required deliverable

Before implementation, produce:
1. A versioned message schema.
2. State diagrams for request and worker lifecycle.
3. Limits and backpressure policy.
4. Peer-authentication model.
5. Error/cancellation table.
6. Unit and integration test plan.
