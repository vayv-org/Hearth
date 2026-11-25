---
name: http-semantics
description: Use when implementing HTTP request/response behavior, streaming bodies, conditional requests, connection handling, headers, and status mapping.
---

# HTTP semantics for Hearth

Consult the current HTTP specifications, starting with RFC 9110 (semantics), RFC 9112 (HTTP/1.1), and RFC 9113 (HTTP/2) when those versions are in scope.

## Responsibilities

Keep transport concerns separate from WebDAV domain behavior:
- parsing and validating HTTP messages;
- framing and bounded body streaming;
- connection lifecycle and client disconnects;
- header normalization and repeated header handling;
- conditional request evaluation at the correct layer;
- mapping protocol outcomes to HTTP responses.

## Safety and resource limits

- Do not buffer arbitrarily large request bodies in memory.
- Define maximum header size, body size (where applicable), XML size/depth, and timeouts.
- Handle slow clients and backpressure.
- Treat duplicate or malformed framing headers as security-sensitive.
- Do not assume the client remains connected during a long operation.
- Define cancellation behavior before implementing streaming operations.

## Design rule

The HTTP frontend owns the network connection. A worker should receive a bounded, validated request representation and a streaming body channel/descriptor according to the IPC design. Do not let a worker own or manipulate the client's socket unless an ADR explicitly approves that architecture.
