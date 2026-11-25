//! Hearth entry point.
//!
//! This slice establishes IPC transport, message types, the platform
//! boundary, and the supervisor/worker lifecycle (ADR-0003, Accepted).
//! No HTTP, WebDAV methods, or lock service is implemented yet
//! (ADR-0004 and ADR-0005 remain Proposed).

fn main() {
    println!(
        "Hearth WebDAV server — foundation + supervisor slice.\n\
         Modes: supervisor (worker lifecycle), worker (per-user IPC handler).\n\
         No HTTP/WebDAV yet; ADR-0004 (lock service) and ADR-0005 (IPC protocol) are Proposed."
    );
}
