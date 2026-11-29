//! Hearth — a portable WebDAV server foundation.
//!
//! This slice establishes: typed errors (`error`), an IPC transport over
//! Unix-domain sockets (`ipc`), IPC message types (`ipc::messages`),
//! platform-boundary abstractions (`platform`), supervisor/worker lifecycle
//! (`supervisor`, `worker`), filesystem safety (`filesystem`), lock service
//! (`lock_service`), HTTP frontend (`frontend`), and configuration (`config`).

pub mod config;
pub mod error;
pub mod filesystem;
pub mod frontend;
pub mod ipc;
pub mod lock_service;
pub mod platform;
pub mod supervisor;
pub mod worker;

pub use config::Config;
pub use error::Error;
