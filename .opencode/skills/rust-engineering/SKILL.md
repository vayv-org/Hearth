---
name: rust-engineering
description: Apply Hearth's Rust conventions for API design, error handling, ownership, async boundaries, testing, and safe systems programming.
---

# Rust engineering for Hearth

Read the root `AGENTS.md` first.

## Principles

- Prefer safe Rust. `unsafe` is exceptional and must have a documented safety invariant.
- Use ownership and borrowing to make lifetimes explicit; do not clone reflexively to silence borrow-checker errors.
- Use enums for closed state machines and typed errors.
- Use newtypes for identities and security-sensitive values; avoid passing raw strings across trust boundaries.
- Keep fallible operations explicit with `Result`; do not panic on untrusted input.
- Avoid premature async. Introduce async where I/O concurrency or backpressure requires it.
- Keep public APIs small and make invalid states difficult to represent where practical.

## Dependencies

Before adding a dependency, explain:
- Why the standard library or existing dependencies are insufficient.
- Maintenance and security posture.
- MSRV and target support, including OpenBSD.
- Feature flags and transitive dependency cost.

Do not choose an HTTP framework or async runtime by habit. Record the decision when it shapes architecture.

## Errors

Keep error domains separate:
- Protocol errors (client-visible WebDAV/HTTP semantics).
- Domain errors (resource and lock rules).
- OS errors (filesystem/process/socket operations).
- Internal errors (invariant violations and unexpected failures).

Map errors at explicit boundaries. Avoid leaking sensitive filesystem details to clients.

## Validation

Use tests for public behavior. Run `cargo fmt --check`, `cargo test`, and applicable Clippy checks when a Cargo workspace exists. Report unrun checks honestly.
