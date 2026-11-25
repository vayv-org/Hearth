//! Hearth — a portable WebDAV server foundation.
//!
//! This slice establishes: typed errors (`error`), an IPC transport over
//! Unix-domain sockets (`ipc`), IPC message types (`ipc::messages`),
//! platform-boundary abstractions (`platform`), and the supervisor/worker
//! lifecycle (`supervisor`, `worker`) per ADR-0003 (Accepted).
//!
//! No HTTP, WebDAV methods, or lock service is implemented here (ADR-0004
//! and ADR-0005 remain Proposed).

pub mod error;
pub mod ipc;
pub mod platform;
pub mod supervisor;
pub mod worker;

pub use error::Error;
