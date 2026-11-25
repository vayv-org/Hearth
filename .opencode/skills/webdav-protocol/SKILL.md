---
name: webdav-protocol
description: Use when designing or implementing WebDAV methods, properties, XML bodies, status codes, headers, locks, collections, or conformance tests.
---

# WebDAV protocol engineering

Primary specification: RFC 4918, https://www.rfc-editor.org/rfc/rfc4918

Consult the RFC text directly. Do not rely on memory for normative behavior. For HTTP semantics, consult the applicable current HTTP specifications, including RFC 9110 and related documents.

## Workflow

1. Identify the method or feature and the relevant RFC section.
2. Extract normative requirements (MUST/SHOULD/MAY).
3. Define observable request/response behavior.
4. Enumerate success, precondition failure, authorization failure, malformed request, and partial-failure cases.
5. Add interoperability tests.
6. Document unsupported extensions and limitations.

## Areas requiring particular care

- DAV compliance classes and OPTIONS/Allow behavior.
- XML namespaces and property names.
- PROPFIND Depth and prop/propname/allprop request forms.
- PROPPATCH atomicity and property status reporting.
- MKCOL semantics.
- COPY and MOVE, including overwrite and destination handling.
- DELETE collection behavior.
- Lock creation, refresh, discovery, token handling, timeout, and UNLOCK.
- If and other conditional headers.
- Multi-Status response construction and per-resource failures.

## Rules

- Do not treat WebDAV as CRUD.
- Do not invent semantics for unsupported extensions.
- Distinguish RFC requirements from product policy.
- Never silently turn a partial failure into full success.
- Every implemented method needs positive, negative, and boundary tests.
