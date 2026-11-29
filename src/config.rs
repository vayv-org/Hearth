//! Configuration management.
//!
//! TOML config file with environment variable overrides (ADR-0013).

use crate::error::{Error, ValidationError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const DEFAULT_CONFIG_PATH: &str = "/etc/hearth/hearth.toml";

// --- Config structures -------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Config {
    pub server: ServerConfig,
    pub supervisor: SupervisorConfig,
    pub worker: WorkerConfig,
    pub lock_service: LockServiceConfig,
    pub logging: LoggingConfig,
    pub shutdown: ShutdownConfig,
    pub security: SecurityConfig,
}

impl Config {
    /// Load configuration from file and environment variables.
    pub fn load() -> Result<Self, Error> {
        // Start with defaults
        let mut config = Config::default();

        // Load from file if exists
        let config_path =
            std::env::var("HEARTH_CONFIG").unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_string());
        if std::path::Path::new(&config_path).exists() {
            let content = std::fs::read_to_string(&config_path).map_err(|_e| {
                Error::Validation(ValidationError::InvalidField {
                    field: "config file",
                    reason: "failed to read config",
                })
            })?;
            let file_config: Config = toml::from_str(&content).map_err(|_e| {
                Error::Validation(ValidationError::InvalidField {
                    field: "config file",
                    reason: "failed to parse TOML",
                })
            })?;
            config.merge(file_config);
        }

        // Apply environment variable overrides
        config.apply_env_overrides();

        // Validate
        config.validate()?;

        Ok(config)
    }

    fn merge(&mut self, other: Config) {
        self.server = other.server;
        self.supervisor = other.supervisor;
        self.worker = other.worker;
        self.lock_service = other.lock_service;
        self.logging = other.logging;
        self.shutdown = other.shutdown;
        self.security = other.security;
    }

    fn apply_env_overrides(&mut self) {
        macro_rules! env_override {
            ($target:expr, $env:expr, $parse:expr) => {
                if let Ok(val) = std::env::var($env) {
                    #[allow(irrefutable_let_patterns)]
                    if let Ok(parsed) = $parse(&val) {
                        $target = parsed;
                    }
                }
            };
        }
        macro_rules! env_override_opt {
            ($target:expr, $env:expr, $parse:expr) => {
                if let Ok(val) = std::env::var($env) {
                    #[allow(irrefutable_let_patterns)]
                    if let Ok(parsed) = $parse(&val) {
                        $target = Some(parsed);
                    }
                }
            };
        }
        macro_rules! env_override_infallible {
            ($target:expr, $env:expr, $parse:expr) => {
                if let Ok(val) = std::env::var($env) {
                    $target = $parse(&val);
                }
            };
        }
        macro_rules! env_override_path {
            ($target:expr, $env:expr) => {
                if let Ok(val) = std::env::var($env) {
                    $target = PathBuf::from(val);
                }
            };
        }
        macro_rules! env_override_opt_path {
            ($target:expr, $env:expr) => {
                if let Ok(val) = std::env::var($env) {
                    $target = Some(PathBuf::from(val));
                }
            };
        }

        // Server
        env_override!(
            self.server.listen_addr,
            "HEARTH_SERVER_LISTEN_ADDR",
            |v: &str| v.parse::<String>()
        );
        env_override!(
            self.server.max_body_size,
            "HEARTH_SERVER_MAX_BODY_SIZE",
            |v: &str| v.parse::<usize>()
        );
        env_override!(
            self.server.request_timeout,
            "HEARTH_SERVER_REQUEST_TIMEOUT",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.server.keep_alive,
            "HEARTH_SERVER_KEEP_ALIVE",
            |v: &str| v.parse::<bool>()
        );

        // Supervisor
        env_override_path!(self.supervisor.runtime_dir, "HEARTH_SUPERVISOR_RUNTIME_DIR");
        env_override_path!(self.supervisor.worker_root, "HEARTH_SUPERVISOR_WORKER_ROOT");
        env_override_opt!(
            self.supervisor.max_workers,
            "HEARTH_SUPERVISOR_MAX_WORKERS",
            |v: &str| v.parse::<usize>()
        );
        env_override!(
            self.supervisor.idle_timeout,
            "HEARTH_SUPERVISOR_IDLE_TIMEOUT",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.supervisor.spawn_timeout,
            "HEARTH_SUPERVISOR_SPAWN_TIMEOUT",
            |v: &str| v.parse::<u64>()
        );

        // Worker
        env_override!(
            self.worker.request_timeout,
            "HEARTH_WORKER_REQUEST_TIMEOUT",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.worker.max_concurrent_requests,
            "HEARTH_WORKER_MAX_CONCURRENT",
            |v: &str| v.parse::<usize>()
        );
        env_override!(
            self.worker.request_queue_size,
            "HEARTH_WORKER_QUEUE_SIZE",
            |v: &str| v.parse::<usize>()
        );

        // Lock service
        env_override!(
            self.lock_service.wal_fsync,
            "HEARTH_LOCK_WAL_FSYNC",
            |v: &str| v.parse::<bool>()
        );
        env_override!(
            self.lock_service.cleanup_interval,
            "HEARTH_LOCK_CLEANUP_INTERVAL",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.lock_service.max_locks_per_user,
            "HEARTH_LOCK_MAX_PER_USER",
            |v: &str| v.parse::<usize>()
        );
        env_override!(
            self.lock_service.max_lock_depth,
            "HEARTH_LOCK_MAX_DEPTH",
            |v: &str| v.parse::<usize>()
        );

        // Logging
        env_override_infallible!(self.logging.level, "HEARTH_LOG_LEVEL", |v: &str| v
            .to_string());
        env_override_infallible!(self.logging.format, "HEARTH_LOG_FORMAT", |v: &str| v
            .to_string());
        env_override_infallible!(self.logging.output, "HEARTH_LOG_OUTPUT", |v: &str| v
            .to_string());
        env_override_opt_path!(self.logging.file_path, "HEARTH_LOG_FILE");

        // Shutdown
        env_override!(
            self.shutdown.frontend_drain_timeout,
            "HEARTH_SHUTDOWN_FRONTEND_DRAIN",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.shutdown.supervisor_worker_drain_timeout,
            "HEARTH_SHUTDOWN_SUPERVISOR_DRAIN",
            |v: &str| v.parse::<u64>()
        );
        env_override!(
            self.shutdown.worker_request_timeout,
            "HEARTH_SHUTDOWN_WORKER_TIMEOUT",
            |v: &str| v.parse::<u64>()
        );

        // Security
        env_override!(
            self.security.linux_sandbox,
            "HEARTH_LINUX_SANDBOX",
            |v: &str| v.parse::<bool>()
        );
        env_override!(
            self.security.openbsd_sandbox,
            "HEARTH_OPENBSD_SANDBOX",
            |v: &str| v.parse::<bool>()
        );
        env_override!(
            self.security.min_worker_uid,
            "HEARTH_MIN_WORKER_UID",
            |v: &str| v.parse::<u32>()
        );
        env_override!(
            self.security.max_worker_uid,
            "HEARTH_MAX_WORKER_UID",
            |v: &str| v.parse::<u32>()
        );
    }

    fn validate(&self) -> Result<(), Error> {
        // Server
        self.server
            .listen_addr
            .parse::<std::net::SocketAddr>()
            .map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "server.listen_addr",
                    reason: "invalid socket address",
                })
            })?;
        if self.server.max_body_size == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "server.max_body_size",
                reason: "must be positive",
            }));
        }
        if self.server.request_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "server.request_timeout",
                reason: "must be positive",
            }));
        }

        // Supervisor
        if !self.supervisor.runtime_dir.is_absolute() {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "supervisor.runtime_dir",
                reason: "must be absolute path",
            }));
        }
        if !self.supervisor.worker_root.is_absolute() {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "supervisor.worker_root",
                reason: "must be absolute path",
            }));
        }
        if self.supervisor.idle_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "supervisor.idle_timeout",
                reason: "must be positive",
            }));
        }
        if self.supervisor.spawn_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "supervisor.spawn_timeout",
                reason: "must be positive",
            }));
        }
        if let Some(max) = self.supervisor.max_workers
            && max == 0
        {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "supervisor.max_workers",
                reason: "must be positive if set",
            }));
        }

        // Worker
        if self.worker.request_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "worker.request_timeout",
                reason: "must be positive",
            }));
        }
        if self.worker.max_concurrent_requests == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "worker.max_concurrent_requests",
                reason: "must be positive",
            }));
        }
        if self.worker.request_queue_size == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "worker.request_queue_size",
                reason: "must be positive",
            }));
        }

        // Lock service
        if self.lock_service.cleanup_interval == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "lock_service.cleanup_interval",
                reason: "must be positive",
            }));
        }

        // Logging
        const VALID_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];
        if !VALID_LEVELS.contains(&self.logging.level.as_str()) {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "logging.level",
                reason: "must be one of: trace, debug, info, warn, error",
            }));
        }
        const VALID_FORMATS: &[&str] = &["json", "text"];
        if !VALID_FORMATS.contains(&self.logging.format.as_str()) {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "logging.format",
                reason: "must be one of: json, text",
            }));
        }
        const VALID_OUTPUTS: &[&str] = &["stdout", "stderr", "file"];
        if !VALID_OUTPUTS.contains(&self.logging.output.as_str()) {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "logging.output",
                reason: "must be one of: stdout, stderr, file",
            }));
        }
        if self.logging.output == "file" && self.logging.file_path.is_none() {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "logging.file_path",
                reason: "required when output=file",
            }));
        }

        // Shutdown
        if self.shutdown.frontend_drain_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "shutdown.frontend_drain_timeout",
                reason: "must be positive",
            }));
        }
        if self.shutdown.supervisor_worker_drain_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "shutdown.supervisor_worker_drain_timeout",
                reason: "must be positive",
            }));
        }
        if self.shutdown.worker_request_timeout == 0 {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "shutdown.worker_request_timeout",
                reason: "must be positive",
            }));
        }

        // Security
        if self.security.min_worker_uid >= self.security.max_worker_uid {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "security.min_worker_uid",
                reason: "must be less than max_worker_uid",
            }));
        }

        Ok(())
    }
}

// --- Sub-configs -------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    pub listen_addr: String,
    #[serde(with = "human_size")]
    pub max_body_size: usize,
    pub request_timeout: u64,
    pub keep_alive: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:8080".to_string(),
            max_body_size: 10_485_760, // 10 MiB
            request_timeout: 30,
            keep_alive: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SupervisorConfig {
    pub runtime_dir: PathBuf,
    pub worker_root: PathBuf,
    #[serde(default)]
    pub max_workers: Option<usize>,
    pub idle_timeout: u64,
    pub spawn_timeout: u64,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            runtime_dir: PathBuf::from("/run/hearth"),
            worker_root: PathBuf::from("/home"),
            max_workers: Some(100),
            idle_timeout: 300,
            spawn_timeout: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorkerConfig {
    pub request_timeout: u64,
    pub max_concurrent_requests: usize,
    pub request_queue_size: usize,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            request_timeout: 30,
            max_concurrent_requests: 4,
            request_queue_size: 32,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LockServiceConfig {
    pub wal_fsync: bool,
    pub cleanup_interval: u64,
    pub max_locks_per_user: usize,
    pub max_lock_depth: usize,
}

impl Default for LockServiceConfig {
    fn default() -> Self {
        Self {
            wal_fsync: true,
            cleanup_interval: 60,
            max_locks_per_user: 1000,
            max_lock_depth: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LoggingConfig {
    pub level: String,
    pub format: String,
    pub output: String,
    pub file_path: Option<PathBuf>,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            format: "text".to_string(),
            output: "stdout".to_string(),
            file_path: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ShutdownConfig {
    pub frontend_drain_timeout: u64,
    pub supervisor_worker_drain_timeout: u64,
    pub worker_request_timeout: u64,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            frontend_drain_timeout: 30,
            supervisor_worker_drain_timeout: 60,
            worker_request_timeout: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SecurityConfig {
    pub linux_sandbox: bool,
    pub openbsd_sandbox: bool,
    pub min_worker_uid: u32,
    pub max_worker_uid: u32,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            linux_sandbox: true,
            openbsd_sandbox: true,
            min_worker_uid: 1000,
            max_worker_uid: 65534,
        }
    }
}

// --- Human-readable size deserialization -------------------------------------

mod human_size {
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<usize, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct HumanSizeVisitor;

        impl<'de> serde::de::Visitor<'de> for HumanSizeVisitor {
            type Value = usize;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a size string like '10MiB' or '10485760'")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                parse_human_size(v).map_err(|e| E::custom(e))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(v as usize)
            }
        }

        deserializer.deserialize_any(HumanSizeVisitor)
    }

    pub fn serialize<S>(value: &usize, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(*value as u64)
    }

    pub fn parse_human_size(s: &str) -> Result<usize, String> {
        let s = s.trim().to_uppercase();
        let (num_str, unit) = if s.ends_with("KIB") {
            (&s[..s.len() - 3], 1024)
        } else if s.ends_with("MIB") {
            (&s[..s.len() - 3], 1024 * 1024)
        } else if s.ends_with("GIB") {
            (&s[..s.len() - 3], 1024 * 1024 * 1024)
        } else if s.ends_with("KB") {
            (&s[..s.len() - 2], 1000)
        } else if s.ends_with("MB") {
            (&s[..s.len() - 2], 1000 * 1000)
        } else if s.ends_with("GB") {
            (&s[..s.len() - 2], 1000 * 1000 * 1000)
        } else if s.ends_with('B') {
            (&s[..s.len() - 1], 1)
        } else {
            (s.as_str(), 1)
        };
        let num: usize = num_str.trim().parse().map_err(|_| "invalid number")?;
        Ok(num * unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults() {
        let config = Config::default();
        assert_eq!(config.server.listen_addr, "127.0.0.1:8080");
        assert_eq!(config.supervisor.runtime_dir, PathBuf::from("/run/hearth"));
    }

    #[test]
    fn human_size_parsing() {
        assert_eq!(
            human_size::parse_human_size("10MiB").unwrap(),
            10 * 1024 * 1024
        );
        assert_eq!(human_size::parse_human_size("10MiB").unwrap(), 10_485_760);
        assert_eq!(
            human_size::parse_human_size("1GiB").unwrap(),
            1024 * 1024 * 1024
        );
        assert_eq!(human_size::parse_human_size("1000").unwrap(), 1000);
        assert_eq!(human_size::parse_human_size("512KiB").unwrap(), 512 * 1024);
    }
}
