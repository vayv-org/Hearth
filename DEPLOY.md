# Hearth Deployment & Run Guide

## Prerequisites

- **Rust** 1.75+ (install via `rustup`)
- **Linux** (kernel 5.13+ for landlock) or **OpenBSD** 7.3+
- **Root access** for supervisor (binds privileged socket, spawns workers)

## Quick Start (Development)

```bash
# Build
cargo build --release

# Run all three components in separate terminals:

# Terminal 1: Supervisor (run as root)
sudo HEARTH_RUNTIME_DIR=/run/hearth HEARTH_WORKER_ROOT=/home ./target/release/hearth supervisor

# Terminal 2: Frontend (run as root, binds port 8080)
sudo HEARTH_LISTEN=127.0.0.1:8080 HEARTH_RUNTIME_DIR=/run/hearth ./target/release/hearth frontend

# Terminal 3: Test with curl
curl -u user:pass http://127.0.0.1:8080/
```

## Production Deployment

### 1. System User & Directories

```bash
# Create system user
useradd -r -s /bin/false hearth

# Runtime directory (supervisor socket, WAL)
mkdir -p /run/hearth
chown hearth:hearth /run/hearth
chmod 750 /run/hearth

# Worker home root
mkdir -p /var/lib/hearth
chown hearth:hearth /var/lib/hearth
```

### 2. Configuration File

Create `/etc/hearth/hearth.toml`:

```toml
[server]
listen_addr = "0.0.0.0:8080"
max_body_size = "10MiB"

[supervisor]
runtime_dir = "/run/hearth"
worker_root = "/var/lib/hearth"
max_workers = 100
spawn_timeout = 5

[worker]
request_timeout = 30

[lock_service]
default_timeout = 3600
cleanup_interval = 300

[logging]
level = "info"
format = "json"

[shutdown]
graceful_timeout = 30

[security]
require_auth = true
```

### 3. Systemd Services

**`/etc/systemd/system/hearth-supervisor.service`**:
```ini
[Unit]
Description=Hearth WebDAV Supervisor
After=network.target

[Service]
Type=simple
User=root
Group=hearth
ExecStart=/usr/local/bin/hearth supervisor
Environment=HEARTH_RUNTIME_DIR=/run/hearth
Environment=HEARTH_WORKER_ROOT=/var/lib/hearth
Environment=HEARTH_CONFIG=/etc/hearth/hearth.toml
Restart=on-failure
RestartSec=5

# Security hardening
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths=/run/hearth /var/lib/hearth
CapabilityBoundingSet=CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID

[Install]
WantedBy=multi-user.target
```

**`/etc/systemd/system/hearth-frontend.service`**:
```ini
[Unit]
Description=Hearth WebDAV Frontend
After=network.target hearth-supervisor.service
Requires=hearth-supervisor.service

[Service]
Type=simple
User=hearth
Group=hearth
ExecStart=/usr/local/bin/hearth frontend
Environment=HEARTH_LISTEN=0.0.0.0:8080
Environment=HEARTH_RUNTIME_DIR=/run/hearth
Environment=HEARTH_CONFIG=/etc/hearth/hearth.toml
Restart=on-failure
RestartSec=5

# Security hardening
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths=/run/hearth
AmbientCapabilities=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
```

### 4. Enable & Start

```bash
systemctl daemon-reload
systemctl enable --now hearth-supervisor hearth-frontend
```

## Architecture Overview

```
┌─────────────┐     Unix Socket     ┌─────────────┐     Unix Socket     ┌─────────────┐
│   Client    │────────────────────▶│  Frontend   │────────────────────▶│ Supervisor  │
│  (HTTP)     │◀────────────────────│  (HTTP→IPC) │◀────────────────────│  (Registry) │
└─────────────┘                     └─────────────┘                     └──────┬──────┘
                                                                               │
                                    ┌─────────────────────────────────────────┘
                                    ▼
                           ┌──────────────────┐
                           │   Worker Pool    │
                           │  (per-user UID)  │
                           │  Sandboxed:      │
                           │  - seccomp-bpf   │
                           │  - landlock      │
                           │  - UID/GID drop  │
                           └──────────────────┘
```

## Security Model

1. **Frontend** runs as `hearth` user, binds HTTP port (8080)
2. **Supervisor** runs as `root`, manages worker lifecycle, holds lock service
3. **Workers** run as target user UID/GID, sandboxed:
   - `seccomp-bpf`: allow-list of ~50 syscalls
   - `landlock`: filesystem confinement to user home + runtime dir
   - Credentials dropped in `pre_exec` hook before `execve`

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `HEARTH_CONFIG` | `/etc/hearth/hearth.toml` | Config file path |
| `HEARTH_LISTEN` | `127.0.0.1:8080` | Frontend listen address |
| `HEARTH_RUNTIME_DIR` | `/run/hearth` | Supervisor socket, WAL |
| `HEARTH_WORKER_ROOT` | `/home` | User home root |
| `HEARTH_MAX_BODY` | `10485760` | Max request body (bytes) |
| `HEARTH_MAX_WORKERS` | `100` | Max concurrent workers |

## Testing

```bash
# Unit + integration tests
cargo test --all-targets

# Specific test
cargo test supervisor::tests::get_or_start_creates_worker

# With sandbox features (requires libseccomp, landlock crates)
cargo test --features sandbox-linux
```

## Troubleshooting

### Supervisor won't start
- Check `/run/hearth` exists and owned by hearth:hearth
- Check supervisor has CAP_DAC_OVERRIDE, CAP_SETUID, CAP_SETGID

### Workers don't spawn
- Check kernel >= 5.13 for landlock
- Verify `HEARTH_WORKER_ROOT` user directory exists
- Check supervisor logs for spawn errors

### Permission denied on WebDAV
- Verify worker UID matches file ownership
- Check landlock rules allow the path

## Logs

```bash
# Supervisor logs
journalctl -u hearth-supervisor -f

# Frontend logs
journalctl -u hearth-frontend -f
```

## Monitoring

Health check endpoint: `GET /` returns 200 OK with server info.

Metrics: (TODO - Prometheus endpoint)