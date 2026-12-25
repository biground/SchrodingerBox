//! Strict workspace directory sandbox for remote file/directory access (`WO-119A-1`).
//!
//! Security guarantees:
//! - Rejects absolute paths, `..` traversal, NUL/control bytes, UNC paths (`\\...`), Windows
//!   device namespaces (`\\?\` / `\\.\`), drive-relative paths (`C:foo`), NTFS Alternate Data
//!   Streams (`:`), and Windows reserved device names (`CON`/`PRN`/`AUX`/`NUL`/`COM1..9`/`LPT1..9`).
//! - Walks every path segment from the canonicalized workspace root and rejects symlinks
//!   (`symlink_metadata().file_type().is_symlink()`) as well as Windows reparse points/junctions
//!   (`FILE_ATTRIBUTE_REPARSE_POINT`).
//! - Verifies canonical containment strictly via [`Path::components`] so sibling prefix
//!   directories (e.g. `/repo` vs `/repo-secret`) can never bypass containment.
//! - NEVER embeds host absolute paths in any remote-facing error message.

use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::digest::{Context as Sha256Context, SHA256};

use super::grant::constant_time_eq_ascii;
use super::identity::{encode_lower_hex, sha256_hex};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Hard total file-size upper bound for chunked binary reads (`read_file_bytes`, 16 MiB).
pub const MAX_REMOTE_FILE_BYTES_TOTAL: u64 = 16 * 1024 * 1024;
/// Default and maximum raw byte length per `read_file_bytes` chunk (192 KiB).
/// Standard padded Base64 without newlines is exactly 262,144 ASCII bytes.
pub const DEFAULT_REMOTE_FILE_CHUNK_BYTES: usize = 192 * 1024;
pub const MAX_REMOTE_FILE_CHUNK_BYTES: usize = 192 * 1024;

const CHUNK_HASH_STREAM_BUF_BYTES: usize = 64 * 1024;
const MIME_HEAD_PROBE_BYTES: usize = 8192;
const MAX_HTML_PREVIEW_BYTES: u64 = 512 * 1024;

/// Validated, workspace-confined path returned by [`resolve_scoped_workspace_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedPath {
    canonical_root: PathBuf,
    canonical_path: PathBuf,
    relative_path: String,
}

impl ScopedPath {
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub fn canonical_path(&self) -> &Path {
        &self.canonical_path
    }

    pub fn relative_path(&self) -> &str {
        &self.relative_path
    }
}

/// Sanitized error returned by workspace directory sandbox operations.
///
/// Every variant's [`Display`] and [`Self::remote_message`] strictly omits host filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedFsError {
    InvalidPath {
        code: &'static str,
        reason: &'static str,
    },
    PathEscapesRoot,
    RootIdentityMismatch,
    SymlinkOrReparseForbidden,
    NotFound,
    NotAFile,
    NotADirectory,
    TooLarge {
        max_bytes: usize,
    },
    InvalidRange {
        reason: &'static str,
    },
    FileChanged,
    IoError,
}

impl ScopedFsError {
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidPath { code, .. } => code,
            Self::PathEscapesRoot => "path_escapes_root",
            Self::RootIdentityMismatch => "permission_denied",
            Self::SymlinkOrReparseForbidden => "symlink_forbidden",
            Self::NotFound => "not_found",
            Self::NotAFile => "not_a_file",
            Self::NotADirectory => "not_a_directory",
            Self::TooLarge { .. } => "file_too_large",
            Self::InvalidRange { .. } => "invalid_range",
            Self::FileChanged => "file_changed",
            Self::IoError => "fs_io_error",
        }
    }

    /// Returns a strictly sanitized message safe to return to a remote peer (zero host paths).
    pub fn remote_message(&self) -> String {
        self.to_string()
    }

    /// HTTP-equivalent status code used by `read_file_bytes` (`413` for `TooLarge`, `409` for
    /// `FileChanged`, `403` for sandbox violations, `404` for missing files).
    pub const fn file_bytes_http_status(&self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::PathEscapesRoot
            | Self::RootIdentityMismatch
            | Self::SymlinkOrReparseForbidden => 403,
            Self::InvalidPath { .. }
            | Self::InvalidRange { .. }
            | Self::NotAFile
            | Self::NotADirectory => 400,
            Self::FileChanged => 409,
            Self::TooLarge { .. } => 413,
            Self::IoError => 500,
        }
    }
}

impl fmt::Display for ScopedFsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { code, reason } => write!(f, "{code}: {reason}"),
            Self::PathEscapesRoot => {
                f.write_str("path_escapes_root: path escapes the authorized workspace root")
            }
            Self::RootIdentityMismatch => f.write_str(
                "permission_denied: workspace root identity changed; re-authorization on host is required",
            ),
            Self::SymlinkOrReparseForbidden => f.write_str(
                "symlink_forbidden: symlinks and reparse points are not permitted inside remote workspace scope",
            ),
            Self::NotFound => f.write_str("not_found: requested workspace entry does not exist"),
            Self::NotAFile => f.write_str("not_a_file: requested workspace entry is not a file"),
            Self::NotADirectory => {
                f.write_str("not_a_directory: requested workspace entry is not a directory")
            }
            Self::TooLarge { max_bytes } => {
                write!(f, "file_too_large: file exceeds {max_bytes} bytes")
            }
            Self::InvalidRange { reason } => write!(f, "invalid_range: {reason}"),
            Self::FileChanged => f.write_str(
                "file_changed: file was modified or replaced during chunked transfer",
            ),
            Self::IoError => f.write_str("fs_io_error: scoped filesystem operation failed"),
        }
    }
}

impl std::error::Error for ScopedFsError {}

/// Bounded file read result returned by [`read_scoped_file_bounded`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedFileRead {
    pub relative_path: String,
    pub bytes: Vec<u8>,
    pub total_bytes: u64,
    pub truncated: bool,
}

/// Parameters for a single offset-addressed chunk read via [`read_scoped_file_chunk`] (`WO-142A`).
#[derive(Debug, Clone, Copy)]
pub struct ScopedFileChunkRequest<'a> {
    pub workspace_root: &'a Path,
    pub relative_path: &'a str,
    pub offset: u64,
    pub length: usize,
    pub expected_revision: Option<&'a str>,
    pub max_total_bytes: u64,
    pub grant_id: &'a str,
    pub grant_version: i64,
    pub root_identity: &'a str,
}

/// Chunked binary read result returned by [`read_scoped_file_chunk`] (`WO-142A`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedFileChunkRead {
    pub relative_path: String,
    pub revision: String,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub total_bytes: u64,
    pub eof: bool,
    pub mime_hint: String,
    pub content_sha256: Option<String>,
}

/// Single direct child entry returned by [`list_scoped_dir_entries`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedDirEntry {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
}

/// Non-recursive directory listing returned by [`list_scoped_dir_entries`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedDirListing {
    pub relative_path: String,
    pub entries: Vec<ScopedDirEntry>,
    pub truncated: bool,
}

fn is_windows_reserved_device_name(segment: &str) -> bool {
    let base = segment.split('.').next().unwrap_or(segment);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn canonical_path_is_within_root(canonical_root: &Path, canonical_target: &Path) -> bool {
    let mut root_comps = canonical_root.components();
    let mut target_comps = canonical_target.components();
    loop {
        match (root_comps.next(), target_comps.next()) {
            (Some(r), Some(t)) => {
                if r != t {
                    return false;
                }
            }
            (None, _) => return true,
            (Some(_), None) => return false,
        }
    }
}

/// Validates and splits a remote workspace-relative path into clean single-level segments.
fn validate_and_split_relative_path(raw: &str) -> Result<Vec<String>, ScopedFsError> {
    if raw.contains('\0') {
        return Err(ScopedFsError::InvalidPath {
            code: "nul_byte_forbidden",
            reason: "path must not contain NUL bytes",
        });
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ScopedFsError::InvalidPath {
            code: "control_char_forbidden",
            reason: "path must not contain control characters",
        });
    }

    if raw.starts_with(r"\\?\")
        || raw.starts_with(r"\\.\")
        || raw.starts_with("//?/")
        || raw.starts_with("//./")
    {
        return Err(ScopedFsError::InvalidPath {
            code: "device_namespace_forbidden",
            reason: "Windows device namespace paths are forbidden",
        });
    }
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return Err(ScopedFsError::InvalidPath {
            code: "unc_path_forbidden",
            reason: "UNC paths are forbidden",
        });
    }
    if raw.starts_with('/') || raw.starts_with('\\') || Path::new(raw).is_absolute() {
        return Err(ScopedFsError::InvalidPath {
            code: "absolute_path_forbidden",
            reason: "absolute paths are forbidden",
        });
    }
    if raw.contains(':') {
        return Err(ScopedFsError::InvalidPath {
            code: "colon_or_ads_forbidden",
            reason: "drive prefixes and NTFS alternate data streams are forbidden",
        });
    }

    if raw.is_empty() || raw == "." {
        return Ok(Vec::new());
    }

    // Reject duplicate separators inside the path to eliminate mixed-separator ambiguity.
    let normalized_seps = raw.replace('\\', "/");
    let trimmed_trailing = normalized_seps.strip_suffix('/').unwrap_or(&normalized_seps);
    if trimmed_trailing.is_empty() {
        return Err(ScopedFsError::InvalidPath {
            code: "absolute_path_forbidden",
            reason: "absolute paths are forbidden",
        });
    }

    let mut segments = Vec::new();
    for seg in trimmed_trailing.split('/') {
        if seg.is_empty() {
            return Err(ScopedFsError::InvalidPath {
                code: "empty_segment_forbidden",
                reason: "path must not contain empty segments",
            });
        }
        if seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ScopedFsError::PathEscapesRoot);
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err(ScopedFsError::InvalidPath {
                code: "trailing_dot_or_space_forbidden",
                reason: "path segments must not end with a space or dot",
            });
        }
        if is_windows_reserved_device_name(seg) {
            return Err(ScopedFsError::InvalidPath {
                code: "reserved_device_name_forbidden",
                reason: "Windows reserved device names are forbidden",
            });
        }
        segments.push(seg.to_string());
    }

    Ok(segments)
}

/// Resolves `relative_path` strictly within `workspace_root`, rejecting every traversal,
/// absolute/UNC/device/ADS/reserved-name trick, symlink/reparse point, and sibling-prefix escape.
pub fn resolve_scoped_workspace_path(
    workspace_root: &Path,
    relative_path: &str,
) -> Result<ScopedPath, ScopedFsError> {
    if workspace_root.as_os_str().is_empty() {
        return Err(ScopedFsError::NotFound);
    }

    let segments = validate_and_split_relative_path(relative_path)?;

    let root_meta = fs::metadata(workspace_root).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => ScopedFsError::NotFound,
        _ => ScopedFsError::IoError,
    })?;
    if !root_meta.is_dir() {
        return Err(ScopedFsError::NotADirectory);
    }
    let canonical_root = fs::canonicalize(workspace_root).map_err(|_| ScopedFsError::IoError)?;

    let mut cursor = canonical_root.clone();
    for seg in &segments {
        cursor.push(seg);
        let seg_meta = fs::symlink_metadata(&cursor).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => ScopedFsError::NotFound,
            _ => ScopedFsError::IoError,
        })?;
        if is_symlink_or_reparse(&seg_meta) {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
    }

    let canonical_path = fs::canonicalize(&cursor).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => ScopedFsError::NotFound,
        _ => ScopedFsError::IoError,
    })?;

    if !canonical_path_is_within_root(&canonical_root, &canonical_path)
        || !canonical_path.starts_with(&canonical_root)
    {
        return Err(ScopedFsError::PathEscapesRoot);
    }

    let final_meta = fs::symlink_metadata(&canonical_path).map_err(|_| ScopedFsError::IoError)?;
    if is_symlink_or_reparse(&final_meta) {
        return Err(ScopedFsError::SymlinkOrReparseForbidden);
    }

    Ok(ScopedPath {
        canonical_root,
        canonical_path,
        relative_path: segments.join("/"),
    })
}

/// Validates and canonicalizes a remote workspace-relative path into slash-separated segments
/// without touching the local filesystem (`P1-07` / `WO-142A`).
pub fn normalize_scoped_relative_path(raw: &str) -> Result<String, ScopedFsError> {
    let segments = validate_and_split_relative_path(raw)?;
    Ok(segments.join("/"))
}

/// Strictly decodes standard padded RFC 4648 base64 without whitespace (`P1-07`).
pub fn decode_standard_base64_strict(input: &str) -> Result<Vec<u8>, String> {
    if input
        .bytes()
        .any(|b| b == b'\n' || b == b'\r' || b.is_ascii_whitespace())
    {
        return Err("base64 payload must not contain whitespace".into());
    }
    BASE64_STANDARD
        .decode(input.as_bytes())
        .map_err(|err| format!("invalid standard base64 payload: {err}"))
}

#[cfg(unix)]
mod unix_fs {
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt as UnixMetadataExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;

    use super::{ScopedFsError, constant_time_eq_ascii, sha256_hex};

    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    #[cfg(target_os = "linux")]
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    #[cfg(target_os = "linux")]
    const RESOLVE_BENEATH: u64 = 0x08;

    fn map_errno(errno: Option<i32>, dir_context: bool) -> ScopedFsError {
        match errno {
            Some(libc::ELOOP) => ScopedFsError::SymlinkOrReparseForbidden,
            Some(libc::EXDEV) => ScopedFsError::PathEscapesRoot,
            Some(libc::ENOENT) => ScopedFsError::NotFound,
            Some(libc::ENOTDIR) => ScopedFsError::NotADirectory,
            Some(libc::EISDIR) if !dir_context => ScopedFsError::NotAFile,
            _ => ScopedFsError::IoError,
        }
    }

    pub fn root_identity_from_meta(meta: &fs::Metadata) -> String {
        let raw = format!("unix-root:{}:{}", meta.dev(), meta.ino());
        format!("osid:{}", sha256_hex(raw.as_bytes()))
    }

    pub fn file_signature_from_meta(meta: &fs::Metadata) -> String {
        format!(
            "u:{}:{}:{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.mtime(),
            meta.mtime_nsec(),
        )
    }

    pub fn open_root_dir(workspace_root: &Path) -> Result<(fs::File, fs::Metadata, String), ScopedFsError> {
        if workspace_root.as_os_str().is_empty() {
            return Err(ScopedFsError::NotFound);
        }
        let root_cstr = CString::new(workspace_root.as_os_str().as_bytes()).map_err(|_| {
            ScopedFsError::InvalidPath {
                code: "nul_byte_forbidden",
                reason: "path must not contain NUL bytes",
            }
        })?;
        let raw_fd = unsafe {
            libc::open(
                root_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            // On some Unix/BSD platforms O_DIRECTORY|O_NOFOLLOW on a symlink may report ENOTDIR.
            if errno == Some(libc::ENOTDIR) {
                let probe = unsafe {
                    libc::open(
                        root_cstr.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if probe >= 0 {
                    let _ = unsafe { OwnedFd::from_raw_fd(probe) };
                } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ELOOP) {
                    return Err(ScopedFsError::SymlinkOrReparseForbidden);
                }
            }
            return Err(map_errno(errno, true));
        }
        let root_file = fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
        let root_meta = root_file.metadata().map_err(|_| ScopedFsError::IoError)?;
        if root_meta.file_type().is_symlink() {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if !root_meta.file_type().is_dir() {
            return Err(ScopedFsError::NotADirectory);
        }
        let root_id = root_identity_from_meta(&root_meta);
        Ok((root_file, root_meta, root_id))
    }

    pub fn open_child_dir(parent: &fs::File, seg: &str) -> Result<fs::File, ScopedFsError> {
        let seg_cstr = CString::new(seg.as_bytes()).map_err(|_| ScopedFsError::InvalidPath {
            code: "nul_byte_forbidden",
            reason: "path must not contain NUL bytes",
        })?;
        let raw_fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                seg_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::ENOTDIR) {
                let probe = unsafe {
                    libc::openat(
                        parent.as_raw_fd(),
                        seg_cstr.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if probe >= 0 {
                    let _ = unsafe { OwnedFd::from_raw_fd(probe) };
                } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ELOOP) {
                    return Err(ScopedFsError::SymlinkOrReparseForbidden);
                }
            }
            return Err(map_errno(errno, true));
        }
        let dir_file = fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
        let meta = dir_file.metadata().map_err(|_| ScopedFsError::IoError)?;
        if meta.file_type().is_symlink() {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if !meta.file_type().is_dir() {
            return Err(ScopedFsError::NotADirectory);
        }
        Ok(dir_file)
    }

    #[cfg(target_os = "linux")]
    fn try_openat2_beneath(
        root_file: &fs::File,
        segments: &[String],
        flags: libc::c_int,
        dir_context: bool,
    ) -> Result<Option<fs::File>, ScopedFsError> {
        let rel_joined = segments.join("/");
        let rel_cstr = CString::new(rel_joined.as_bytes()).map_err(|_| {
            ScopedFsError::InvalidPath {
                code: "nul_byte_forbidden",
                reason: "path must not contain NUL bytes",
            }
        })?;
        let how = OpenHow {
            flags: flags as u64,
            mode: 0,
            resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS,
        };
        let raw_fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root_file.as_raw_fd() as libc::c_long,
                rel_cstr.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if raw_fd >= 0 {
            return Ok(Some(fs::File::from(unsafe {
                OwnedFd::from_raw_fd(raw_fd as libc::c_int)
            })));
        }
        let errno = std::io::Error::last_os_error().raw_os_error();
        if errno == Some(libc::ENOSYS) {
            return Ok(None);
        }
        Err(map_errno(errno, dir_context))
    }

    fn open_leaf_stepwise_from_root(
        root_file: &fs::File,
        segments: &[String],
    ) -> Result<fs::File, ScopedFsError> {
        let mut held_ancestors: Vec<fs::File> = Vec::with_capacity(segments.len().saturating_sub(1));
        for seg in &segments[..segments.len() - 1] {
            let parent = held_ancestors.last().unwrap_or(root_file);
            held_ancestors.push(open_child_dir(parent, seg)?);
        }

        let leaf = &segments[segments.len() - 1];
        let leaf_cstr = CString::new(leaf.as_bytes()).map_err(|_| ScopedFsError::InvalidPath {
            code: "nul_byte_forbidden",
            reason: "path must not contain NUL bytes",
        })?;
        let parent = held_ancestors.last().unwrap_or(root_file);
        let raw_fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                leaf_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error();
            return Err(map_errno(errno, false));
        }
        let file = fs::File::from(unsafe { OwnedFd::from_raw_fd(raw_fd) });
        drop(held_ancestors);
        Ok(file)
    }

    pub fn open_scoped_regular_file(
        workspace_root: &Path,
        segments: &[String],
        expected_root_identity: Option<&str>,
    ) -> Result<(fs::File, String, String, u64), ScopedFsError> {
        let (root_file, root_meta, root_id) = open_root_dir(workspace_root)?;
        if let Some(expected) = expected_root_identity {
            let clean = expected.trim();
            if clean.is_empty() || !constant_time_eq_ascii(clean, &root_id) {
                return Err(ScopedFsError::RootIdentityMismatch);
            }
        }

        #[cfg(target_os = "linux")]
        let (file, used_openat2) = match try_openat2_beneath(
            &root_file,
            segments,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            false,
        )? {
            Some(f) => (f, true),
            None => (open_leaf_stepwise_from_root(&root_file, segments)?, false),
        };
        #[cfg(not(target_os = "linux"))]
        let (file, used_openat2) = (open_leaf_stepwise_from_root(&root_file, segments)?, false);

        let opened_meta = file.metadata().map_err(|_| ScopedFsError::IoError)?;
        if opened_meta.file_type().is_symlink() {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if !opened_meta.file_type().is_file() {
            return Err(ScopedFsError::NotAFile);
        }

        // When `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` is unavailable (ENOSYS or
        // non-Linux Unix), perform a secondary fail-closed re-walk from the pinned `root_file` to
        // verify the opened `(dev, ino)` still resolves beneath the authorized root (`P0-01`).
        if !used_openat2 {
            let verify_file = open_leaf_stepwise_from_root(&root_file, segments)?;
            let verify_meta = verify_file.metadata().map_err(|_| ScopedFsError::IoError)?;
            if verify_meta.file_type().is_symlink() {
                return Err(ScopedFsError::SymlinkOrReparseForbidden);
            }
            if !verify_meta.file_type().is_file() {
                return Err(ScopedFsError::NotAFile);
            }
            if verify_meta.dev() != opened_meta.dev() || verify_meta.ino() != opened_meta.ino() {
                return Err(ScopedFsError::FileChanged);
            }
        }

        // Re-verify the pinned root directory fd identity before handing out the file handle.
        let post_root_meta = root_file.metadata().map_err(|_| ScopedFsError::IoError)?;
        if post_root_meta.dev() != root_meta.dev() || post_root_meta.ino() != root_meta.ino() {
            return Err(ScopedFsError::RootIdentityMismatch);
        }

        let sig = file_signature_from_meta(&opened_meta);
        Ok((file, root_id, sig, opened_meta.len()))
    }

    pub fn verify_scoped_dir(workspace_root: &Path, segments: &[String]) -> Result<(), ScopedFsError> {
        let (root_file, _, _) = open_root_dir(workspace_root)?;
        if segments.is_empty() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if let Some(dir_file) = try_openat2_beneath(
            &root_file,
            segments,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            true,
        )? {
            let meta = dir_file.metadata().map_err(|_| ScopedFsError::IoError)?;
            if meta.file_type().is_symlink() {
                return Err(ScopedFsError::SymlinkOrReparseForbidden);
            }
            if !meta.file_type().is_dir() {
                return Err(ScopedFsError::NotADirectory);
            }
            return Ok(());
        }
        let mut held_ancestors: Vec<fs::File> = Vec::with_capacity(segments.len());
        for seg in segments {
            let parent = held_ancestors.last().unwrap_or(&root_file);
            held_ancestors.push(open_child_dir(parent, seg)?);
        }
        Ok(())
    }

    pub fn file_handle_identity(file: &fs::File) -> Result<(String, u64), ScopedFsError> {
        let meta = file.metadata().map_err(|_| ScopedFsError::IoError)?;
        if meta.file_type().is_symlink() {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if !meta.file_type().is_file() {
            return Err(ScopedFsError::NotAFile);
        }
        Ok((file_signature_from_meta(&meta), meta.len()))
    }
}

#[cfg(windows)]
mod win_fs {
    use std::ffi::c_void;
    use std::fs;
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use super::{ScopedFsError, constant_time_eq_ascii, sha256_hex};

    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_DEVICE: u32 = 0x0000_0040;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    const FILE_READ_DATA: u32 = 0x0000_0001;
    const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const FILE_TRAVERSE: u32 = 0x0000_0020;
    const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const SYNCHRONIZE: u32 = 0x0010_0000;

    /// Directory share mask omitting `FILE_SHARE_DELETE` (`0x4`) so the Windows kernel blocks
    /// concurrent rename/move/deletion of the root and every held ancestor directory (`P0-01`).
    const FILE_SHARE_READ_WRITE: u32 = 0x0000_0001 | 0x0000_0002;
    const FILE_SHARE_ALL: u32 = FILE_SHARE_READ_WRITE | 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    const FILE_TYPE_DISK: u32 = 0x0001;
    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x0000_4000;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;
    const ERROR_DIRECTORY: u32 = 267;

    const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
    const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
    const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
    const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
    const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103;
    const STATUS_REPARSE_POINT_NOT_RESOLVED: u32 = 0xC000_0280;
    const STATUS_STOPPED_ON_SYMLINK: u32 = 0x8000_002D;

    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    pub struct FileTime {
        pub dw_low_date_time: u32,
        pub dw_high_date_time: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    pub struct ByHandleFileInformation {
        pub dw_file_attributes: u32,
        pub ft_creation_time: FileTime,
        pub ft_last_access_time: FileTime,
        pub ft_last_write_time: FileTime,
        pub dw_volume_serial_number: u32,
        pub n_file_size_high: u32,
        pub n_file_size_low: u32,
        pub n_number_of_links: u32,
        pub n_file_index_high: u32,
        pub n_file_index_low: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct ObjectAttributes {
        length: u32,
        root_directory: *mut c_void,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct IoStatusBlock {
        status_or_pointer: usize,
        information: usize,
    }

    type NtOpenFileFn = unsafe extern "system" fn(
        file_handle: *mut *mut c_void,
        desired_access: u32,
        object_attributes: *const ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        share_access: u32,
        open_options: u32,
    ) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandle(
            h_file: *mut c_void,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn GetFileType(h_file: *mut c_void) -> u32;
        fn GetLastError() -> u32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    }

    fn load_nt_open_file() -> Option<NtOpenFileFn> {
        static CACHE: OnceLock<Option<NtOpenFileFn>> = OnceLock::new();
        *CACHE.get_or_init(|| {
            let ntdll_wide: [u16; 10] = [
                b'n' as u16,
                b't' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            let h_mod = unsafe { GetModuleHandleW(ntdll_wide.as_ptr()) };
            if h_mod.is_null() {
                return None;
            }
            let proc = unsafe { GetProcAddress(h_mod, c"NtOpenFile".as_ptr().cast::<u8>()) };
            if proc.is_null() {
                return None;
            }
            Some(unsafe { std::mem::transmute::<*const c_void, NtOpenFileFn>(proc) })
        })
    }

    fn get_file_info_raw(raw_handle: *mut c_void) -> Result<ByHandleFileInformation, ScopedFsError> {
        let mut info = MaybeUninit::<ByHandleFileInformation>::zeroed();
        let ok = unsafe { GetFileInformationByHandle(raw_handle, info.as_mut_ptr()) };
        if ok == 0 {
            return Err(ScopedFsError::IoError);
        }
        let info = unsafe { info.assume_init() };
        if info.dw_volume_serial_number == 0
            && info.n_file_index_high == 0
            && info.n_file_index_low == 0
        {
            return Err(ScopedFsError::IoError);
        }
        Ok(info)
    }

    fn file_size_from_info(info: &ByHandleFileInformation) -> u64 {
        ((info.n_file_size_high as u64) << 32) | (info.n_file_size_low as u64)
    }

    fn filetime_u64(ft: FileTime) -> u64 {
        ((ft.dw_high_date_time as u64) << 32) | (ft.dw_low_date_time as u64)
    }

    pub fn root_identity_from_info(info: &ByHandleFileInformation) -> String {
        let raw = format!(
            "win-root:{:08x}:{:08x}:{:08x}",
            info.dw_volume_serial_number, info.n_file_index_high, info.n_file_index_low
        );
        format!("osid:{}", sha256_hex(raw.as_bytes()))
    }

    pub fn file_signature_from_info(info: &ByHandleFileInformation) -> String {
        format!(
            "w:{:08x}:{:08x}:{:08x}:{}:{}:{}",
            info.dw_volume_serial_number,
            info.n_file_index_high,
            info.n_file_index_low,
            file_size_from_info(info),
            filetime_u64(info.ft_creation_time),
            filetime_u64(info.ft_last_write_time),
        )
    }

    pub fn open_root_dir(
        workspace_root: &Path,
    ) -> Result<(OwnedHandle, ByHandleFileInformation, String), ScopedFsError> {
        if workspace_root.as_os_str().is_empty() {
            return Err(ScopedFsError::NotFound);
        }
        let mut wide: Vec<u16> = workspace_root.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(ScopedFsError::InvalidPath {
                code: "nul_byte_forbidden",
                reason: "path must not contain NUL bytes",
            });
        }
        wide.push(0);

        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            return Err(match err {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => ScopedFsError::NotFound,
                ERROR_DIRECTORY => ScopedFsError::NotADirectory,
                _ => ScopedFsError::IoError,
            });
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let info = get_file_info_raw(handle.as_raw_handle())?;
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(ScopedFsError::NotADirectory);
        }
        let root_id = root_identity_from_info(&info);
        Ok((handle, info, root_id))
    }

    fn nt_open_child_relative(
        parent: &OwnedHandle,
        segment: &str,
        desired_access: u32,
        share_access: u32,
        extra_options: u32,
    ) -> Result<OwnedHandle, ScopedFsError> {
        let nt_open_file = load_nt_open_file().ok_or(ScopedFsError::IoError)?;
        let units: Vec<u16> = segment.encode_utf16().collect();
        if units.is_empty() || units.contains(&0) {
            return Err(ScopedFsError::InvalidPath {
                code: "invalid_path",
                reason: "invalid path segment",
            });
        }
        let byte_len = u16::try_from(units.len().saturating_mul(2)).map_err(|_| {
            ScopedFsError::InvalidPath {
                code: "path_too_long",
                reason: "path segment exceeds maximum UTF-16 length",
            }
        })?;
        let unicode = UnicodeString {
            length: byte_len,
            maximum_length: byte_len,
            buffer: units.as_ptr(),
        };
        let obj_attr = ObjectAttributes {
            length: size_of::<ObjectAttributes>() as u32,
            root_directory: parent.as_raw_handle(),
            object_name: &unicode,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: null_mut(),
            security_quality_of_service: null_mut(),
        };
        let mut raw_handle: *mut c_void = null_mut();
        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let status = unsafe {
            nt_open_file(
                &mut raw_handle,
                desired_access,
                &obj_attr,
                &mut iosb,
                share_access,
                FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | extra_options,
            )
        };
        if status < 0 {
            return Err(match status as u32 {
                STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => {
                    ScopedFsError::NotFound
                }
                STATUS_NOT_A_DIRECTORY => ScopedFsError::NotADirectory,
                STATUS_FILE_IS_A_DIRECTORY => ScopedFsError::NotAFile,
                STATUS_REPARSE_POINT_NOT_RESOLVED | STATUS_STOPPED_ON_SYMLINK => {
                    ScopedFsError::SymlinkOrReparseForbidden
                }
                STATUS_OBJECT_NAME_INVALID => ScopedFsError::InvalidPath {
                    code: "invalid_path",
                    reason: "invalid path segment",
                },
                _ => ScopedFsError::IoError,
            });
        }
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            return Err(ScopedFsError::IoError);
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(raw_handle) })
    }

    fn open_child_dir(parent: &OwnedHandle, seg: &str) -> Result<OwnedHandle, ScopedFsError> {
        let handle = nt_open_child_relative(
            parent,
            seg,
            FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ_WRITE,
            FILE_OPEN_FOR_BACKUP_INTENT,
        )?;
        let info = get_file_info_raw(handle.as_raw_handle())?;
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(ScopedFsError::NotADirectory);
        }
        Ok(handle)
    }

    fn open_scoped_regular_file_inner<F>(
        workspace_root: &Path,
        segments: &[String],
        expected_root_identity: Option<&str>,
        after_ancestors_hook: F,
    ) -> Result<(fs::File, String, String, u64), ScopedFsError>
    where
        F: FnOnce(),
    {
        let (root_handle, root_info, root_id) = open_root_dir(workspace_root)?;
        if let Some(expected) = expected_root_identity {
            let clean = expected.trim();
            if clean.is_empty() || !constant_time_eq_ascii(clean, &root_id) {
                return Err(ScopedFsError::RootIdentityMismatch);
            }
        }

        // Hold EVERY directory handle from root through the leaf's parent simultaneously (all
        // opened without `FILE_SHARE_DELETE`) until the leaf open and root identity re-check
        // complete, preventing concurrent directory moves/renames out of the workspace (`P0-01`).
        let mut held_ancestors: Vec<OwnedHandle> = Vec::with_capacity(segments.len());
        held_ancestors.push(root_handle);
        for seg in &segments[..segments.len() - 1] {
            let parent = held_ancestors.last().expect("root handle held");
            held_ancestors.push(open_child_dir(parent, seg)?);
        }

        after_ancestors_hook();

        let leaf = &segments[segments.len() - 1];
        let parent = held_ancestors.last().expect("parent handle held");
        let file_handle = nt_open_child_relative(
            parent,
            leaf,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_ALL,
            0,
        )?;
        let file_info = get_file_info_raw(file_handle.as_raw_handle())?;
        if (file_info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if (file_info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0
            || (file_info.dw_file_attributes & FILE_ATTRIBUTE_DEVICE) != 0
        {
            return Err(ScopedFsError::NotAFile);
        }
        let file_type = unsafe { GetFileType(file_handle.as_raw_handle()) };
        if file_type != FILE_TYPE_DISK {
            return Err(ScopedFsError::NotAFile);
        }

        // Re-verify the pinned root directory handle identity while all ancestors are still held.
        let post_root_info = get_file_info_raw(held_ancestors[0].as_raw_handle())?;
        if post_root_info.dw_volume_serial_number != root_info.dw_volume_serial_number
            || post_root_info.n_file_index_high != root_info.n_file_index_high
            || post_root_info.n_file_index_low != root_info.n_file_index_low
        {
            return Err(ScopedFsError::RootIdentityMismatch);
        }
        drop(held_ancestors);

        let sig = file_signature_from_info(&file_info);
        let file_len = file_size_from_info(&file_info);
        let file = fs::File::from(file_handle);
        Ok((file, root_id, sig, file_len))
    }

    pub fn open_scoped_regular_file(
        workspace_root: &Path,
        segments: &[String],
        expected_root_identity: Option<&str>,
    ) -> Result<(fs::File, String, String, u64), ScopedFsError> {
        open_scoped_regular_file_inner(workspace_root, segments, expected_root_identity, || {})
    }

    #[cfg(test)]
    pub fn open_scoped_regular_file_with_hook<F>(
        workspace_root: &Path,
        segments: &[String],
        expected_root_identity: Option<&str>,
        after_ancestors_hook: F,
    ) -> Result<(fs::File, String, String, u64), ScopedFsError>
    where
        F: FnOnce(),
    {
        open_scoped_regular_file_inner(
            workspace_root,
            segments,
            expected_root_identity,
            after_ancestors_hook,
        )
    }

    pub fn verify_scoped_dir(workspace_root: &Path, segments: &[String]) -> Result<(), ScopedFsError> {
        let (root_handle, _, _) = open_root_dir(workspace_root)?;
        let mut held_ancestors: Vec<OwnedHandle> = Vec::with_capacity(segments.len() + 1);
        held_ancestors.push(root_handle);
        for seg in segments {
            let parent = held_ancestors.last().expect("root handle held");
            held_ancestors.push(open_child_dir(parent, seg)?);
        }
        drop(held_ancestors);
        Ok(())
    }

    pub fn file_handle_identity(file: &fs::File) -> Result<(String, u64), ScopedFsError> {
        let info = get_file_info_raw(file.as_raw_handle())?;
        if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(ScopedFsError::SymlinkOrReparseForbidden);
        }
        if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0
            || (info.dw_file_attributes & FILE_ATTRIBUTE_DEVICE) != 0
        {
            return Err(ScopedFsError::NotAFile);
        }
        let file_type = unsafe { GetFileType(file.as_raw_handle()) };
        if file_type != FILE_TYPE_DISK {
            return Err(ScopedFsError::NotAFile);
        }
        Ok((file_signature_from_info(&info), file_size_from_info(&info)))
    }
}

/// Computes the genuine OS handle-backed identity digest of `workspace_root` (`P0-01`):
/// - Unix: `(dev, ino)` from an `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` root fd.
/// - Windows: `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)` from a
///   `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` root handle via
///   `GetFileInformationByHandle`.
///
/// Fails closed whenever the root is missing, a symlink/reparse point, not a directory, or its
/// underlying OS identity cannot be verified.
pub fn compute_workspace_root_identity(workspace_root: &Path) -> Result<String, ScopedFsError> {
    #[cfg(unix)]
    {
        let (_, _, root_id) = unix_fs::open_root_dir(workspace_root)?;
        Ok(root_id)
    }
    #[cfg(windows)]
    {
        let (_, _, root_id) = win_fs::open_root_dir(workspace_root)?;
        Ok(root_id)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = workspace_root;
        Err(ScopedFsError::IoError)
    }
}

fn file_handle_identity_signature(file: &fs::File) -> Result<(String, u64), ScopedFsError> {
    #[cfg(unix)]
    {
        unix_fs::file_handle_identity(file)
    }
    #[cfg(windows)]
    {
        win_fs::file_handle_identity(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Err(ScopedFsError::IoError)
    }
}

fn compute_file_revision_token(
    grant_id: &str,
    grant_version: i64,
    root_identity: &str,
    canonical_relative_path: &str,
    file_sig: &str,
) -> String {
    let material = format!(
        "rev1|{grant_id}|{grant_version}|{root_identity}|{canonical_relative_path}|{file_sig}"
    );
    format!("rev1:{}", &sha256_hex(material.as_bytes())[..40])
}

/// Hardened regular-file open confined strictly to `workspace_root` with zero ancestor TOCTOU:
/// - Opens `workspace_root` directly without following symlinks/reparse points and verifies its
///   real OS identity against `expected_root_identity` (when provided).
/// - Walks every intermediate directory segment relative to the already-open parent handle/fd
///   (`openat + O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` on Unix; `NtOpenFile(RootDirectory) +
///   FILE_OPEN_REPARSE_POINT + GetFileInformationByHandle` on Windows).
/// - Opens the final leaf relative to the verified parent handle/fd without following symlinks or
///   reparse points and confirms it is a regular disk file.
fn open_scoped_regular_file_verified(
    workspace_root: &Path,
    relative_path: &str,
    expected_root_identity: Option<&str>,
) -> Result<(String, fs::File, String, String, u64), ScopedFsError> {
    if relative_path.is_empty() || relative_path == "." {
        return Err(ScopedFsError::NotAFile);
    }
    let segments = validate_and_split_relative_path(relative_path)?;
    if segments.is_empty() {
        return Err(ScopedFsError::NotAFile);
    }
    let normalized_rel = segments.join("/");

    #[cfg(unix)]
    {
        let (file, root_id, sig, len) =
            unix_fs::open_scoped_regular_file(workspace_root, &segments, expected_root_identity)?;
        Ok((normalized_rel, file, root_id, sig, len))
    }
    #[cfg(windows)]
    {
        let (file, root_id, sig, len) =
            win_fs::open_scoped_regular_file(workspace_root, &segments, expected_root_identity)?;
        Ok((normalized_rel, file, root_id, sig, len))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (workspace_root, expected_root_identity, normalized_rel);
        Err(ScopedFsError::IoError)
    }
}

fn verify_scoped_dir_handles(workspace_root: &Path, segments: &[String]) -> Result<(), ScopedFsError> {
    #[cfg(unix)]
    {
        unix_fs::verify_scoped_dir(workspace_root, segments)
    }
    #[cfg(windows)]
    {
        win_fs::verify_scoped_dir(workspace_root, segments)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (workspace_root, segments);
        Err(ScopedFsError::IoError)
    }
}

/// Sniffs a conservative `mime_hint` using strict magic-byte validation for renderable binary
/// formats (`image/png`, `image/jpeg`, `image/webp`, `application/pdf`, `image/gif`) and safe
/// text/HTML/Markdown checks (`WO-142A`, Section 5.2 #5).
pub fn sniff_mime_hint(relative_path: &str, head_bytes: &[u8], total_bytes: u64) -> &'static str {
    // 1. Magic-byte verification for supported binary formats.
    if head_bytes.len() >= 8 && head_bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
    {
        return "image/png";
    }
    if head_bytes.len() >= 3 && head_bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return "image/jpeg";
    }
    if head_bytes.len() >= 12 && &head_bytes[..4] == b"RIFF" && &head_bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if head_bytes.len() >= 5 && &head_bytes[..5] == b"%PDF-" {
        return "application/pdf";
    }
    if head_bytes.len() >= 6 && (&head_bytes[..6] == b"GIF87a" || &head_bytes[..6] == b"GIF89a") {
        return "image/gif";
    }

    let ext = Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    // 2. Reject spoofed binary extensions whose magic bytes failed, as well as SVG / archives /
    //    executables (Section 5.2 #5 -> default to `application/octet-stream`).
    if let Some(ref e) = ext
        && matches!(
            e.as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "pdf"
                | "gif"
                | "svg"
                | "svgz"
                | "zip"
                | "tar"
                | "gz"
                | "tgz"
                | "bz2"
                | "xz"
                | "7z"
                | "rar"
                | "zst"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "apk"
                | "jar"
                | "wasm"
                | "bin"
                | "dat"
                | "db"
                | "sqlite"
                | "sqlite3"
        )
    {
        return "application/octet-stream";
    }

    if crate::model::files::looks_like_binary_bytes(head_bytes) {
        return "application/octet-stream";
    }

    let is_valid_utf8_head = is_valid_utf8_prefix(head_bytes);
    if !is_valid_utf8_head {
        return "application/octet-stream";
    }

    // 3. HTML requires `.html`/`.htm` extension, <= 512 KiB size, valid UTF-8, and recognizable
    //    HTML document markers (Section 5.2 #5).
    if matches!(ext.as_deref(), Some("html" | "htm")) {
        if total_bytes <= MAX_HTML_PREVIEW_BYTES
            && let Ok(head_str) = decode_utf8_prefix_str(head_bytes)
        {
            let lower = head_str.to_ascii_lowercase();
            let has_html_marker = lower.contains("<!doctype html")
                || lower.contains("<html")
                || lower.contains("<head")
                || lower.contains("<body")
                || lower.contains("<div")
                || lower.contains("<p>")
                || lower.contains("<h1")
                || lower.contains("<section")
                || lower.contains("<main")
                || lower.contains("<article")
                || lower.contains("<table");
            if has_html_marker {
                return "text/html";
            }
        }
        return "text/plain";
    }

    // 4. Text, Markdown, JSON, and source code whitelist.
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("csv") => "text/csv",
        Some("css") => "text/css",
        Some("js" | "mjs" | "cjs") => "text/javascript",
        Some(
            "txt" | "rs" | "kt" | "kts" | "java" | "py" | "ts" | "tsx" | "jsx" | "toml" | "yaml"
            | "yml" | "ini" | "cfg" | "conf" | "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd"
            | "sql" | "go" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "swift" | "rb" | "php"
            | "gradle" | "properties" | "log" | "env" | "gitignore" | "lock" | "proto" | "graphql",
        ) => "text/plain",
        None => "text/plain",
        Some(_) => {
            if total_bytes == 0 {
                "text/plain"
            } else {
                "application/octet-stream"
            }
        }
    }
}

fn is_valid_utf8_prefix(bytes: &[u8]) -> bool {
    decode_utf8_prefix_str(bytes).is_ok()
}

fn decode_utf8_prefix_str(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(err) => {
            // Allow an incomplete trailing UTF-8 sequence ONLY at the end of a truncated probe.
            if err.error_len().is_none() && bytes.len() == MIME_HEAD_PROBE_BYTES {
                std::str::from_utf8(&bytes[..err.valid_up_to()])
            } else {
                Err(err)
            }
        }
    }
}

/// Reads one bounded binary chunk (<= 192 KiB) from a workspace-confined regular file with
/// streaming SHA-256 verification on `offset == 0`, strict 16 MiB total cap, revision checking,
/// and magic-byte MIME sniffing (`WO-142A`, Section 5.2 & 5.3).
pub fn read_scoped_file_chunk(
    req: &ScopedFileChunkRequest<'_>,
) -> Result<ScopedFileChunkRead, ScopedFsError> {
    if req.length == 0 || req.length > MAX_REMOTE_FILE_CHUNK_BYTES {
        return Err(ScopedFsError::InvalidRange {
            reason: "chunk length must be between 1 and 196608 bytes",
        });
    }
    if req.offset > req.max_total_bytes {
        return Err(ScopedFsError::InvalidRange {
            reason: "offset exceeds maximum allowed file size",
        });
    }
    if req.offset.checked_add(req.length as u64).is_none() {
        return Err(ScopedFsError::InvalidRange {
            reason: "offset + length overflow",
        });
    }
    let clean_expected_rev = req
        .expected_revision
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if req.offset > 0 && clean_expected_rev.is_none() {
        return Err(ScopedFsError::InvalidRange {
            reason: "non-zero offset requires expected_revision",
        });
    }

    if req.root_identity.trim().is_empty() {
        return Err(ScopedFsError::RootIdentityMismatch);
    }

    let (normalized_rel, mut file, verified_root_id, file_sig, total_bytes) =
        open_scoped_regular_file_verified(
            req.workspace_root,
            req.relative_path,
            Some(req.root_identity),
        )?;
    if total_bytes > req.max_total_bytes {
        return Err(ScopedFsError::TooLarge {
            max_bytes: req.max_total_bytes as usize,
        });
    }
    let revision = compute_file_revision_token(
        req.grant_id,
        req.grant_version,
        &verified_root_id,
        &normalized_rel,
        &file_sig,
    );
    if let Some(expected) = clean_expected_rev
        && !constant_time_eq_ascii(expected, &revision)
    {
        return Err(ScopedFsError::FileChanged);
    }
    if req.offset > total_bytes {
        return Err(ScopedFsError::InvalidRange {
            reason: "offset exceeds file total_bytes",
        });
    }

    if req.offset == 0 {
        let target_chunk_len = (total_bytes as usize).min(req.length);
        let mut chunk_bytes = Vec::with_capacity(target_chunk_len);
        let mut head_probe = Vec::with_capacity((total_bytes as usize).min(MIME_HEAD_PROBE_BYTES));
        let mut hash_ctx = Sha256Context::new(&SHA256);
        let mut buf = vec![0u8; CHUNK_HASH_STREAM_BUF_BYTES];
        let mut streamed: u64 = 0;

        loop {
            let n = file.read(&mut buf).map_err(|_| ScopedFsError::IoError)?;
            if n == 0 {
                break;
            }
            streamed = streamed.saturating_add(n as u64);
            if streamed > req.max_total_bytes {
                return Err(ScopedFsError::TooLarge {
                    max_bytes: req.max_total_bytes as usize,
                });
            }
            let slice = &buf[..n];
            hash_ctx.update(slice);
            if chunk_bytes.len() < target_chunk_len {
                let need = target_chunk_len - chunk_bytes.len();
                chunk_bytes.extend_from_slice(&slice[..need.min(n)]);
            }
            if head_probe.len() < MIME_HEAD_PROBE_BYTES {
                let need = MIME_HEAD_PROBE_BYTES - head_probe.len();
                head_probe.extend_from_slice(&slice[..need.min(n)]);
            }
        }

        let (post_sig, post_len) = file_handle_identity_signature(&file)?;
        let post_revision = compute_file_revision_token(
            req.grant_id,
            req.grant_version,
            &verified_root_id,
            &normalized_rel,
            &post_sig,
        );
        if post_len != total_bytes
            || streamed != total_bytes
            || chunk_bytes.len() != target_chunk_len
            || !constant_time_eq_ascii(&post_revision, &revision)
        {
            return Err(ScopedFsError::FileChanged);
        }

        let content_sha256 = Some(encode_lower_hex(hash_ctx.finish().as_ref()));
        let mime_hint = sniff_mime_hint(&normalized_rel, &head_probe, total_bytes).to_string();
        let eof = (chunk_bytes.len() as u64) == total_bytes;

        return Ok(ScopedFileChunkRead {
            relative_path: normalized_rel,
            revision,
            offset: 0,
            bytes: chunk_bytes,
            total_bytes,
            eof,
            mime_hint,
            content_sha256,
        });
    }

    // Subsequent chunk (`offset > 0`): probe header for consistent `mime_hint`, seek to `offset`,
    // and read the bounded chunk slice.
    let head_want = (total_bytes as usize).min(MIME_HEAD_PROBE_BYTES);
    let mut head_probe = vec![0u8; head_want];
    let mut head_read = 0usize;
    while head_read < head_want {
        let n = file
            .read(&mut head_probe[head_read..])
            .map_err(|_| ScopedFsError::IoError)?;
        if n == 0 {
            return Err(ScopedFsError::FileChanged);
        }
        head_read += n;
    }

    file.seek(SeekFrom::Start(req.offset))
        .map_err(|_| ScopedFsError::IoError)?;
    let remaining = total_bytes - req.offset;
    let want = (remaining as usize).min(req.length);
    let mut chunk_bytes = vec![0u8; want];
    let mut filled = 0usize;
    while filled < want {
        let n = file
            .read(&mut chunk_bytes[filled..])
            .map_err(|_| ScopedFsError::IoError)?;
        if n == 0 {
            return Err(ScopedFsError::FileChanged);
        }
        filled += n;
    }

    let (post_sig, post_len) = file_handle_identity_signature(&file)?;
    let post_revision = compute_file_revision_token(
        req.grant_id,
        req.grant_version,
        &verified_root_id,
        &normalized_rel,
        &post_sig,
    );
    if post_len != total_bytes || !constant_time_eq_ascii(&post_revision, &revision) {
        return Err(ScopedFsError::FileChanged);
    }

    let mime_hint = sniff_mime_hint(&normalized_rel, &head_probe, total_bytes).to_string();
    let eof = req.offset + (chunk_bytes.len() as u64) == total_bytes;

    Ok(ScopedFileChunkRead {
        relative_path: normalized_rel,
        revision,
        offset: req.offset,
        bytes: chunk_bytes,
        total_bytes,
        eof,
        mime_hint,
        content_sha256: None,
    })
}

/// Reads up to `max_bytes` from a workspace-confined regular file without ever following symlinks
/// or exposing host paths in error messages.
pub fn read_scoped_file_bounded(
    workspace_root: &Path,
    relative_path: &str,
    max_bytes: usize,
) -> Result<ScopedFileRead, ScopedFsError> {
    let (normalized_rel, file, _, _, total_bytes) =
        open_scoped_regular_file_verified(workspace_root, relative_path, None)?;

    let read_cap = max_bytes.saturating_add(1);
    let mut buf = Vec::with_capacity(read_cap.min(64 * 1024));
    file.take(read_cap as u64)
        .read_to_end(&mut buf)
        .map_err(|_| ScopedFsError::IoError)?;

    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }

    Ok(ScopedFileRead {
        relative_path: normalized_rel,
        bytes: buf,
        total_bytes,
        truncated,
    })
}

/// Lists direct children of a workspace-confined directory (non-recursive), automatically skipping
/// symlinks and Windows reparse points.
pub fn list_scoped_dir_entries(
    workspace_root: &Path,
    relative_path: &str,
    max_entries: usize,
) -> Result<ScopedDirListing, ScopedFsError> {
    let segments = validate_and_split_relative_path(relative_path)?;
    verify_scoped_dir_handles(workspace_root, &segments)?;
    let scoped = resolve_scoped_workspace_path(workspace_root, relative_path)?;
    let meta = fs::symlink_metadata(scoped.canonical_path()).map_err(|_| ScopedFsError::IoError)?;
    if is_symlink_or_reparse(&meta) {
        return Err(ScopedFsError::SymlinkOrReparseForbidden);
    }
    if !meta.file_type().is_dir() {
        return Err(ScopedFsError::NotADirectory);
    }

    let read_dir = fs::read_dir(scoped.canonical_path()).map_err(|_| ScopedFsError::IoError)?;
    let mut entries = Vec::new();
    for item in read_dir {
        let Ok(entry) = item else {
            continue;
        };
        let Ok(child_meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_symlink_or_reparse(&child_meta) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.is_empty() || is_windows_reserved_device_name(&name) {
            continue;
        }
        let child_rel = if scoped.relative_path().is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", scoped.relative_path())
        };
        if child_meta.file_type().is_dir() {
            entries.push(ScopedDirEntry {
                name,
                relative_path: child_rel,
                is_dir: true,
                size_bytes: None,
            });
        } else if child_meta.file_type().is_file() {
            entries.push(ScopedDirEntry {
                name,
                relative_path: child_rel,
                is_dir: false,
                size_bytes: Some(child_meta.len()),
            });
        }
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });

    let truncated = entries.len() > max_entries;
    if truncated {
        entries.truncate(max_entries);
    }

    Ok(ScopedDirListing {
        relative_path: scoped.relative_path().to_string(),
        entries,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wo_119a_scoped_fs_rejects_all_malicious_path_syntaxes_without_leaking_root() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "wb-scoped-fs-unit-{}-{now}",
            std::process::id()
        ));
        let root = base.join("ws");
        let sibling = base.join("ws-secret");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        fs::write(root.join("src").join("main.rs"), b"fn main() {}\n").unwrap();
        fs::write(sibling.join("top_secret.txt"), b"SECRET").unwrap();

        let root_str = root.to_string_lossy().to_string();
        let base_str = base.to_string_lossy().to_string();

        // Valid relative read & dir listing succeed.
        let resolved = resolve_scoped_workspace_path(&root, "src/main.rs").expect("valid path");
        assert_eq!(resolved.relative_path(), "src/main.rs");
        let read = read_scoped_file_bounded(&root, "src/main.rs", 6).expect("bounded read");
        assert_eq!(read.bytes, b"fn mai");
        assert!(read.truncated);
        let listing = list_scoped_dir_entries(&root, "", 50).expect("list root");
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "src");

        // Adversarial inputs MUST all be rejected and NEVER leak host paths.
        let bad_paths = [
            "/etc/passwd",
            r"\Windows\System32",
            r"C:\Windows\System32",
            "C:foo.txt",
            "src/../../ws-secret/top_secret.txt",
            "../ws-secret/top_secret.txt",
            "..",
            r"\\server\share\secret.txt",
            r"\\?\C:\secret.txt",
            r"\\.\PhysicalDrive0",
            "src/main.rs:hidden_stream",
            "CON",
            "prn.txt",
            "AUX",
            "nul.rs",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.dat",
            "src/main.rs\0.txt",
            "src/trailing_dot.",
            "src/trailing_space ",
        ];
        for bad in bad_paths {
            let err = resolve_scoped_workspace_path(&root, bad)
                .expect_err(&format!("path '{bad}' must be rejected"));
            let msg = err.remote_message();
            assert!(
                !msg.contains(&root_str) && !msg.contains(&base_str),
                "error for '{bad}' leaked host path: {msg}"
            );
        }

        // Direct component containment check explicitly rejects sibling prefix `/ws-secret`.
        let canon_root = fs::canonicalize(&root).unwrap();
        let canon_sibling = fs::canonicalize(sibling.join("top_secret.txt")).unwrap();
        assert!(!canonical_path_is_within_root(&canon_root, &canon_sibling));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn wo_142a_p0_01_root_swap_ancestor_swap_junction_symlink_and_file_identity_change() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "wb-scoped-fs-p001-{}-{now}",
            std::process::id()
        ));
        let root = base.join("ws");
        let outside = base.join("outside-secret");
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"OUTSIDE_SECRET_DATA").unwrap();

        let payload_v1 = vec![0x41_u8; 4096];
        let payload_v2 = vec![0x42_u8; 4096]; // Identical byte length!
        fs::write(root.join("docs").join("report.bin"), &payload_v1).unwrap();

        let root_id_v1 =
            compute_workspace_root_identity(&root).expect("compute real OS root identity");
        assert!(root_id_v1.starts_with("osid:"));

        // 1. Valid chunk 0 read succeeds with matching real OS root identity.
        let c0 = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/report.bin",
            offset: 0,
            length: 1024,
            expected_revision: None,
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect("chunk 0 succeeds");
        assert_eq!(c0.bytes, &payload_v1[..1024]);
        assert!(!c0.eof);

        // 2. Empty or tampered root identity is strictly rejected (fail-closed).
        for bad_root in ["", "deadbeef"] {
            let err = read_scoped_file_chunk(&ScopedFileChunkRequest {
                workspace_root: &root,
                relative_path: "docs/report.bin",
                offset: 0,
                length: 1024,
                expected_revision: None,
                max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
                grant_id: "pgr-1",
                grant_version: 1,
                root_identity: bad_root,
            })
            .expect_err("invalid root_identity must fail");
            assert_eq!(err, ScopedFsError::RootIdentityMismatch);
        }

        // 3. Same-size file replacement changes OS file identity (inode / MFT file index) and
        //    forces `409 FileChanged` on chunk 1 even when file size is identical.
        let target_file = root.join("docs").join("report.bin");
        let staged_file = root.join("docs").join("report.bin.new");
        fs::write(&staged_file, &payload_v2).unwrap();
        fs::remove_file(&target_file).unwrap();
        fs::rename(&staged_file, &target_file).unwrap();
        let changed_err = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/report.bin",
            offset: 1024,
            length: 1024,
            expected_revision: Some(&c0.revision),
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect_err("replaced same-size file must fail with FileChanged");
        assert_eq!(changed_err, ScopedFsError::FileChanged);

        // 4. Replacing ancestor directory `docs` with a new directory containing a same-size file
        //    also changes file identity and invalidates prior revision.
        let c0_v2 = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/report.bin",
            offset: 0,
            length: 1024,
            expected_revision: None,
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect("chunk 0 v2");
        let docs_old = base.join("docs-old");
        fs::rename(root.join("docs"), &docs_old).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs").join("report.bin"), &payload_v2).unwrap();
        let ancestor_swap_err = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/report.bin",
            offset: 1024,
            length: 1024,
            expected_revision: Some(&c0_v2.revision),
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect_err("swapped ancestor directory must invalidate revision");
        assert_eq!(ancestor_swap_err, ScopedFsError::FileChanged);

        // 5. Replacing ancestor directory `docs` with a symlink (Unix) or NTFS junction (Windows)
        //    pointing outside the workspace MUST be rejected with `SymlinkOrReparseForbidden`.
        fs::remove_dir_all(root.join("docs")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("docs")).expect("create unix symlink");
        #[cfg(windows)]
        {
            let link_path = root.join("docs");
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(&link_path)
                .arg(&outside)
                .status()
                .expect("invoke mklink /J for ancestor junction");
            assert!(status.success(), "mklink /J must succeed without admin");
        }
        let link_chunk_err = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/secret.txt",
            offset: 0,
            length: 64,
            expected_revision: None,
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect_err("symlink/junction ancestor must be rejected");
        assert_eq!(link_chunk_err, ScopedFsError::SymlinkOrReparseForbidden);
        assert_eq!(
            read_scoped_file_bounded(&root, "docs/secret.txt", 64).unwrap_err(),
            ScopedFsError::SymlinkOrReparseForbidden
        );
        assert_eq!(
            list_scoped_dir_entries(&root, "docs", 10).unwrap_err(),
            ScopedFsError::SymlinkOrReparseForbidden
        );

        // Remove the junction/symlink before swapping root.
        #[cfg(unix)]
        fs::remove_file(root.join("docs")).unwrap();
        #[cfg(windows)]
        fs::remove_dir(root.join("docs")).unwrap();

        // 6. Replacing workspace root directory at the exact same path changes real OS root identity
        //    and MUST fail closed against the previously authorized `root_id_v1`.
        let root_backup = base.join("ws-old");
        fs::rename(&root, &root_backup).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs").join("report.bin"), &payload_v1).unwrap();
        let root_id_v2 =
            compute_workspace_root_identity(&root).expect("compute replaced root identity");
        assert_ne!(
            root_id_v1, root_id_v2,
            "replaced root directory at the same path must have a distinct OS root identity"
        );
        let root_swap_err = read_scoped_file_chunk(&ScopedFileChunkRequest {
            workspace_root: &root,
            relative_path: "docs/report.bin",
            offset: 0,
            length: 64,
            expected_revision: None,
            max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
            grant_id: "pgr-1",
            grant_version: 1,
            root_identity: &root_id_v1,
        })
        .expect_err("replaced root must be rejected against old root_identity");
        assert_eq!(root_swap_err, ScopedFsError::RootIdentityMismatch);

        // 7. Replacing workspace root itself with a symlink/junction MUST be rejected.
        fs::remove_dir_all(&root).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &root).expect("create root unix symlink");
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(&root)
                .arg(&outside)
                .status()
                .expect("invoke mklink /J for root junction");
            assert!(status.success(), "mklink /J on root must succeed");
        }
        assert_eq!(
            compute_workspace_root_identity(&root).unwrap_err(),
            ScopedFsError::SymlinkOrReparseForbidden
        );
        #[cfg(unix)]
        fs::remove_file(&root).unwrap();
        #[cfg(windows)]
        fs::remove_dir(&root).unwrap();

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn wo_142a_p0_01_held_ancestors_block_concurrent_directory_move() {
        use std::io::Read as _;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "p4d-scoped-fs-p0-01-held-{}-{now}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let nested = ws.join("a").join("b");
        let outside = base.join("outside");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let payload = b"pinned-leaf-bytes";
        fs::write(nested.join("leaf.txt"), payload).unwrap();

        let root_id = compute_workspace_root_identity(&ws).expect("compute root identity");
        let segments = vec!["a".to_string(), "b".to_string(), "leaf.txt".to_string()];

        #[cfg(windows)]
        {
            let ws_move = ws.clone();
            let a_dir = ws.join("a");
            let b_dir = nested.clone();
            let moved_root = outside.join("moved-root");
            let moved_a = outside.join("moved-a");
            let moved_b = outside.join("moved-b");

            let (mut file, opened_root_id, _sig, len) = win_fs::open_scoped_regular_file_with_hook(
                &ws,
                &segments,
                Some(&root_id),
                || {
                    assert!(
                        fs::rename(&b_dir, &moved_b).is_err(),
                        "held parent directory handle without FILE_SHARE_DELETE must block move"
                    );
                    assert!(
                        fs::rename(&a_dir, &moved_a).is_err(),
                        "held intermediate ancestor handle without FILE_SHARE_DELETE must block move"
                    );
                    assert!(
                        fs::rename(&ws_move, &moved_root).is_err(),
                        "held workspace root handle without FILE_SHARE_DELETE must block move"
                    );
                },
            )
            .expect("pinned open must succeed while concurrent moves are blocked");

            assert_eq!(opened_root_id, root_id);
            assert_eq!(len, payload.len() as u64);
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).unwrap();
            assert_eq!(buf, payload);
            drop(file);

            // Once all handles are released, normal workspace directory renames work again.
            fs::rename(&nested, ws.join("a").join("b-after-close"))
                .expect("directory handles must be cleanly released after open returns");
        }

        #[cfg(unix)]
        {
            let (mut file, opened_root_id, _sig, len) =
                unix_fs::open_scoped_regular_file(&ws, &segments, Some(&root_id))
                    .expect("unix openat2/stepwise open must succeed");
            assert_eq!(opened_root_id, root_id);
            assert_eq!(len, payload.len() as u64);
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).unwrap();
            assert_eq!(buf, payload);
            drop(file);

            fs::remove_dir_all(&nested).unwrap();
            std::os::unix::fs::symlink(&outside, &nested).unwrap();
            let link_err = unix_fs::open_scoped_regular_file(&ws, &segments, Some(&root_id))
                .expect_err("symlinked intermediate directory must be rejected");
            assert_eq!(link_err, ScopedFsError::SymlinkOrReparseForbidden);
        }

        let _ = fs::remove_dir_all(&base);
    }
}
