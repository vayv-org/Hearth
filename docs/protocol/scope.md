# WebDAV protocol scope

**Status:** Open — define before claiming conformance.

## Standards baseline

- WebDAV: RFC 4918 — https://www.rfc-editor.org/rfc/rfc4918
- HTTP semantics: RFC 9110 — https://www.rfc-editor.org/rfc/rfc9110
- HTTP/1.1 messaging: RFC 9112 — https://www.rfc-editor.org/rfc/rfc9112

## Candidate method inventory

- OPTIONS
- GET
- HEAD
- PUT
- DELETE
- MKCOL
- COPY
- MOVE
- PROPFIND
- PROPPATCH
- LOCK
- UNLOCK

This list is not a claim that every method or extension is already supported.

## Decisions required

- Target WebDAV compliance class(es).
- Supported HTTP version(s).
- Supported properties and live/dead property behavior.
- Depth handling and whether `Depth: infinity` is supported.
- Locking scope and persistence model.
- Supported extensions (if any).
- Maximum request/XML sizes and resource limits.
- Interoperability clients and conformance suite.

## Implementation policy

For each method, maintain a matrix with:
- RFC requirement/section;
- supported request forms;
- response status and headers;
- preconditions/postconditions;
- authorization rules;
- concurrency/locking behavior;
- positive and negative tests;
- known limitations.
