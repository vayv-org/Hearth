# Hearth — engineering workspace

Hearth is a new Rust implementation of a WebDAV server, designed to be protocol-first and portable across operating systems, with an OpenBSD deployment/runtime adapter.

This repository starter contains project instructions, OpenCode agents and skills, and initial architecture notes. It is intentionally **not** a complete implementation.

## Current direction

- Rust implementation from a clean start.
- Protocol-first: WebDAV semantics should not depend on OpenBSD-specific APIs.
- OpenBSD is an important deployment target, not the definition of the protocol core.
- A privileged supervisor manages per-user workers.
- A worker runs with the corresponding user's OS identity and is scoped to that user's home.
- HTTP frontend and workers communicate over Unix-domain sockets.
- Worker lifecycle includes idle termination, but active operations must not be killed merely because an idle timer elapsed.
- WebDAV lock state must outlive an individual worker process.

See `docs/architecture/overview.md` and `docs/decisions/` for status and unresolved questions.

## OpenCode

Project-local configuration lives in `.opencode/`:

- `.opencode/agents/` — specialized subagents.
- `.opencode/skills/` — on-demand domain knowledge.
- `AGENTS.md` — repository-wide engineering instructions.

OpenCode discovers project agents and skills from these locations. See the official docs:
- https://opencode.ai/docs/agents/
- https://opencode.ai/docs/skills/

## First steps

1. Review every item marked **Proposed** or **Open** in `docs/`.
2. Confirm the threat model and process boundaries before implementing privilege changes.
3. Create the Rust workspace only after agreeing on the initial crate boundaries.
4. Start with protocol/domain types and conformance tests; do not begin with a large server framework scaffold.

## Important

The agent files are guardrails, not a substitute for human review. In particular, do not let an agent claim WebDAV or OpenBSD behavior without citing an RFC, man page, or test that supports the claim.
