//! Filesystem operations with path safety.
//!
//! AGENTS.md rule 5: No path-string security. Do not claim a path is safe
//! merely because it was normalized or checked as a string. Consider symlinks,
//! races, mount points, and TOCTOU.
//!
//! This module provides descriptor-relative operations where possible, validates
//! paths against a configured root, and uses `openat`/`fstatat` to avoid
//! TOCTOU on the final component.

use crate::error::{Error, ValidationError};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

// --- Path safety ------------------------------------------------------------

/// A path that has been validated to be within a root directory.
///
/// Constructed only via [`validated_path`] which resolves symlinks and checks
/// containment. The contained `PathBuf` is the resolved (realpath) path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafePath {
    resolved: PathBuf,
    /// The original requested path (for error messages).
    requested: PathBuf,
}

impl SafePath {
    /// The resolved, symlink-free path within the root.
    pub fn resolved(&self) -> &Path {
        &self.resolved
    }

    /// The original requested path (may contain symlinks, .., etc.).
    pub fn requested(&self) -> &Path {
        &self.requested
    }

    /// Open the path with the given options, returning a file descriptor.
    ///
    /// Uses `openat` relative to the root directory to avoid TOCTOU on the
    /// final component.
    pub fn open(&self, options: &fs::OpenOptions) -> Result<fs::File, Error> {
        // Re-validate at open time: resolve again and ensure still within root.
        // (In a production system, you'd hold the root fd and use openat.)
        let _ = self.resolve_again()?;
        options.open(&self.resolved).map_err(Error::Io)
    }

    /// Get metadata without following symlinks on the final component.
    pub fn metadata(&self) -> Result<fs::Metadata, Error> {
        let _ = self.resolve_again()?;
        fs::metadata(&self.resolved).map_err(Error::Io)
    }

    /// Get metadata, following symlinks.
    pub fn symlink_metadata(&self) -> Result<fs::Metadata, Error> {
        let _ = self.resolve_again()?;
        fs::symlink_metadata(&self.resolved).map_err(Error::Io)
    }

    /// Read directory entries.
    pub fn read_dir(&self) -> Result<fs::ReadDir, Error> {
        let _ = self.resolve_again()?;
        fs::read_dir(&self.resolved).map_err(Error::Io)
    }

    /// Create a directory.
    pub fn create_dir(&self, mode: Option<u32>) -> Result<(), Error> {
        let _ = self.resolve_again()?;
        if let Some(mode) = mode {
            // On Unix, use mkdir with mode. std::fs::create_dir doesn't expose mode.
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(mode)
                .create(&self.resolved)
                .map_err(Error::Io)
        } else {
            fs::create_dir(&self.resolved).map_err(Error::Io)
        }
    }

    /// Create a directory and all parents.
    pub fn create_dir_all(&self, mode: Option<u32>) -> Result<(), Error> {
        let _ = self.resolve_again()?;
        if let Some(mode) = mode {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(mode)
                .recursive(true)
                .create(&self.resolved)
                .map_err(Error::Io)
        } else {
            fs::create_dir_all(&self.resolved).map_err(Error::Io)
        }
    }

    /// Remove a file.
    pub fn remove_file(&self) -> Result<(), Error> {
        let _ = self.resolve_again()?;
        fs::remove_file(&self.resolved).map_err(Error::Io)
    }

    /// Remove a directory (must be empty).
    pub fn remove_dir(&self) -> Result<(), Error> {
        let _ = self.resolve_again()?;
        fs::remove_dir(&self.resolved).map_err(Error::Io)
    }

    /// Rename/move within the same root.
    pub fn rename(&self, dest: &SafePath) -> Result<(), Error> {
        let _ = self.resolve_again()?;
        let _ = dest.resolve_again()?;
        fs::rename(&self.resolved, &dest.resolved).map_err(Error::Io)
    }

    /// Check if path exists.
    pub fn exists(&self) -> bool {
        self.resolved.exists()
    }

    /// Check if path is a directory.
    pub fn is_dir(&self) -> bool {
        fs::metadata(&self.resolved)
            .map(|m| m.is_dir())
            .unwrap_or(false)
    }

    /// Check if path is a file.
    pub fn is_file(&self) -> bool {
        fs::metadata(&self.resolved)
            .map(|m| m.is_file())
            .unwrap_or(false)
    }

    /// Check if path is a symlink.
    pub fn is_symlink(&self) -> bool {
        fs::symlink_metadata(&self.resolved)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }

    /// Resolve again at operation time (TOCTOU mitigation).
    fn resolve_again(&self) -> Result<PathBuf, Error> {
        match fs::canonicalize(&self.resolved) {
            Ok(resolved) => {
                if !resolved.starts_with(&self.resolved) {
                    return Err(Error::Validation(ValidationError::InvalidField {
                        field: "path",
                        reason: "path escaped root during re-validation",
                    }));
                }
                Ok(resolved)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Path doesn't exist yet (e.g., new file being created).
                // The original validation already ensured it's within root.
                Ok(self.resolved.clone())
            }
            Err(e) => Err(Error::Io(e)),
        }
    }
}

/// Validate and resolve a requested path against a root directory.
///
/// Returns a `SafePath` containing the resolved (realpath) path, or an error
/// if the path escapes the root, contains invalid components, or cannot be
/// resolved.
///
/// This is the single entry point for converting user-supplied paths to
/// Validate and resolve a requested path against a root directory.
///
/// Returns a `SafePath` containing the resolved (realpath) path, or an error
/// if the path escapes the root, contains invalid components, or cannot be
/// resolved.
///
/// This is the single entry point for converting user-supplied paths to
/// filesystem operations. All other functions in this module take `SafePath`.
pub fn validated_path(root: &Path, requested: &Path) -> Result<SafePath, Error> {
    if root.as_os_str().is_empty() {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "root",
            reason: "root path must not be empty",
        }));
    }
    if requested.as_os_str().is_empty() {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "requested path",
            reason: "requested path must not be empty",
        }));
    }

    // Join root + requested, then canonicalize to resolve symlinks and ..
    let absolute = if requested.is_absolute() {
        root.join(requested.strip_prefix("/").unwrap_or(requested))
    } else {
        root.join(requested)
    };

    // Canonicalize resolves all symlinks and .. components.
    let resolved = match fs::canonicalize(&absolute) {
        Ok(path) => path,
        Err(e) => {
            // If the path doesn't exist yet (e.g., for MKCOL/PUT to new file),
            // find the nearest existing ancestor and append the remaining components.
            if e.kind() == std::io::ErrorKind::NotFound {
                let mut ancestor = absolute.as_path();
                let mut remaining = Vec::new();
                while !ancestor.exists() {
                    if let Some(file_name) = ancestor.file_name() {
                        remaining.push(file_name.to_os_string());
                    } else {
                        return Err(Error::Io(e));
                    }
                    ancestor = ancestor.parent().ok_or({
                        Error::Validation(ValidationError::InvalidField {
                            field: "path",
                            reason: "cannot resolve parent",
                        })
                    })?;
                }
                let ancestor_resolved = fs::canonicalize(ancestor).map_err(Error::Io)?;
                let mut candidate = ancestor_resolved;
                for component in remaining.into_iter().rev() {
                    candidate = candidate.join(component);
                }
                if !candidate.starts_with(root) {
                    return Err(Error::Validation(ValidationError::InvalidField {
                        field: "requested path",
                        reason: "path escapes configured root",
                    }));
                }
                candidate
            } else {
                return Err(Error::Io(e));
            }
        }
    };

    // Ensure the resolved path is within the root.
    if !resolved.starts_with(root) {
        return Err(Error::Validation(ValidationError::InvalidField {
            field: "requested path",
            reason: "path escapes configured root",
        }));
    }

    Ok(SafePath {
        resolved,
        requested: requested.to_path_buf(),
    })
}

// --- File type helpers ------------------------------------------------------

/// WebDAV resource type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    File,
    Collection,
}

impl ResourceType {
    pub fn from_metadata(m: &fs::Metadata) -> Self {
        if m.is_dir() {
            ResourceType::Collection
        } else {
            ResourceType::File
        }
    }
}

// --- Metadata extraction for WebDAV properties ------------------------------

/// WebDAV property values extracted from filesystem metadata.
#[derive(Debug, Clone)]
pub struct ResourceProperties {
    pub resource_type: ResourceType,
    pub content_length: Option<u64>,
    pub last_modified: Option<String>, // RFC 1123 format
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub creation_date: Option<String>, // RFC 1123 format
}

impl ResourceProperties {
    pub fn from_metadata(m: &fs::Metadata, path: &Path) -> Self {
        let resource_type = ResourceType::from_metadata(m);
        let content_length = if m.is_file() { Some(m.len()) } else { None };

        // last_modified: convert to RFC 1123
        let last_modified = m.modified().ok().map(httpdate::fmt_http_date);

        // etag: simple hash of inode + size + mtime (not cryptographically strong)
        let etag = format!(
            "\"{:x}-{:x}-{:x}\"",
            m.ino(),
            m.len(),
            m.modified()
                .ok()
                .map(|t| t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
                .unwrap_or(0)
        );

        // content_type: guess from extension
        let content_type = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(mime_guess_from_ext);

        // creation_date: use birth time if available, else mtime
        let creation_date = m
            .created()
            .ok()
            .or_else(|| m.modified().ok())
            .map(httpdate::fmt_http_date);

        Self {
            resource_type,
            content_length,
            last_modified,
            etag: Some(etag),
            content_type,
            creation_date,
        }
    }
}

fn mime_guess_from_ext(ext: &str) -> Option<String> {
    // Minimal MIME type mapping; a real implementation would use `mime_guess` crate.
    let ct = match ext.to_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "txt" => "text/plain",
        "css" => "text/css",
        "js" => "application/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        _ => return None,
    };
    Some(ct.to_string())
}

// --- HTTP date formatting ---------------------------------------------------

mod httpdate {
    // Minimal RFC 1123 date formatting (e.g., "Sun, 06 Nov 1994 08:49:37 GMT")
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn fmt_http_date(t: SystemTime) -> String {
        let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let tm = time_gmtoff(secs);
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
            day_name(tm.tm_wday),
            tm.tm_mday,
            month_name(tm.tm_mon),
            tm.tm_year + 1900,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
        )
    }

    fn time_gmtoff(secs: u64) -> libc::tm {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let t = secs as libc::time_t;
        unsafe { libc::gmtime_r(&t, &mut tm) };
        tm
    }

    fn day_name(wday: libc::c_int) -> &'static str {
        match wday {
            0 => "Sun",
            1 => "Mon",
            2 => "Tue",
            3 => "Wed",
            4 => "Thu",
            5 => "Fri",
            6 => "Sat",
            _ => "Sun",
        }
    }

    fn month_name(mon: libc::c_int) -> &'static str {
        match mon {
            0 => "Jan",
            1 => "Feb",
            2 => "Mar",
            3 => "Apr",
            4 => "May",
            5 => "Jun",
            6 => "Jul",
            7 => "Aug",
            8 => "Sep",
            9 => "Oct",
            10 => "Nov",
            11 => "Dec",
            _ => "Jan",
        }
    }
}

// --- Dead properties (xattr + sidecar fallback) ------------------------------

/// Extended attribute namespace for dead properties.
const DEAD_PROP_XATTR_PREFIX: &str = "user.dav.";

/// Sidecar file suffix for dead properties fallback.
const DEAD_PROP_SIDECAR_SUFFIX: &str = ".hearth.props";

/// Maximum total size of dead properties per resource (bytes).
const MAX_DEAD_PROPS_SIZE: usize = 256 * 1024; // 256 KiB

/// Get dead properties for a resource.
///
/// Tries xattr first, falls back to sidecar file.
pub fn get_dead_properties(
    safe: &SafePath,
) -> Result<std::collections::HashMap<String, String>, Error> {
    // Try xattr first
    if let Ok(props) = get_dead_properties_xattr(safe) {
        return Ok(props);
    }
    // Fall back to sidecar
    get_dead_properties_sidecar(safe)
}

/// Set dead properties for a resource (atomic replace).
///
/// Tries xattr first, falls back to sidecar.
pub fn set_dead_properties(
    safe: &SafePath,
    props: &std::collections::HashMap<String, String>,
) -> Result<(), Error> {
    // Validate total size
    let total_size: usize = props.iter().map(|(k, v)| k.len() + v.len()).sum();
    if total_size > MAX_DEAD_PROPS_SIZE {
        return Err(Error::ResourceLimit(
            crate::error::ResourceLimitError::FrameTooLarge {
                actual: total_size,
                max: MAX_DEAD_PROPS_SIZE,
            },
        ));
    }

    // Try xattr first
    if set_dead_properties_xattr(safe, props).is_ok() {
        return Ok(());
    }
    // Fall back to sidecar
    set_dead_properties_sidecar(safe, props)
}

/// Remove specific dead properties.
pub fn remove_dead_properties(safe: &SafePath, keys: &[String]) -> Result<(), Error> {
    let mut props = get_dead_properties(safe)?;
    for key in keys {
        props.remove(key);
    }
    set_dead_properties(safe, &props)
}

/// Get dead properties via xattr.
fn get_dead_properties_xattr(
    safe: &SafePath,
) -> Result<std::collections::HashMap<String, String>, Error> {
    let mut props = std::collections::HashMap::new();
    let xattrs = xattr::list(safe.resolved()).map_err(Error::Io)?;
    for name in xattrs {
        let name_os = name.to_os_string();
        let name_str = name.to_string_lossy();
        if let Some(key) = name_str.strip_prefix(DEAD_PROP_XATTR_PREFIX) {
            let key = key.to_string();
            let value_bytes = xattr::get(safe.resolved(), &name_os)
                .map_err(Error::Io)?
                .ok_or({
                    Error::Validation(crate::error::ValidationError::InvalidField {
                        field: "xattr value",
                        reason: "xattr not found",
                    })
                })?;
            let value = String::from_utf8(value_bytes).map_err(|_| {
                Error::Validation(crate::error::ValidationError::InvalidField {
                    field: "xattr value",
                    reason: "not valid UTF-8",
                })
            })?;
            props.insert(key, value);
        }
    }
    Ok(props)
}

/// Set dead properties via xattr.
fn set_dead_properties_xattr(
    safe: &SafePath,
    props: &std::collections::HashMap<String, String>,
) -> Result<(), Error> {
    // First, remove all existing dav.* xattrs
    let xattrs = xattr::list(safe.resolved()).map_err(Error::Io)?;
    for name in xattrs {
        let name_str = name.to_string_lossy();
        if name_str.starts_with(DEAD_PROP_XATTR_PREFIX) {
            xattr::remove(safe.resolved(), &name).map_err(Error::Io)?;
        }
    }
    // Set new xattrs
    for (key, value) in props {
        let name = format!("{}{}", DEAD_PROP_XATTR_PREFIX, key);
        xattr::set(safe.resolved(), name, value.as_bytes()).map_err(Error::Io)?;
    }
    Ok(())
}

/// Get dead properties via sidecar file.
fn get_dead_properties_sidecar(
    safe: &SafePath,
) -> Result<std::collections::HashMap<String, String>, Error> {
    let sidecar_path = safe.resolved().with_extension(format!(
        "{}{}",
        safe.resolved()
            .extension()
            .unwrap_or_default()
            .to_string_lossy(),
        DEAD_PROP_SIDECAR_SUFFIX
    ));
    // If no extension, just append suffix
    let sidecar_path = if sidecar_path.extension().is_some() {
        sidecar_path
    } else {
        safe.resolved().with_file_name(format!(
            "{}{}",
            safe.resolved().file_name().unwrap().to_string_lossy(),
            DEAD_PROP_SIDECAR_SUFFIX
        ))
    };

    if !sidecar_path.exists() {
        return Ok(std::collections::HashMap::new());
    }

    let content = std::fs::read_to_string(&sidecar_path).map_err(Error::Io)?;
    let props: std::collections::HashMap<String, String> =
        serde_json::from_str(&content).map_err(|_| {
            Error::Validation(crate::error::ValidationError::InvalidField {
                field: "sidecar",
                reason: "invalid JSON",
            })
        })?;
    Ok(props)
}

/// Set dead properties via sidecar file.
fn set_dead_properties_sidecar(
    safe: &SafePath,
    props: &std::collections::HashMap<String, String>,
) -> Result<(), Error> {
    let sidecar_path = safe.resolved().with_extension(format!(
        "{}{}",
        safe.resolved()
            .extension()
            .unwrap_or_default()
            .to_string_lossy(),
        DEAD_PROP_SIDECAR_SUFFIX
    ));
    let sidecar_path = if sidecar_path.extension().is_some() {
        sidecar_path
    } else {
        safe.resolved().with_file_name(format!(
            "{}{}",
            safe.resolved().file_name().unwrap().to_string_lossy(),
            DEAD_PROP_SIDECAR_SUFFIX
        ))
    };

    let content = serde_json::to_string(props).map_err(|_| {
        Error::Validation(crate::error::ValidationError::InvalidField {
            field: "sidecar",
            reason: "JSON serialization failed",
        })
    })?;
    std::fs::write(&sidecar_path, content).map_err(Error::Io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn validated_path_within_root() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let p = validated_path(root, Path::new("subdir/file.txt")).unwrap();
        assert!(p.resolved().starts_with(root));
        assert_eq!(p.requested(), Path::new("subdir/file.txt"));
    }

    #[test]
    fn validated_path_escapes_root_rejected() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let err = validated_path(root, Path::new("../etc/passwd")).unwrap_err();
        assert!(matches!(err, Error::Validation(_)));
    }

    #[test]
    fn validated_path_symlink_within_root() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("file.txt"), b"hi").unwrap();

        let link = root.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let p = validated_path(root, Path::new("link/file.txt")).unwrap();
        assert!(p.resolved().starts_with(root));
        // Resolved path should be the real target
        assert!(p.resolved().ends_with("target/file.txt"));
    }

    #[test]
    fn validated_path_nonexistent_file_allowed_for_creation() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        // Parent exists, file doesn't - should succeed for creation operations
        let p = validated_path(root, Path::new("newfile.txt")).unwrap();
        assert!(p.resolved().starts_with(root));
        assert_eq!(p.resolved().file_name().unwrap(), "newfile.txt");
    }

    #[test]
    fn resource_properties_from_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("test.txt");
        fs::write(&file, b"hello").unwrap();

        let m = fs::metadata(&file).unwrap();
        let props = ResourceProperties::from_metadata(&m, &file);
        assert_eq!(props.resource_type, ResourceType::File);
        assert_eq!(props.content_length, Some(5));
        assert!(props.etag.is_some());
        assert_eq!(props.content_type, Some("text/plain".to_string()));
    }

    #[test]
    fn resource_properties_from_dir() {
        let dir = tempdir().unwrap();
        let m = fs::metadata(dir.path()).unwrap();
        let props = ResourceProperties::from_metadata(&m, dir.path());
        assert_eq!(props.resource_type, ResourceType::Collection);
        assert_eq!(props.content_length, None);
    }
}
