# Worker lifecycle

**Status:** Proposed

## Desired behavior

The supervisor starts a worker on demand for an authenticated user. The worker runs under that user's OS identity and has access only to the resources intended for that user. An idle worker may be stopped after a configured period.

## Candidate states

- `Starting`
- `Ready`
- `Busy`
- `Idle`
- `Stopping`
- `Exited`
- `Failed`

## Required invariants

- Concurrent requests must not create duplicate workers for the same user unless explicitly designed.
- Worker identity must be derived from trusted server-side account mapping.
- An idle timeout must not terminate a worker with active operations.
- Shutdown must have a grace period and a defined forced-termination policy.
- A worker crash must not silently convert an in-progress non-idempotent operation into success.
- Lock state must survive worker termination where the protocol requires it.
- Supervisor restart behavior must be defined.

## Open questions

- One worker per user or one per session?
- What counts as activity: request arrival, active operation, bytes transferred, or IPC traffic?
- Are long-lived subscriptions/locks considered activity?
- What is the idle timeout and maximum worker lifetime?
- What happens to in-flight operations during graceful shutdown?
- How are orphan workers detected after supervisor restart?
