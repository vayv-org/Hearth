//! Hearth entry point.
//!
//! Modes:
//! - `hearth frontend` — run HTTP frontend (accepts client connections, routes to supervisor)
//! - `hearth supervisor` — run supervisor (manages worker lifecycle)
//! - `hearth worker` — run per-user worker (handles WebDAV requests)

use hearth::frontend::{Frontend, FrontendConfig};
use hearth::supervisor::Supervisor;
use hearth::worker::{runtime_dir, supervisor_socket, Worker};
use hearth::platform::{linux::LinuxProcessSpawner, SocketPeer};
#[cfg(target_os = "openbsd")]
use hearth::platform::openbsd::OpenBSDProcessSpawner;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("frontend");

    match cmd {
        "frontend" => run_frontend(),
        "supervisor" => run_supervisor(),
        "worker" => run_worker(),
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

    let _runtime_dir = runtime_dir();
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

fn run_supervisor() -> Result<(), Box<dyn std::error::Error>> {
    // Configuration from environment
    let runtime_dir = env::var("HEARTH_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/run/hearth"));
    let worker_root = env::var("HEARTH_WORKER_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/home"));
    let max_workers = env::var("HEARTH_MAX_WORKERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);

    eprintln!("Starting Hearth supervisor");
    eprintln!("Runtime dir: {}", runtime_dir.display());
    eprintln!("Worker root: {}", worker_root.display());
    eprintln!("Max workers: {}", max_workers);

    // Create runtime directory
    std::fs::create_dir_all(&runtime_dir).map_err(|e| format!("failed to create runtime dir: {e}"))?;
    std::fs::create_dir_all(runtime_dir.join("wal")).map_err(|e| format!("failed to create wal dir: {e}"))?;

    // Apply OpenBSD sandbox if on OpenBSD
    #[cfg(target_os = "openbsd")]
    {
        use hearth::platform::OpenBSDSupervisorSandbox;
        OpenBSDSupervisorSandbox::apply(&runtime_dir).map_err(|e| format!("supervisor sandbox failed: {e}"))?;
    }

    // Create supervisor with platform-specific spawner
    #[cfg(target_os = "linux")]
    let spawner: Box<dyn hearth::platform::ProcessSpawner> = Box::new(LinuxProcessSpawner::new(worker_root.clone(), runtime_dir.clone()));
    #[cfg(target_os = "openbsd")]
    let spawner: Box<dyn hearth::platform::ProcessSpawner> = Box::new(OpenBSDProcessSpawner);

    let supervisor = Supervisor::new(spawner, runtime_dir.clone(), worker_root.clone());

    // Bind supervisor socket
    let sock_path = runtime_dir.join("supervisor.sock");
    let _ = std::fs::remove_file(&sock_path);
    let listener = std::os::unix::net::UnixListener::bind(&sock_path)
        .map_err(|e| format!("failed to bind supervisor socket: {e}"))?;

    // Set socket permissions (owner read/write, group read/write)
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&sock_path)?.permissions();
        perms.set_mode(0o660);
        std::fs::set_permissions(&sock_path, perms)?;
    }

    eprintln!("Supervisor listening on {}", sock_path.display());

    // Main loop: accept connections and handle them
    loop {
        match listener.accept() {
            Ok((stream, _addr)) => {
                // Verify peer credentials (should be frontend uid 0)
                let creds = stream.peer_credentials()?;
                if creds.uid.0 != 0 {
                    eprintln!("Rejected connection from non-root uid: {}", creds.uid.0);
                    continue;
                }

                // For now, just log the connection
                // In a full implementation, this would handle frontend requests
                eprintln!("Frontend connected: pid={}", creds.pid.0);
                drop(stream);
            }
            Err(e) => {
                eprintln!("Accept error: {e}");
            }
        }
    }
}

fn run_worker() -> Result<(), Box<dyn std::error::Error>> {
    // Worker configuration from environment (set by supervisor at spawn)
    let uid_str = env::var("HEARTH_WORKER_UID")
        .map_err(|_| "HEARTH_WORKER_UID not set")?;
    let uid: u32 = uid_str.parse().map_err(|_| "invalid HEARTH_WORKER_UID")?;

    let gid_str = env::var("HEARTH_WORKER_GID")
        .map_err(|_| "HEARTH_WORKER_GID not set")?;
    let gid: u32 = gid_str.parse().map_err(|_| "invalid HEARTH_WORKER_GID")?;

    let root = env::var("HEARTH_WORKER_ROOT")
        .map(PathBuf::from)
        .map_err(|_| "HEARTH_WORKER_ROOT not set")?;

    let socket_path = env::var("HEARTH_SUPERVISOR_SOCKET")
        .map(|s| hearth::ipc::SocketPath::new(s).map_err(|e| e.to_string()))
        .map_err(|_| "HEARTH_SUPERVISOR_SOCKET not set")??;

    eprintln!("Starting Hearth worker for uid={uid} gid={gid} root={}", root.display());
    eprintln!("Connecting to supervisor at {}", socket_path.as_path().display());

    // Verify we're running as the expected user (defense in depth)
    #[cfg(target_os = "linux")]
    {
        let actual_uid = unsafe { libc::getuid() };
        let actual_gid = unsafe { libc::getgid() };
        if actual_uid != uid || actual_gid != gid {
            eprintln!("WARNING: Worker running as uid={actual_uid} gid={actual_gid}, expected uid={uid} gid={gid}");
        }
    }

    // Apply OpenBSD sandbox if on OpenBSD
    #[cfg(target_os = "openbsd")]
    {
        use hearth::platform::OpenBSDWorkerSandbox;
        let runtime_dir = runtime_dir();
        OpenBSDWorkerSandbox::apply(&root, &runtime_dir)
            .map_err(|e| format!("worker sandbox failed: {e}"))?;
    }

    let mut worker = Worker::connect(uid, root, &socket_path)?;
    worker.run()?;

    Ok(())
}