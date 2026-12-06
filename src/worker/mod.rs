//! Worker: per-user WebDAV request handler.
//!
//! Connects to the supervisor over IPC, receives requests, executes WebDAV
//! methods against the user's filesystem (via safe path resolution), and
//! returns responses. Runs under the corresponding OS user's identity
//! (ADR-0003). Does not trust client-supplied identity (AGENTS.md rule 6):
//! the supervisor binds the principal when the worker is started.

use crate::error::{Error, ValidationError};
use crate::filesystem::{ResourceProperties, ResourceType, SafePath, validated_path};
use crate::ipc::{FrameId, IpcConnection, Notification, Request, Response, SocketPath};
use crate::lock_service::{LockDepth, LockManager, LockOwner, LockScope, LockToken, LockType};
use crate::platform::SocketPeer;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

// --- Worker -----------------------------------------------------------------

/// A worker handle connected to the supervisor over IPC.
pub struct Worker {
    /// OS user id this worker runs as (bound by the supervisor).
    pub uid: u32,
    /// Root directory for this user's filesystem (e.g., /home/user).
    pub root: PathBuf,
    /// IPC connection to the supervisor.
    connection: IpcConnection,
    /// Next outbound correlation id.
    next_corr_id: FrameId,
    /// Lock manager (shared with frontend via supervisor in real impl).
    lock_manager: LockManager,
}

impl Worker {
    /// Connect to the supervisor's well-known socket as a worker for `uid`.
    pub fn connect(uid: u32, root: PathBuf, socket_path: &SocketPath) -> Result<Self, Error> {
        let stream = UnixStream::connect(socket_path.as_path()).map_err(Error::Io)?;

        // Verify the peer is the supervisor (AGENTS.md rule 6).
        let creds = stream.peer_credentials()?;
        if creds.uid.0 != 0 {
            return Err(Error::Validation(
                crate::error::ValidationError::InvalidField {
                    field: "peer uid",
                    reason: "expected supervisor (uid 0)",
                },
            ));
        }

        Ok(Self {
            uid,
            root,
            connection: IpcConnection::new(stream),
            next_corr_id: FrameId(1),
            lock_manager: LockManager::new(),
        })
    }

    /// Send a response back to the frontend/supervisor.
    pub fn send_response(&mut self, response: Response) -> Result<(), Error> {
        let frame = response.into_frame()?;
        self.connection.send_frame(&frame)
    }

    /// Send a notification to the supervisor.
    pub fn send_notification(&mut self, notification: Notification) -> Result<(), Error> {
        let id = self.next_corr_id;
        self.next_corr_id = FrameId(id.0 + 1);
        let frame = notification.into_frame(id)?;
        self.connection.send_frame(&frame)
    }

    /// Receive the next request from the supervisor.
    pub fn recv_request(&mut self) -> Result<Request, Error> {
        let frame = self.connection.recv_frame()?;
        Request::from_frame(&frame)
    }

    /// Run the worker loop: receive requests, handle them, send responses.
    pub fn run(mut self) -> Result<(), Error> {
        self.send_notification(Notification::Busy)?;

        loop {
            match self.recv_request() {
                Ok(request) => {
                    let response = self.handle_request(request);
                    self.send_response(response)?;
                }
                Err(Error::Framing(crate::error::IpcFramingError::ConnectionClosed)) => {
                    let _ = self.send_notification(Notification::ShuttingDown);
                    break;
                }
                Err(e) => {
                    let _ = self.send_response(Response {
                        correlation_id: FrameId(0),
                        status_code: 400,
                        headers: Default::default(),
                        body: e.to_string().into_bytes(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Main request dispatcher.
    fn handle_request(&mut self, request: Request) -> Response {
        // Clean expired locks periodically
        self.lock_manager.cleanup_expired();

        let corr_id = request.correlation_id;
        let result = match request.method.as_str() {
            "OPTIONS" => self.handle_options(request),
            "GET" | "HEAD" => self.handle_get_head(request),
            "PUT" => self.handle_put(request),
            "DELETE" => self.handle_delete(request),
            "MKCOL" => self.handle_mkcol(request),
            "COPY" => self.handle_copy(request),
            "MOVE" => self.handle_move(request),
            "PROPFIND" => self.handle_propfind(request),
            "PROPPATCH" => self.handle_proppatch(request),
            "LOCK" => self.handle_lock(request),
            "UNLOCK" => self.handle_unlock(request),
            _ => Ok(Response::new(corr_id, 501, b"Not Implemented".to_vec())),
        };

        result.unwrap_or_else(|e| {
            // File-not-found should be 404, not 500 (WebDAV clients expect it).
            if let Error::Io(io_err) = &e
                && io_err.kind() == std::io::ErrorKind::NotFound
            {
                return Response::new(corr_id, 404, Vec::new());
            }
            Response::new(corr_id, 500, e.to_string().into_bytes())
        })
    }

    // --- Path resolution -----------------------------------------------------

    /// Resolve a request path to a SafePath within the user's root.
    fn resolve(&self, path: &str) -> Result<SafePath, Error> {
        validated_path(&self.root, Path::new(path))
    }

    // --- OPTIONS -------------------------------------------------------------

    fn handle_options(&self, request: Request) -> Result<Response, Error> {
        Ok(Response::new(request.correlation_id, 200, Vec::new())
            .with_header("allow", "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK")
            .with_header("dav", "1, 2")
            .with_header("ms-author-via", "DAV"))
    }

    // --- GET / HEAD ----------------------------------------------------------

    fn handle_get_head(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;
        let meta = safe.symlink_metadata()?;

        if meta.is_dir() {
            return Ok(Response::new(request.correlation_id, 404, Vec::new()));
        }

        // Check locks
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Shared)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        let props = ResourceProperties::from_metadata(&meta, safe.resolved());
        let mut file = safe.open(fs::OpenOptions::new().read(true))?;

        let mut resp = Response::new(request.correlation_id, 200, Vec::new());
        if let Some(cl) = props.content_length {
            resp = resp.with_header("content-length", &cl.to_string());
        }
        if let Some(lm) = props.last_modified {
            resp = resp.with_header("last-modified", &lm);
        }
        if let Some(etag) = props.etag {
            resp = resp.with_header("etag", &etag);
        }
        if let Some(ct) = props.content_type {
            resp = resp.with_header("content-type", &ct);
        }
        resp = resp.with_header("accept-ranges", "bytes");

        // Handle Range header
        if let Some(range) = request.headers.get("range")
            && let Some(body) = self.handle_range(&mut file, &meta, range)?
        {
            resp.status_code = 206;
            resp.body = body;
            return Ok(resp);
        }

        if request.method == "HEAD" {
            return Ok(resp);
        }

        // Read entire file
        let mut body = Vec::new();
        file.read_to_end(&mut body).map_err(Error::Io)?;
        resp.body = body;
        Ok(resp)
    }

    fn handle_range(
        &self,
        file: &mut fs::File,
        meta: &fs::Metadata,
        range: &str,
    ) -> Result<Option<Vec<u8>>, Error> {
        // Parse "bytes=start-end" or "bytes=start-" or "bytes=-suffix"
        let range = range.strip_prefix("bytes=").ok_or({
            Error::Validation(ValidationError::InvalidField {
                field: "range",
                reason: "unsupported range unit",
            })
        })?;

        let file_size = meta.len();
        let (start, end) = if let Some((s, e)) = range.split_once('-') {
            if s.is_empty() {
                // suffix: -N means last N bytes
                let suffix: u64 = e.parse().map_err(|_| {
                    Error::Validation(ValidationError::InvalidField {
                        field: "range",
                        reason: "invalid suffix",
                    })
                })?;
                let start = file_size.saturating_sub(suffix);
                (start, file_size - 1)
            } else if e.is_empty() {
                // start to end
                let start: u64 = s.parse().map_err(|_| {
                    Error::Validation(ValidationError::InvalidField {
                        field: "range",
                        reason: "invalid start",
                    })
                })?;
                (start, file_size - 1)
            } else {
                let start: u64 = s.parse().map_err(|_| {
                    Error::Validation(ValidationError::InvalidField {
                        field: "range",
                        reason: "invalid start",
                    })
                })?;
                let end: u64 = e.parse().map_err(|_| {
                    Error::Validation(ValidationError::InvalidField {
                        field: "range",
                        reason: "invalid end",
                    })
                })?;
                (start, end.min(file_size - 1))
            }
        } else {
            return Ok(None);
        };

        if start > end || start >= file_size {
            return Ok(None);
        }

        let mut buf = vec![0u8; (end - start + 1) as usize];
        file.seek(SeekFrom::Start(start)).map_err(Error::Io)?;
        file.read_exact(&mut buf).map_err(Error::Io)?;

        Ok(Some(buf))
    }

    // --- PUT -----------------------------------------------------------------

    fn handle_put(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;

        // Check locks (exclusive needed for write)
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        // Ensure parent directory exists
        if let Some(parent) = safe.resolved().parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }

        let mut file = safe.open(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )?;
        file.write_all(&request.body).map_err(Error::Io)?;
        file.flush().map_err(Error::Io)?;

        let meta = file.metadata().map_err(Error::Io)?;
        let props = ResourceProperties::from_metadata(&meta, safe.resolved());

        Ok(Response::new(request.correlation_id, 201, Vec::new())
            .with_header("etag", props.etag.as_deref().unwrap_or(""))
            .with_header(
                "last-modified",
                props.last_modified.as_deref().unwrap_or(""),
            ))
    }

    // --- DELETE --------------------------------------------------------------

    fn handle_delete(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;

        // Check locks
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        let meta = safe.symlink_metadata().map_err(|_| {
            Error::Validation(ValidationError::InvalidField {
                field: "path",
                reason: "not found",
            })
        })?;

        if meta.is_dir() {
            // WebDAV: DELETE on collection removes it only if empty (or with Depth: infinity)
            let depth = request
                .headers
                .get("depth")
                .cloned()
                .unwrap_or_else(|| "infinity".to_string());
            if depth == "infinity" {
                fs::remove_dir_all(safe.resolved()).map_err(Error::Io)?;
            } else {
                safe.remove_dir()?;
            }
        } else {
            safe.remove_file()?;
        }

        Ok(Response::new(request.correlation_id, 204, Vec::new()))
    }

    // --- MKCOL ---------------------------------------------------------------

    fn handle_mkcol(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;

        // Check locks
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        if safe.exists() {
            return Ok(Response::new(request.correlation_id, 405, Vec::new())); // Method Not Allowed
        }

        safe.create_dir_all(None)?;
        Ok(Response::new(request.correlation_id, 201, Vec::new()))
    }

    // --- COPY ----------------------------------------------------------------

    fn handle_copy(&mut self, request: Request) -> Result<Response, Error> {
        let destination = request.headers.get("destination").ok_or({
            Error::Validation(ValidationError::InvalidField {
                field: "destination header",
                reason: "missing",
            })
        })?;

        let src = self.resolve(&request.path)?;
        let dst = self.resolve(destination)?;

        // Check locks on source (shared) and destination (exclusive)
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Shared)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(destination, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        if !src.exists() {
            return Ok(Response::new(request.correlation_id, 404, Vec::new()));
        }

        let overwrite = request
            .headers
            .get("overwrite")
            .map(|v| v == "T" || v == "true")
            .unwrap_or(true);
        if dst.exists() && !overwrite {
            return Ok(Response::new(request.correlation_id, 412, Vec::new())); // Precondition Failed
        }

        // Ensure parent exists
        if let Some(parent) = dst.resolved().parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }

        if src.is_dir() {
            copy_dir_all(src.resolved(), dst.resolved())?;
        } else {
            fs::copy(src.resolved(), dst.resolved()).map_err(Error::Io)?;
        }

        Ok(Response::new(request.correlation_id, 201, Vec::new()))
    }

    // --- MOVE ----------------------------------------------------------------

    fn handle_move(&mut self, request: Request) -> Result<Response, Error> {
        let destination = request.headers.get("destination").ok_or({
            Error::Validation(ValidationError::InvalidField {
                field: "destination header",
                reason: "missing",
            })
        })?;

        let src = self.resolve(&request.path)?;
        let dst = self.resolve(destination)?;

        // Check locks on both
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(destination, LockScope::Exclusive)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        if !src.exists() {
            return Ok(Response::new(request.correlation_id, 404, Vec::new()));
        }

        let overwrite = request
            .headers
            .get("overwrite")
            .map(|v| v == "T" || v == "true")
            .unwrap_or(true);
        if dst.exists() && !overwrite {
            return Ok(Response::new(request.correlation_id, 412, Vec::new()));
        }

        // Ensure parent exists
        if let Some(parent) = dst.resolved().parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }

        src.rename(&dst)?;
        Ok(Response::new(request.correlation_id, 201, Vec::new()))
    }

    // --- PROPFIND ------------------------------------------------------------

    fn handle_propfind(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;
        let meta = safe.symlink_metadata().map_err(|_| {
            Error::Validation(ValidationError::InvalidField {
                field: "path",
                reason: "not found",
            })
        })?;

        // Check locks (shared)
        if let Some(lock) = self
            .lock_manager
            .check_lock_conflict(&request.path, LockScope::Shared)
        {
            return Ok(Response::new(request.correlation_id, 423, Vec::new())
                .with_header("lock-token", &lock.token.0));
        }

        let depth = request
            .headers
            .get("depth")
            .cloned()
            .unwrap_or_else(|| "infinity".to_string());
        let props = ResourceProperties::from_metadata(&meta, safe.resolved());

        let mut body = String::new();
        body.push_str(r#"<?xml version="1.0" encoding="utf-8"?>"#);
        body.push_str(r#"<D:multistatus xmlns:D="DAV:">"#);

        if meta.is_dir() && depth != "0" {
            // List directory entries
            for entry in safe.read_dir()? {
                let entry = entry.map_err(Error::Io)?;
                let entry_path = entry.path();
                let entry_meta = entry.metadata().map_err(Error::Io)?;
                let entry_props = ResourceProperties::from_metadata(&entry_meta, &entry_path);
                let rel_path = format!(
                    "{}/{}",
                    request.path.trim_end_matches('/'),
                    entry.file_name().to_string_lossy()
                );
                body.push_str(&self.mk_response(&rel_path, &entry_props));
            }
        } else {
            body.push_str(&self.mk_response(&request.path, &props));
        }

        body.push_str(r#"</D:multistatus>"#);

        Ok(Response::new(request.correlation_id, 207, Vec::new())
            .with_header("content-type", "application/xml; charset=utf-8")
            .with_body(body.into_bytes()))
    }

    fn mk_response(&self, href: &str, props: &ResourceProperties) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            r#"<D:response><D:href>{}</D:href><D:propstat><D:prop>"#,
            href
        ));
        s.push_str(&format!(
            r#"<D:resourcetype>{}</D:resourcetype>"#,
            match props.resource_type {
                ResourceType::Collection => r#"<D:collection/>"#,
                ResourceType::File => "",
            }
        ));
        if let Some(cl) = props.content_length {
            s.push_str(&format!(
                r#"<D:getcontentlength>{}</D:getcontentlength>"#,
                cl
            ));
        }
        if let Some(lm) = &props.last_modified {
            s.push_str(&format!(r#"<D:getlastmodified>{}</D:getlastmodified>"#, lm));
        }
        if let Some(etag) = &props.etag {
            s.push_str(&format!(r#"<D:getetag>{}</D:getetag>"#, etag));
        }
        if let Some(ct) = &props.content_type {
            s.push_str(&format!(r#"<D:getcontenttype>{}</D:getcontenttype>"#, ct));
        }
        if let Some(cd) = &props.creation_date {
            s.push_str(&format!(r#"<D:creationdate>{}</D:creationdate>"#, cd));
        }
        s.push_str(r#"</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#);
        s
    }

    // --- PROPPATCH (stub) ----------------------------------------------------

    fn handle_proppatch(&self, request: Request) -> Result<Response, Error> {
        Ok(Response::new(request.correlation_id, 501, Vec::new())
            .with_body(b"PROPPATCH not implemented".to_vec()))
    }

    // --- LOCK ----------------------------------------------------------------

    fn handle_lock(&mut self, request: Request) -> Result<Response, Error> {
        let safe = self.resolve(&request.path)?;
        let depth = request
            .headers
            .get("depth")
            .and_then(|d| match d.as_str() {
                "0" => Some(LockDepth::Zero),
                "infinity" => Some(LockDepth::Infinity),
                _ => None,
            })
            .unwrap_or(LockDepth::Infinity);

        let timeout = request
            .headers
            .get("timeout")
            .and_then(|t| t.strip_prefix("Second-"))
            .and_then(|s| s.parse::<u64>().ok())
            .map(Duration::from_secs);

        let owner = LockOwner(format!("user:{}", request.principal_uid));
        let scope = LockScope::Exclusive; // Simplified: only exclusive for now
        let lock_type = LockType::Write;

        // Check if resource exists (if not, we can still lock for creation)
        if !safe.exists() && depth != LockDepth::Zero {
            return Ok(Response::new(request.correlation_id, 409, Vec::new())); // Conflict
        }

        let lock = self.lock_manager.create_lock(
            &request.path,
            scope,
            lock_type,
            depth,
            owner,
            timeout,
        )?;

        // Build lockdiscovery XML response
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>{}</D:depth><D:owner>{}</D:owner><D:timeout>Second-{}</D:timeout><D:locktoken><D:href>{}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>"#,
            match depth {
                LockDepth::Zero => "0",
                LockDepth::Infinity => "Infinity",
            },
            lock.owner.0,
            timeout.map(|t| t.as_secs()).unwrap_or(3600),
            lock.token.0
        );

        Ok(Response::new(request.correlation_id, 200, Vec::new())
            .with_header("content-type", "application/xml; charset=utf-8")
            .with_header("lock-token", &format!("<{}>", lock.token.0))
            .with_body(body.into_bytes()))
    }

    // --- UNLOCK --------------------------------------------------------------

    fn handle_unlock(&mut self, request: Request) -> Result<Response, Error> {
        let token_str = request.headers.get("lock-token").ok_or({
            Error::Validation(ValidationError::InvalidField {
                field: "lock-token header",
                reason: "missing",
            })
        })?;
        // Parse <opaquelocktoken:...>
        let token = token_str.trim_start_matches('<').trim_end_matches('>');
        let token = LockToken(token.to_string());

        self.lock_manager.delete_lock(&request.path, &token)?;

        Ok(Response::new(request.correlation_id, 204, Vec::new()))
    }
}

// --- Helpers ----------------------------------------------------------------

fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), Error> {
    fs::create_dir_all(dst).map_err(Error::Io)?;
    for entry in fs::read_dir(src).map_err(Error::Io)? {
        let entry = entry.map_err(Error::Io)?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path).map_err(Error::Io)?;
        }
    }
    Ok(())
}

/// The runtime directory for supervisor and worker sockets.
pub fn runtime_dir() -> PathBuf {
    std::env::var("HEARTH_RUNTIME_DIR")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/hearth"))
}

/// The supervisor's well-known socket path.
pub fn supervisor_socket() -> SocketPath {
    SocketPath::new(runtime_dir().join("supervisor.sock")).expect("supervisor socket path")
}

// --- Response builder helpers ------------------------------------------------

impl Response {
    fn new(correlation_id: FrameId, status_code: u16, body: Vec<u8>) -> Self {
        Self {
            correlation_id,
            status_code,
            headers: Default::default(),
            body,
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        if !value.is_empty() {
            self.headers.insert(name.to_lowercase(), value.to_string());
        }
        self
    }

    fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::FrameId;
    use std::collections::BTreeMap;
    use std::fs;
    use tempfile::tempdir;

    fn test_worker(root: PathBuf) -> Worker {
        Worker {
            uid: 1000,
            root,
            connection: IpcConnection::new(UnixStream::pair().map(|(a, _)| a).expect("socketpair")),
            next_corr_id: FrameId(1),
            lock_manager: LockManager::new(),
        }
    }

    #[test]
    fn handle_options() {
        let dir = tempdir().unwrap();
        let mut worker = test_worker(dir.path().to_path_buf());
        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "OPTIONS".to_string(),
            path: "/".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 200);
        assert!(resp.headers.contains_key("dav"));
    }

    #[test]
    fn handle_put_get() {
        let dir = tempdir().unwrap();
        let mut worker = test_worker(dir.path().to_path_buf());

        // PUT
        let put = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "PUT".to_string(),
            path: "/test.txt".to_string(),
            headers: Default::default(),
            body: b"hello world".to_vec(),
        };
        let resp = worker.handle_request(put);
        assert_eq!(resp.status_code, 201);

        // GET
        let get = Request {
            correlation_id: FrameId(2),
            principal_uid: 1000,
            method: "GET".to_string(),
            path: "/test.txt".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(get);
        assert_eq!(resp.status_code, 200);
        assert_eq!(resp.body, b"hello world");
    }

    #[test]
    fn handle_mkcol() {
        let dir = tempdir().unwrap();
        let mut worker = test_worker(dir.path().to_path_buf());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "MKCOL".to_string(),
            path: "/newdir".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 201);
        assert!(dir.path().join("newdir").is_dir());
    }

    #[test]
    fn handle_delete() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("file.txt"), b"x").unwrap();
        fs::create_dir(dir.path().join("subdir")).unwrap();

        let mut worker = test_worker(dir.path().to_path_buf());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "DELETE".to_string(),
            path: "/file.txt".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 204);
        assert!(!dir.path().join("file.txt").exists());
    }

    #[test]
    fn handle_copy() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("source.txt"), b"data").unwrap();

        let mut worker = test_worker(dir.path().to_path_buf());

        let mut headers = BTreeMap::new();
        headers.insert("destination".to_string(), "/dest.txt".to_string());
        headers.insert("overwrite".to_string(), "T".to_string());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "COPY".to_string(),
            path: "/source.txt".to_string(),
            headers,
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 201);
        assert!(dir.path().join("dest.txt").exists());
        assert_eq!(fs::read(dir.path().join("dest.txt")).unwrap(), b"data");
    }

    #[test]
    fn handle_move() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("source.txt"), b"move me").unwrap();

        let mut worker = test_worker(dir.path().to_path_buf());

        let mut headers = BTreeMap::new();
        headers.insert("destination".to_string(), "/moved.txt".to_string());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "MOVE".to_string(),
            path: "/source.txt".to_string(),
            headers,
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 201);
        assert!(!dir.path().join("source.txt").exists());
        assert!(dir.path().join("moved.txt").exists());
    }

    #[test]
    fn handle_lock_unlock() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("lockme.txt"), b"x").unwrap();

        let mut worker = test_worker(dir.path().to_path_buf());

        // LOCK
        let mut headers = BTreeMap::new();
        headers.insert("depth".to_string(), "infinity".to_string());
        headers.insert("timeout".to_string(), "Second-3600".to_string());

        let lock_req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "LOCK".to_string(),
            path: "/lockme.txt".to_string(),
            headers,
            body: Vec::new(),
        };
        let resp = worker.handle_request(lock_req);
        assert_eq!(resp.status_code, 200);
        let lock_token = resp.headers.get("lock-token").unwrap().clone();

        // GET should fail with 423 without lock token
        let get_req = Request {
            correlation_id: FrameId(2),
            principal_uid: 1000,
            method: "GET".to_string(),
            path: "/lockme.txt".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(get_req);
        assert_eq!(resp.status_code, 423);

        // UNLOCK
        let mut unlock_headers = BTreeMap::new();
        unlock_headers.insert("lock-token".to_string(), lock_token);

        let unlock_req = Request {
            correlation_id: FrameId(3),
            principal_uid: 1000,
            method: "UNLOCK".to_string(),
            path: "/lockme.txt".to_string(),
            headers: unlock_headers,
            body: Vec::new(),
        };
        let resp = worker.handle_request(unlock_req);
        assert_eq!(resp.status_code, 204);

        // GET should now work
        let get_req2 = Request {
            correlation_id: FrameId(2),
            principal_uid: 1000,
            method: "GET".to_string(),
            path: "/lockme.txt".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(get_req2);
        assert_eq!(resp.status_code, 200);
    }

    #[test]
    fn handle_propfind() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("file.txt"), b"x").unwrap();
        fs::create_dir(dir.path().join("subdir")).unwrap();

        let mut worker = test_worker(dir.path().to_path_buf());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "PROPFIND".to_string(),
            path: "/".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 207);
        assert!(
            resp.headers
                .get("content-type")
                .unwrap()
                .contains("application/xml")
        );
        let body = String::from_utf8(resp.body).unwrap();
        assert!(body.contains("<D:multistatus"));
        assert!(body.contains("file.txt"));
        assert!(body.contains("subdir"));
    }

    #[test]
    fn path_traversal_rejected() {
        let dir = tempdir().unwrap();
        let mut worker = test_worker(dir.path().to_path_buf());

        let req = Request {
            correlation_id: FrameId(1),
            principal_uid: 1000,
            method: "GET".to_string(),
            path: "/../etc/passwd".to_string(),
            headers: Default::default(),
            body: Vec::new(),
        };
        let resp = worker.handle_request(req);
        assert_eq!(resp.status_code, 500); // Validation error -> 500
    }
}
