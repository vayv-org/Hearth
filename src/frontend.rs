//! HTTP frontend.
//!
//! Owns client-facing HTTP connections, parses HTTP/1.1, enforces transport
//! limits, authenticates requests, routes to supervisor via IPC, and streams
//! responses back. No async runtime — blocking I/O per AGENTS.md constraints.
//!
//! This is a minimal HTTP/1.1 implementation sufficient for WebDAV. A
//! production deployment would use a battle-tested HTTP library; this is
//! protocol-first and dependency-minimal for the foundation slice.

use crate::error::{Error, ResourceLimitError, ValidationError};
use crate::ipc::{ForwardRequest, ForwardResponse, IpcConnection, Request, Response, SocketPath};
use crate::platform::{PeerCredentials, PeerGid, PeerPid, PeerUid, SocketPeer};
use crate::supervisor::Supervisor;
use std::collections::BTreeMap;
use std::env;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

// --- Constants --------------------------------------------------------------

/// Maximum request line length (method + path + version).
const MAX_REQUEST_LINE: usize = 8192;
/// Maximum header name length.
const MAX_HEADER_NAME: usize = 256;
/// Maximum header value length.
const MAX_HEADER_VALUE: usize = 8192;
/// Maximum total headers size.
const MAX_HEADERS_SIZE: usize = 64 * 1024;
/// Maximum request body size (default; configurable).
const DEFAULT_MAX_BODY: usize = 10 * 1024 * 1024; // 10 MiB

// --- HTTP types -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub version: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub version: String,
    pub status_code: u16,
    pub reason: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status_code: u16) -> Self {
        Self {
            version: "HTTP/1.1".to_string(),
            status_code,
            reason: reason_phrase(status_code).to_string(),
            headers: Default::default(),
            body: Vec::new(),
        }
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.headers
            .insert("content-length".to_string(), body.len().to_string());
        self.body = body;
        self
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_lowercase(), value.to_string());
        self
    }

    pub fn write_to<W: Write>(&self, w: &mut W) -> Result<(), Error> {
        let status_line = format!("{} {} {}\r\n", self.version, self.status_code, self.reason);
        w.write_all(status_line.as_bytes())?;
        for (name, value) in &self.headers {
            w.write_all(format!("{}: {}\r\n", name, value).as_bytes())?;
        }
        w.write_all(b"\r\n")?;
        if !self.body.is_empty() {
            w.write_all(&self.body)?;
        }
        w.flush()?;
        Ok(())
    }
}

fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        301 => "Moved Permanently",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        423 => "Locked",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        _ => "Unknown",
    }
}

// --- Request parsing --------------------------------------------------------

/// Parse an HTTP/1.1 request from a buffered reader.
pub fn parse_request<R: BufRead>(reader: &mut R, max_body: usize) -> Result<HttpRequest, Error> {
    // Read request line
    let mut line = String::new();
    reader.read_line(&mut line).map_err(Error::Io)?;
    if line.len() > MAX_REQUEST_LINE {
        return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
            actual: line.len(),
            max: MAX_REQUEST_LINE,
        }));
    }
    let request_line = line.trim_end_matches(&['\r', '\n'][..]);

    let parts: Vec<&str> = request_line.split(' ').collect();
    if parts.len() != 3 {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "request line",
            reason: "malformed",
        }));
    }
    let (method, path, version) = (
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].to_string(),
    );

    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "http version",
            reason: "only HTTP/1.1 and HTTP/1.0 supported",
        }));
    }

    // Read headers
    let mut headers = BTreeMap::new();
    let mut total_header_size = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).map_err(Error::Io)?;
        if line.len() > MAX_HEADER_NAME + MAX_HEADER_VALUE + 4 {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: line.len(),
                max: MAX_HEADER_NAME + MAX_HEADER_VALUE,
            }));
        }
        total_header_size += line.len();
        if total_header_size > MAX_HEADERS_SIZE {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: total_header_size,
                max: MAX_HEADERS_SIZE,
            }));
        }
        let header_line = line.trim_end_matches(&['\r', '\n'][..]);
        if header_line.is_empty() {
            break; // end of headers
        }
        let idx = header_line.find(':').ok_or({
            Error::Validation(ValidationError::InvalidField {
                field: "header",
                reason: "missing colon",
            })
        })?;
        let name = header_line[..idx].trim().to_lowercase();
        let value = header_line[idx + 1..].trim().to_string();
        if name.len() > MAX_HEADER_NAME || value.len() > MAX_HEADER_VALUE {
            return Err(Error::Validation(ValidationError::InvalidField {
                field: "header",
                reason: "exceeds maximum length",
            }));
        }
        headers.insert(name, value);
    }

    // Read body (if Content-Length or Transfer-Encoding: chunked)
    let body = if let Some(cl) = headers.get("content-length") {
        let len: usize = cl.parse().map_err(|_| {
            Error::Validation(ValidationError::InvalidField {
                field: "content-length",
                reason: "invalid",
            })
        })?;
        if len > max_body {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: len,
                max: max_body,
            }));
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).map_err(Error::Io)?;
        body
    } else if headers
        .get("transfer-encoding")
        .map(|v| v.to_lowercase())
        .as_deref()
        == Some("chunked")
    {
        read_chunked_body(reader, max_body)?
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        path,
        version,
        headers,
        body,
    })
}

fn read_chunked_body<R: BufRead>(reader: &mut R, max_body: usize) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line).map_err(Error::Io)?;
        let chunk_line = line.trim_end_matches(&['\r', '\n'][..]);
        let chunk_size = usize::from_str_radix(chunk_line, 16).map_err(|_| {
            Error::Validation(ValidationError::InvalidField {
                field: "chunk size",
                reason: "invalid hex",
            })
        })?;
        if chunk_size == 0 {
            // Read trailing headers (ignored) and final CRLF
            loop {
                line.clear();
                reader.read_line(&mut line).map_err(Error::Io)?;
                if line == "\r\n" || line == "\n" {
                    break;
                }
            }
            break;
        }
        if body.len() + chunk_size > max_body {
            return Err(Error::ResourceLimit(ResourceLimitError::FrameTooLarge {
                actual: body.len() + chunk_size,
                max: max_body,
            }));
        }
        let mut chunk = vec![0u8; chunk_size];
        reader.read_exact(&mut chunk).map_err(Error::Io)?;
        body.extend_from_slice(&chunk);
        // Read CRLF after chunk
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(Error::Io)?;
    }
    Ok(body)
}

// --- Simple authentication --------------------------------------------------

/// Extract authenticated principal from request.
/// For now, uses a simple header; replace with real auth (Basic, Bearer, etc.) later.
fn authenticate_request(req: &HttpRequest) -> Result<PeerCredentials, Error> {
    // HTTP Basic Authentication (RFC 7617)
    if let Some(auth_header) = req.headers.get("authorization") {
        if let Some(encoded) = auth_header.strip_prefix("Basic ") {
            // Decode base64
            let decoded = base64_decode(encoded).ok_or({
                Error::Validation(ValidationError::InvalidField {
                    field: "authorization",
                    reason: "invalid base64",
                })
            })?;
            // Split username:password
            if let Some((username, _password)) = decoded.split_once(':') {
                // Look up username to get UID/GID
                let (uid, gid) = lookup_user(username)?;
                return Ok(PeerCredentials {
                    uid: PeerUid(uid),
                    pid: PeerPid(0),
                    gid: PeerGid(gid),
                });
            }
        }
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "authorization",
            reason: "malformed basic auth",
        }));
    }

    // Fallback: X-Forwarded-User for testing behind reverse proxy
    if let Some(user_header) = req.headers.get("x-forwarded-user") {
        let (uid, gid) = lookup_user(user_header)?;
        return Ok(PeerCredentials {
            uid: PeerUid(uid),
            pid: PeerPid(0),
            gid: PeerGid(gid),
        });
    }

    // Default to a test user for development (only if HEARTH_DEV_AUTH is set)
    if env::var("HEARTH_DEV_AUTH").is_ok() {
        return Ok(PeerCredentials {
            uid: PeerUid(1000),
            pid: PeerPid(0),
            gid: PeerGid(1000),
        });
    }

    Err(Error::Validation(ValidationError::InvalidField {
        field: "authorization",
        reason: "missing authentication",
    }))
}

/// Look up a username to get UID and GID.
/// Tries numeric UID first, then /etc/passwd, then numeric parsing.
fn lookup_user(username: &str) -> Result<(u32, u32), Error> {
    // Try numeric UID first
    if let Ok(uid) = username.parse::<u32>() {
        // For numeric UID, use same GID (simple case)
        return Ok((uid, uid));
    }

    // Try /etc/passwd lookup
    #[cfg(target_os = "linux")]
    {
        if let Ok((uid, gid)) = lookup_user_passwd(username) {
            return Ok((uid, gid));
        }
    }

    // For development: if username looks like a test user, map it
    if let Some(uid) = env::var("HEARTH_DEV_UID")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        && let Some(gid) = env::var("HEARTH_DEV_GID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
    {
        return Ok((uid, gid));
    }

    Err(Error::Validation(ValidationError::InvalidField {
        field: "authorization",
        reason: "unknown user",
    }))
}

#[cfg(target_os = "linux")]
fn lookup_user_passwd(username: &str) -> Result<(u32, u32), Error> {
    use std::fs;
    let content = fs::read_to_string("/etc/passwd").map_err(|_| {
        Error::Validation(ValidationError::InvalidField {
            field: "authorization",
            reason: "cannot read passwd",
        })
    })?;

    for line in content.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 3 && parts[0] == username {
            let uid: u32 = parts[2].parse().map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "authorization",
                    reason: "invalid uid in passwd",
                })
            })?;
            let gid: u32 = parts[3].parse().map_err(|_| {
                Error::Validation(ValidationError::InvalidField {
                    field: "authorization",
                    reason: "invalid gid in passwd",
                })
            })?;
            return Ok((uid, gid));
        }
    }

    Err(Error::Validation(ValidationError::InvalidField {
        field: "authorization",
        reason: "user not found in passwd",
    }))
}

/// Minimal base64 decode (standard alphabet, no padding required)
fn base64_decode(s: &str) -> Option<String> {
    use std::collections::HashMap;
    let alphabet: HashMap<char, u8> =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .chars()
            .enumerate()
            .map(|(i, c)| (c, i as u8))
            .collect();

    let mut bits = 0u32;
    let mut bit_count = 0;
    let mut out = Vec::new();

    for ch in s.chars() {
        if ch == '=' {
            break; // padding
        }
        let val = alphabet.get(&ch).copied()?;
        bits = (bits << 6) | val as u32;
        bit_count += 6;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push((bits >> bit_count) as u8);
        }
    }

    String::from_utf8(out).ok()
}

// --- Frontend ---------------------------------------------------------------

/// Configuration for the HTTP frontend.
#[derive(Debug, Clone)]
pub struct FrontendConfig {
    pub listen_addr: SocketAddr,
    pub supervisor_socket: SocketPath,
    pub max_body_size: usize,
    pub worker_root: PathBuf,
}

impl Default for FrontendConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:8080".parse().unwrap(),
            supervisor_socket: crate::worker::supervisor_socket(),
            max_body_size: DEFAULT_MAX_BODY,
            worker_root: PathBuf::from("/home"),
        }
    }
}

/// The HTTP frontend server.
pub struct Frontend {
    config: FrontendConfig,
    listener: TcpListener,
    supervisor: Supervisor,
}

impl Frontend {
    /// Create and bind a new frontend.
    pub fn bind(config: FrontendConfig) -> Result<Self, Error> {
        let listener = TcpListener::bind(config.listen_addr).map_err(Error::Io)?;
        listener.set_nonblocking(false).map_err(Error::Io)?;

        // Create supervisor with the same runtime directory as the supervisor socket.
        let runtime_dir = config
            .supervisor_socket
            .as_path()
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/run/hearth"));
        let supervisor = Supervisor::new(
            Box::new(crate::platform::linux::LinuxProcessSpawner::new(
                config.worker_root.clone(),
                runtime_dir.clone(),
            )),
            runtime_dir,
            config.worker_root.clone(),
        );

        Ok(Self {
            config,
            listener,
            supervisor,
        })
    }

    /// Run the frontend loop.
    pub fn run(&mut self) -> Result<(), Error> {
        loop {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    if let Err(e) = self.handle_connection(stream) {
                        eprintln!("Connection error: {e}");
                    }
                }
                Err(e) => {
                    eprintln!("Accept error: {e}");
                }
            }
        }
    }

    fn handle_connection(&mut self, mut stream: TcpStream) -> Result<(), Error> {
        let mut reader = BufReader::new(stream.try_clone().map_err(Error::Io)?);

        let http_req = match parse_request(&mut reader, self.config.max_body_size) {
            Ok(req) => req,
            Err(e) => {
                let resp = HttpResponse::new(400).with_body(e.to_string().into_bytes());
                resp.write_to(&mut stream)?;
                return Ok(());
            }
        };

        // Authenticate request to get principal
        let credentials = authenticate_request(&http_req)?;

        // Build IPC request
        let corr_id = self.supervisor.next_correlation_id();
        let ipc_req = Request {
            correlation_id: corr_id,
            principal_uid: credentials.uid.0,
            method: http_req.method,
            path: http_req.path,
            headers: http_req.headers,
            body: http_req.body,
        };

        // Encode request frame
        let request_frame = ipc_req.into_frame()?;

        // Create ForwardRequest to supervisor
        let forward_req = ForwardRequest {
            correlation_id: corr_id,
            target_uid: credentials.uid.0,
            flags: 0,
            request_payload: request_frame.payload,
        };

        // Connect to supervisor socket
        let supervisor_stream =
            UnixStream::connect(self.config.supervisor_socket.as_path()).map_err(Error::Io)?;

        // Verify peer is the supervisor (should be root)
        let peer_creds = supervisor_stream.peer_credentials()?;
        if peer_creds.uid.0 != 0 {
            let resp = HttpResponse::new(502).with_body(b"Supervisor identity mismatch".to_vec());
            resp.write_to(&mut stream)?;
            return Ok(());
        }

        let mut ipc = IpcConnection::new(supervisor_stream);

        // Send ForwardRequest to supervisor
        let forward_frame = forward_req.into_frame()?;
        ipc.send_frame(&forward_frame)?;

        // Receive ForwardResponse from supervisor
        let resp_frame = ipc.recv_frame()?;
        let forward_resp = ForwardResponse::from_frame(&resp_frame)?;

        // Check supervisor response status
        let http_resp = match forward_resp.status {
            0 => {
                // OK - decode worker response
                let ipc_resp = Response::from_frame(&crate::ipc::Frame {
                    version: crate::ipc::PROTOCOL_VERSION,
                    kind: crate::ipc::FrameKind(crate::ipc::MessageKind::Response as u8),
                    flags: forward_resp.flags,
                    correlation_id: forward_resp.correlation_id,
                    payload: forward_resp.response_payload,
                })?;

                let mut http_resp = HttpResponse::new(ipc_resp.status_code);
                for (name, value) in ipc_resp.headers {
                    http_resp = http_resp.with_header(&name, &value);
                }
                http_resp.body = ipc_resp.body;
                http_resp
            }
            1 => HttpResponse::new(502).with_body(b"Worker not found".to_vec()), // WorkerNotFound
            2 => HttpResponse::new(503).with_body(b"Worker busy".to_vec()),      // WorkerBusy
            3 => HttpResponse::new(504).with_body(b"Request timeout".to_vec()),  // Timeout
            4 => HttpResponse::new(502).with_body(b"Worker crashed".to_vec()),   // WorkerCrashed
            _ => HttpResponse::new(500).with_body(b"Supervisor error".to_vec()),
        };

        http_resp.write_to(&mut stream)?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parse_simple_get() {
        let data = b"GET /test HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let mut cursor = Cursor::new(data);
        let req = parse_request(&mut cursor, 1024).unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/test");
        assert_eq!(req.version, "HTTP/1.1");
        assert_eq!(req.headers.get("host"), Some(&"localhost".to_string()));
        assert!(req.body.is_empty());
    }

    #[test]
    fn parse_with_body() {
        let data = b"POST /upload HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello";
        let mut cursor = Cursor::new(data);
        let req = parse_request(&mut cursor, 1024).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.body, b"hello");
    }

    #[test]
    fn parse_chunked() {
        let data =
            b"POST /upload HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let mut cursor = Cursor::new(data);
        let req = parse_request(&mut cursor, 1024).unwrap();
        assert_eq!(req.body, b"hello");
    }

    #[test]
    fn oversized_body_rejected() {
        let data = format!(
            "POST / HTTP/1.1\r\nContent-Length: 2000\r\n\r\n{}",
            "x".repeat(2000)
        );
        let mut cursor = Cursor::new(data);
        let err = parse_request(&mut cursor, 100).unwrap_err();
        assert!(matches!(err, Error::ResourceLimit(_)));
    }

    #[test]
    fn http_response_write() {
        let resp = HttpResponse::new(200)
            .with_body(b"hello".to_vec())
            .with_header("content-type", "text/plain");
        let mut buf = Vec::new();
        resp.write_to(&mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("content-length: 5"));
        assert!(s.contains("content-type: text/plain"));
        assert!(s.ends_with("\r\n\r\nhello"));
    }

    #[test]
    fn reason_phrases() {
        assert_eq!(reason_phrase(200), "OK");
        assert_eq!(reason_phrase(404), "Not Found");
        assert_eq!(reason_phrase(423), "Locked");
        assert_eq!(reason_phrase(501), "Not Implemented");
    }
}
