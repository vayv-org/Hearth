---
name: protocol-testing
description: Use when creating WebDAV conformance, HTTP integration, negative, regression, interoperability, or cross-platform tests.
---

# Protocol and platform testing

## Test layers

1. Unit tests: parsers, path/resource model, state machines, status mapping.
2. Component tests: protocol handlers and storage abstractions.
3. Integration tests: real HTTP frontend, supervisor, IPC, worker, and filesystem.
4. Conformance tests: behavior derived from RFC requirements.
5. Platform tests: Linux and OpenBSD behavior, run on the actual OS.
6. Interoperability tests: exercise clients and servers where practical.

## Test design

- Map each protocol test to an RFC section or documented product decision.
- Include malformed input, unauthorized access, missing resources, conflicts, precondition failures, and boundary values.
- Test concurrent requests and worker lifecycle races.
- Test worker death during reads/writes and client disconnects.
- Use temporary directories and isolated test users; never modify real home directories or system accounts.
- Avoid flaky sleeps. Prefer explicit synchronization and controllable clocks for idle-timeout logic.
- Keep platform-specific expectations explicit.

## Reporting

Report exactly which test commands ran, on which OS, and their results. A Linux pass is not an OpenBSD pass. A happy-path test suite is not proof of RFC conformance.
