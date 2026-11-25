# Hearth repository instructions

## Project identity

Hearth is a Rust WebDAV server. It is protocol-first and intended to run on multiple Unix-like systems, with OpenBSD as a first-class deployment target.

## Non-negotiable engineering rules

1. **Standards before assumptions.** For WebDAV behavior, consult the relevant RFC and record the section. Do not invent protocol semantics.
2. **Portable core.** Keep WebDAV semantics, domain logic, and protocol types independent of OpenBSD-specific syscalls.
3. **Explicit platform boundary.** Put OS-specific process, credential, filesystem, and sandbox operations behind narrow interfaces/adapters.
4. **Least privilege.** Never run request-handling or user-file operations with more privilege than required. Treat the supervisor as a small privileged component.
5. **No path-string security.** Do not claim a path is safe merely because it was normalized or checked as a string. Consider symlinks, races, mount points, and TOCTOU.
6. **No implicit worker trust.** Validate IPC messages, bind worker identity to an authenticated principal, and verify peer credentials where supported.
7. **Lock state outlives workers.** WebDAV lock state must not exist solely in worker memory. Persistence and crash semantics require explicit design.
8. **Bound resource use.** Set and test limits for request bodies, XML depth/size, response size, concurrency, queues, and worker lifetime.
9. **Cancellation is a protocol concern.** Define what happens when a client disconnects, a request times out, or a worker exits mid-operation.
10. **Tests are part of the change.** Add unit, integration, regression, or conformance tests appropriate to every behavior change.

## Development workflow

Before editing:
- Read the relevant architecture docs and ADRs.
- Identify whether the change affects protocol semantics, security boundaries, IPC, persistence, or platform behavior.
- State assumptions and unresolved questions.

After editing:
- Run formatting and linting where available (`cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`).
- Run relevant tests (`cargo test`; platform-specific tests must be run on their target OS or clearly marked unverified).
- Review the diff for accidental scope expansion.
- Report commands actually run and their results. Never imply an unrun test passed.

## Rust conventions

- Prefer safe Rust. Any `unsafe` block requires a concise `// SAFETY:` explanation and a review of invariants.
- Avoid `unwrap()`/`expect()` in production request paths. Tests and invariant-proven initialization are exceptions when justified.
- Use domain-specific newtypes instead of passing ambiguous strings and integers across trust boundaries.
- Keep errors typed internally; map them to protocol/HTTP responses at explicit boundaries.
- Do not introduce async runtimes, HTTP frameworks, serialization libraries, or persistence engines without a short decision note explaining why.
- Do not create a crate for every module. Split crates only where there is a real dependency or trust boundary.

## Architecture status discipline

The docs distinguish:
- **Accepted**: explicitly agreed direction.
- **Proposed**: current recommendation, not yet binding.
- **Open**: requires a decision.
- **Superseded**: no longer current.

Agents must not silently promote Proposed/Open items to Accepted. If implementation requires a decision, present options and trade-offs first.

## Agent behavior

- Prefer small, reviewable changes.
- Do not rewrite unrelated code.
- Do not add dependencies without explaining maintenance, portability, and security implications.
- Do not run destructive commands, change system configuration, or alter real user accounts.
- Do not claim OpenBSD compatibility based only on Linux builds.
- Do not claim standards compliance based only on happy-path tests.
