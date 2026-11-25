//! Hearth entry point.
//!
//! Modes:
//! - `hearth frontend` — run HTTP frontend (accepts client connections, routes to supervisor)
//! - `hearth supervisor` — run supervisor (manages worker lifecycle) — NOT YET IMPLEMENTED
//! - `hearth worker` — run per-user worker (handles WebDAV requests) — NOT YET IMPLEMENTED
//!
//! This slice implements the HTTP frontend and worker WebDAV handlers.
//! Supervisor is still a library; the frontend connects to a placeholder.

use hearth::frontend::{Frontend, FrontendConfig};
use hearth::worker::{runtime_dir, supervisor_socket};
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("frontend");

    match cmd {
        "frontend" => run_frontend(),
        "supervisor" => {
            eprintln!("Supervisor mode not yet implemented as a standalone binary");
            std::process::exit(1);
        }
        "worker" => {
            eprintln!("Worker mode not yet implemented as a standalone binary");
            std::process::exit(1);
        }
        _ => {
            eprintln!("Usage: hearth [frontend|supervisor|worker]");
            std::process::exit(1);
        }
    }
}

fn run_frontend() -> Result<(), Box<dyn std::error::Error>> {
    // Configuration from environment
    let listen_addr: SocketAddr = env::var("HEARTH_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_string())
        .parse()?;

    let runtime_dir = runtime_dir();
    let supervisor_sock = supervisor_socket();

    let worker_root = env::var("HEARTH_WORKER_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/home"));

    let config = FrontendConfig {
        listen_addr,
        supervisor_socket: supervisor_sock,
        max_body_size: env::var("HEARTH_MAX_BODY")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10 * 1024 * 1024),
        worker_root,
    };

    eprintln!("Starting Hearth frontend on {}", config.listen_addr);
    eprintln!("Supervisor socket: {}", config.supervisor_socket.as_path().display());
    eprintln!("Worker root: {}", config.worker_root.display());

    let mut frontend = Frontend::bind(config)?;
    frontend.run()?;

    Ok(())
}