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
use std::time::UNIX_EPOCH;

use ring::digest::{Context as Sha256Context, SHA256};

use super::grant::constant_time_eq_ascii;
use super::identity::{encode_lower_hex, sha256_hex};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as UnixMetadataExt, OpenOptionsExt as UnixOpenOptionsExt};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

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
            Self::PathEscapesRoot | Self::SymlinkOrReparseForbidden => 403,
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

fn file_identity_signature(meta: &fs::Metadata) -> String {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0_u128, |d| d.as_nanos());
    #[cfg(unix)]
    {
        format!(
            "u:{}:{}:{}:{}:{}:{}:{}",
            meta.len(),
            mtime_nanos,
            UnixMetadataExt::dev(meta),
            UnixMetadataExt::ino(meta),
            UnixMetadataExt::ctime(meta),
            UnixMetadataExt::ctime_nsec(meta),
            UnixMetadataExt::mtime_nsec(meta),
        )
    }
    #[cfg(windows)]
    {
        format!(
            "w:{}:{}:{}:{}",
            meta.len(),
            mtime_nanos,
            meta.creation_time(),
            meta.last_write_time(),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        format!("o:{}:{}", meta.len(), mtime_nanos)
    }
}

fn compute_file_revision_token(
    grant_id: &str,
    grant_version: i64,
    root_identity: &str,
    canonical_relative_path: &str,
    meta: &fs::Metadata,
) -> String {
    let sig = file_identity_signature(meta);
    let material = format!(
        "rev1|{grant_id}|{grant_version}|{root_identity}|{canonical_relative_path}|{sig}"
    );
    format!("rev1:{}", &sha256_hex(material.as_bytes())[..40])
}

/// Hardened regular-file open confined strictly to `workspace_root`:
/// - Walks and validates every segment against symlinks / Windows reparse points.
/// - Opens with `O_NOFOLLOW | O_NONBLOCK` (Unix) or `FILE_FLAG_OPEN_REPARSE_POINT` (Windows).
/// - Verifies opened-handle metadata is a regular non-reparse file and re-validates containment
///   and file identity after opening to catch TOCTOU swaps.
fn open_scoped_regular_file(
    workspace_root: &Path,
    relative_path: &str,
) -> Result<(ScopedPath, fs::File, fs::Metadata), ScopedFsError> {
    if relative_path.is_empty() || relative_path == "." {
        return Err(ScopedFsError::NotAFile);
    }
    let scoped = resolve_scoped_workspace_path(workspace_root, relative_path)?;
    let pre_meta = fs::symlink_metadata(scoped.canonical_path()).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => ScopedFsError::NotFound,
        _ => ScopedFsError::IoError,
    })?;
    if is_symlink_or_reparse(&pre_meta) {
        return Err(ScopedFsError::SymlinkOrReparseForbidden);
    }
    if !pre_meta.file_type().is_file() {
        return Err(ScopedFsError::NotAFile);
    }

    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    let file = opts.open(scoped.canonical_path()).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return ScopedFsError::SymlinkOrReparseForbidden;
        }
        match err.kind() {
            std::io::ErrorKind::NotFound => ScopedFsError::NotFound,
            _ => ScopedFsError::IoError,
        }
    })?;

    let opened_meta = file.metadata().map_err(|_| ScopedFsError::IoError)?;
    if is_symlink_or_reparse(&opened_meta) {
        return Err(ScopedFsError::SymlinkOrReparseForbidden);
    }
    if !opened_meta.file_type().is_file() {
        return Err(ScopedFsError::NotAFile);
    }

    // Re-validate path containment and file identity after opening to narrow TOCTOU windows.
    let rechecked = resolve_scoped_workspace_path(workspace_root, relative_path)?;
    if rechecked.canonical_root() != scoped.canonical_root()
        || rechecked.canonical_path() != scoped.canonical_path()
    {
        return Err(ScopedFsError::PathEscapesRoot);
    }
    let post_open_meta =
        fs::symlink_metadata(rechecked.canonical_path()).map_err(|_| ScopedFsError::IoError)?;
    if is_symlink_or_reparse(&post_open_meta) {
        return Err(ScopedFsError::SymlinkOrReparseForbidden);
    }
    if file_identity_signature(&post_open_meta) != file_identity_signature(&opened_meta) {
        return Err(ScopedFsError::FileChanged);
    }

    Ok((scoped, file, opened_meta))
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

    let (scoped, mut file, opened_meta) =
        open_scoped_regular_file(req.workspace_root, req.relative_path)?;
    let total_bytes = opened_meta.len();
    if total_bytes > req.max_total_bytes {
        return Err(ScopedFsError::TooLarge {
            max_bytes: req.max_total_bytes as usize,
        });
    }
    let revision = compute_file_revision_token(
        req.grant_id,
        req.grant_version,
        req.root_identity,
        scoped.relative_path(),
        &opened_meta,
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

        let post_meta = file.metadata().map_err(|_| ScopedFsError::IoError)?;
        let post_revision = compute_file_revision_token(
            req.grant_id,
            req.grant_version,
            req.root_identity,
            scoped.relative_path(),
            &post_meta,
        );
        if post_meta.len() != total_bytes
            || streamed != total_bytes
            || chunk_bytes.len() != target_chunk_len
            || !constant_time_eq_ascii(&post_revision, &revision)
        {
            return Err(ScopedFsError::FileChanged);
        }

        let content_sha256 = Some(encode_lower_hex(hash_ctx.finish().as_ref()));
        let mime_hint = sniff_mime_hint(scoped.relative_path(), &head_probe, total_bytes).to_string();
        let eof = (chunk_bytes.len() as u64) == total_bytes;

        return Ok(ScopedFileChunkRead {
            relative_path: scoped.relative_path().to_string(),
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

    let post_meta = file.metadata().map_err(|_| ScopedFsError::IoError)?;
    let post_revision = compute_file_revision_token(
        req.grant_id,
        req.grant_version,
        req.root_identity,
        scoped.relative_path(),
        &post_meta,
    );
    if post_meta.len() != total_bytes || !constant_time_eq_ascii(&post_revision, &revision) {
        return Err(ScopedFsError::FileChanged);
    }

    let mime_hint = sniff_mime_hint(scoped.relative_path(), &head_probe, total_bytes).to_string();
    let eof = req.offset + (chunk_bytes.len() as u64) == total_bytes;

    Ok(ScopedFileChunkRead {
        relative_path: scoped.relative_path().to_string(),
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
    let (scoped, file, opened_meta) = open_scoped_regular_file(workspace_root, relative_path)?;

    let total_bytes = opened_meta.len();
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
        relative_path: scoped.relative_path().to_string(),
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
}
